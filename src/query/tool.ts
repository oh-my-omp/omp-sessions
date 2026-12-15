import { readFileSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { z } from "@oh-my-pi/omptype/zod";
import type { ExtensionContext, ToolDefinition } from "@oh-my-pi/pi-coding-agent";
import { sessionDirForCwd } from "@oh-my-pi/pi-coding-agent/session/session-paths";
import { tr } from "../../omomp-shared/i18n.ts";
import { type ToolTopicDoc, toDocTopics } from "../../omomp-shared/internal-url.ts";
import { omompTool, verbatim } from "../../omomp-shared/tool-entry.ts";
import { engineContext } from "../engine/context.ts";
import { EngineFailure, failureText } from "../engine/failure.ts";
import type { Context, Selection, TableSpec } from "../engine/protocol.ts";
import type { QueryOp, QueryProcesses } from "../engine/query.ts";
import { type Details, queryDetails } from "./details.ts";
import { renderSessionQueryCall, renderSessionQueryResult } from "./render.ts";

export const TOOL = "session_query";

const TABLE_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;
const AGE_UNIT_MS: Record<string, number> = { m: 60_000, h: 3_600_000, d: 86_400_000, w: 604_800_000 };

const sid = z.string().min(1).describe("session id, unique id prefix, or session .jsonl file path");
const tableSpec = z
	.object({
		name: z
			.string()
			.regex(TABLE_NAME_RE, "table name must start with a letter or _ followed by up to 63 letters, digits, or _")
			.describe("table name created under schema src"),
		sids: z.array(sid).min(1).optional().describe("session ids, prefixes, or file paths to materialize; defaults to the call's scope"),
		agent: z.string().optional().describe("subagent id; omitted loads root transcript"),
	})
	.strict();
const sqlBinding = z
	.object({
		key: z.string().describe("named $key SQL placeholder"),
		kind: z
			.enum(["text", "empty_text", "number", "boolean", "null"])
			.describe("SQL binding value type; empty_text binds '' and null binds SQL NULL"),
		text: verbatim(z.string().optional().describe("text binding, whitespace kept as written; applies when kind is text")),
		number: z.number().optional().describe("numeric binding; applies when kind is number"),
		boolean: z.boolean().optional().describe("boolean binding; applies when kind is boolean"),
	})
	.strict();

const exportTo = z
	.object({
		path: z.string().min(1).describe("absolute file path outside the omp sessions and cache directories"),
		format: z.enum(["parquet", "csv", "json"]).describe("output file format"),
	})
	.strict()
	.optional()
	.describe("write query result to a file instead of returning rows");

export const parameters = z.object({
	query: z.string().min(1).describe("DuckDB SQL to run (last statement result returned; single SELECT for export_to)"),
	project: z.string().min(1).optional().describe("project path, '*' for all projects, or omitted for the current project"),
	sids: z.array(sid).min(1).optional().describe("explicit session ids, unique prefixes, or .jsonl paths (accepts archive ids/files)"),
	subagents: z.boolean().optional().describe("include subagent transcripts; defaults to true"),
	since: z.string().min(1).optional().describe("inclusive start time: age ('90m', '8d', '2w'), ISO date ('2026-11-16'), or ISO date-time"),
	until: z.string().min(1).optional().describe("exclusive end time: same formats as since"),
	tables: z.array(tableSpec).optional().describe("named event tables materialized into schema src"),
	params: z
		.object({
			bindings: z
				.array(sqlBinding)
				.describe("named $key SQL bindings; each entry declares its kind and matching value field; use at least one entry"),
		})
		.strict()
		.optional()
		.describe("named SQL parameter bindings for a single statement"),
	export_to: exportTo,
});

const strictParameters = parameters.strict();
type SessionQueryInput = z.infer<typeof strictParameters>;

type SqlBinding =
	| { key: string; kind: "text"; value: string }
	| { key: string; kind: "empty_text" }
	| { key: string; kind: "number"; value: number }
	| { key: string; kind: "boolean"; value: boolean }
	| { key: string; kind: "null" };

export type SessionQueryRequest = Omit<SessionQueryInput, "params"> & { params?: { bindings?: SqlBinding[] } };

export const DESCRIPTION = [
	"Query or export session history with indexed DuckDB SQL; the SQL companion to `archive`.",
	"",
	"Topics — read the one a call needs before making it:",
	...[sessionQuerySqlTopic()].map((doc) => `- \`help://${doc.tool}/${doc.topic}\` — ${doc.when}`),
].join("\n");

export function sessionQuerySqlTopic(): ToolTopicDoc {
	return {
		tool: TOOL,
		topic: "sql",
		title: "Indexed SQL over session history",
		when: "before querying or exporting with session_query: archive-aligned scope, Parquet-indexed src relations, usage/latency columns, persistent main schema, and allowed SQL",
		body: () => readFileSync(new URL("./topics/sql.md", import.meta.url), "utf8").trim(),
	};
}

function issues(error: { issues: readonly { path: readonly PropertyKey[]; message: string }[] }): string {
	return error.issues
		.map((issue) => {
			const field = issue.path.map(String).join(".");
			return field === "" ? issue.message : `${field}: ${issue.message}`;
		})
		.join("; ");
}

function badRequest(message: string): EngineFailure {
	return new EngineFailure("bad_request", message);
}

export function parseInstant(value: string, name: "since" | "until", now = Date.now()): number {
	const text = value.trim();
	const age = /^(\d+(?:\.\d+)?)\s*([mhdw])$/i.exec(text);
	if (age?.[1] && age[2]) {
		const unit = AGE_UNIT_MS[age[2].toLowerCase()];
		if (unit !== undefined) return now - Number(age[1]) * unit;
	}
	const day = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text);
	if (day) return new Date(Number(day[1]), Number(day[2]) - 1, Number(day[3])).getTime();
	const at = Date.parse(text);
	if (Number.isNaN(at)) {
		throw badRequest(`${name} must be an age like "8d", an ISO date, or an ISO date-time; got "${value}"`);
	}
	return at;
}

function resolveProjectPath(raw: string, cwd: string): string {
	const trimmed = raw.trim();
	if (trimmed === "~") return os.homedir();
	if (trimmed.startsWith("~/") || trimmed.startsWith("~\\")) return path.join(os.homedir(), trimmed.slice(2));
	return path.resolve(cwd, trimmed);
}

export function resolveSelection(request: SessionQueryRequest, context: Context, now = Date.now()): Selection | undefined {
	if (
		request.project === undefined &&
		request.sids === undefined &&
		request.subagents === undefined &&
		request.since === undefined &&
		request.until === undefined
	) {
		return undefined;
	}
	const sinceMs = request.since !== undefined ? parseInstant(request.since, "since", now) : undefined;
	const untilMs = request.until !== undefined ? parseInstant(request.until, "until", now) : undefined;
	if (sinceMs !== undefined && untilMs !== undefined && sinceMs >= untilMs) {
		throw badRequest("since must be before until");
	}
	const selection: Selection = {};
	if (request.sids !== undefined) {
		selection.sids = request.sids;
	} else if (request.project === "*") {
		selection.allProjects = true;
	} else if (request.project !== undefined) {
		selection.dir = sessionDirForCwd(resolveProjectPath(request.project, context.cwd), context.sessionsDir);
	}
	if (request.subagents !== undefined) selection.subagents = request.subagents;
	if (sinceMs !== undefined) selection.sinceMs = sinceMs;
	if (untilMs !== undefined) selection.untilMs = untilMs;
	return selection;
}

export function parseRequest(raw: unknown): SessionQueryRequest {
	const parsed = strictParameters.safeParse(raw);
	if (!parsed.success) throw badRequest(issues(parsed.error));
	const params = parsed.data.params?.bindings?.map(({ key, kind, text, number, boolean }): SqlBinding => {
		switch (kind) {
			case "text":
				if (text === undefined || number !== undefined || boolean !== undefined)
					throw badRequest(`params.${key}: kind text requires only text`);
				return { key, kind, value: text };
			case "empty_text":
				if (text !== undefined || number !== undefined || boolean !== undefined)
					throw badRequest(`params.${key}: kind empty_text takes no value field`);
				return { key, kind };
			case "number":
				if (number === undefined || text !== undefined || boolean !== undefined)
					throw badRequest(`params.${key}: kind number requires only number`);
				return { key, kind, value: number };
			case "boolean":
				if (boolean === undefined || text !== undefined || number !== undefined)
					throw badRequest(`params.${key}: kind boolean requires only boolean`);
				return { key, kind, value: boolean };
			case "null":
				if (text !== undefined || number !== undefined || boolean !== undefined)
					throw badRequest(`params.${key}: kind null takes no value field`);
				return { key, kind };
			default: {
				const unreachable: never = kind;
				throw new Error(`Unhandled SQL binding kind ${String(unreachable)}`);
			}
		}
	});
	const { params: _params, ...request } = parsed.data;
	return { ...request, ...(params ? { params: { bindings: params } } : {}) };
}

function sqlBindings(bindings: SqlBinding[] | undefined): Record<string, string | number | boolean | null> | undefined {
	if (!bindings) return undefined;
	const result: Record<string, string | number | boolean | null> = {};
	for (const binding of bindings) {
		if (Object.hasOwn(result, binding.key)) throw badRequest(`params.${binding.key}: duplicate binding`);
		switch (binding.kind) {
			case "text":
			case "number":
			case "boolean":
				result[binding.key] = binding.value;
				break;
			case "empty_text":
				result[binding.key] = "";
				break;
			case "null":
				result[binding.key] = null;
				break;
			default: {
				const unreachable: never = binding;
				throw new Error(`Unhandled SQL binding ${String(unreachable)}`);
			}
		}
	}
	return result;
}

function toTableSpecs(tables: SessionQueryRequest["tables"]): TableSpec[] | undefined {
	if (!tables || tables.length === 0) return undefined;
	return tables.map((spec) => ({
		name: spec.name,
		...(spec.sids !== undefined ? { sids: spec.sids } : {}),
		...(spec.agent !== undefined ? { agent: spec.agent } : {}),
	}));
}

async function run(
	request: SessionQueryRequest,
	processes: QueryProcesses,
	ctx: ExtensionContext,
	signal: AbortSignal | undefined,
): Promise<Details> {
	const sessionId = ctx.sessionManager.getSessionId();
	const context = engineContext(ctx.cwd, sessionId);
	const from = resolveSelection(request, context);
	const tables = toTableSpecs(request.tables);
	const params = sqlBindings(request.params?.bindings);
	const op: QueryOp = request.export_to
		? {
				op: "export",
				query: request.query,
				path: request.export_to.path,
				format: request.export_to.format,
				...(from ? { from } : {}),
				...(tables ? { tables } : {}),
				...(params ? { params } : {}),
			}
		: {
				op: "sql",
				query: request.query,
				...(from ? { from } : {}),
				...(tables ? { tables } : {}),
				...(params ? { params } : {}),
			};
	const reply = await processes.call(sessionId, op, context, signal);
	return queryDetails(op.op, reply);
}

const SUMMARY_CHARS = 8192;

export function jsonWithin(value: unknown, budget: number): string | null {
	const parts: string[] = [];
	let length = 0;
	const push = (text: string): boolean => {
		length += text.length;
		parts.push(text);
		return length <= budget;
	};
	const write = (item: unknown): boolean => {
		if (typeof item === "string") return length + item.length + 2 <= budget && push(JSON.stringify(item));
		if (item === null || typeof item !== "object" || ("toJSON" in item && typeof item.toJSON === "function"))
			return push(JSON.stringify(item) ?? "null");
		if (Array.isArray(item)) {
			if (!push("[")) return false;
			for (let at = 0; at < item.length; at++) if ((at > 0 && !push(",")) || !write(item[at])) return false;
			return push("]");
		}
		if (!push("{")) return false;
		let first = true;
		for (const [key, field] of Object.entries(item)) {
			if (field === undefined || typeof field === "function" || typeof field === "symbol") continue;
			if (!push(`${first ? "" : ","}${JSON.stringify(key)}:`) || !write(field)) return false;
			first = false;
		}
		return push("}");
	};
	return write(value) ? parts.join("") : null;
}

function summary(isExport: boolean, result: Details): string {
	return (
		jsonWithin(result, SUMMARY_CHARS) ??
		`${isExport ? "export" : "sql"}: more than ${SUMMARY_CHARS} chars of JSON in details; call from eval and read .details`
	);
}

function hasExportToArg(value: unknown): boolean {
	return (
		value !== null &&
		typeof value === "object" &&
		!Array.isArray(value) &&
		"export_to" in value &&
		(value as { export_to?: unknown }).export_to !== undefined
	);
}

const exportApprovalProbe = omompTool({
	name: TOOL,
	parameters: z.object({ export_to: exportTo }),
	execute(_id: unknown, params: unknown): boolean {
		return hasExportToArg(params);
	},
});

export function approval(args: unknown): "read" | "write" {
	try {
		return exportApprovalProbe.execute("approval", args) ? "write" : "read";
	} catch {
		return hasExportToArg(args) ? "write" : "read";
	}
}

export function sessionQueryTool(
	processes: QueryProcesses,
): ToolDefinition<typeof parameters, Details> & { docTopics(): Record<string, string>; readonly mergeCallAndResult: boolean } {
	return {
		name: TOOL,
		label: tr("Session Query", "会话查询"),
		description: DESCRIPTION,
		approval,
		parameters,
		docTopics: toDocTopics([sessionQuerySqlTopic()]),
		mergeCallAndResult: true,
		renderCall: (args) => renderSessionQueryCall(args),
		renderResult: (result, options, _theme, args) => renderSessionQueryResult(result, options, args),
		async execute(_toolCallId, rawParams, signal, _onUpdate, ctx) {
			let request: SessionQueryRequest;
			try {
				request = parseRequest(rawParams);
			} catch (error) {
				const opName = hasExportToArg(rawParams) ? "export" : "sql";
				return { content: [{ type: "text", text: `session_query ${opName} failed: ${failureText(error)}` }], isError: true };
			}
			const opName = request.export_to ? "export" : "sql";
			try {
				const result = await run(request, processes, ctx, signal);
				return { content: [{ type: "text", text: summary(Boolean(request.export_to), result) }], details: result };
			} catch (error) {
				return { content: [{ type: "text", text: `session_query ${opName} failed: ${failureText(error)}` }], isError: true };
			}
		},
	};
}
