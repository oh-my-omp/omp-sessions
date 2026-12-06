import { afterEach, describe, expect, test } from "bun:test";
import { InternalUrlRouter } from "@oh-my-pi/pi-coding-agent/internal-urls";
import ompSessions from "../index.ts";
import { clearToolTopics, registerToolTopics, resolveToolTopic } from "../omomp-shared/internal-url.ts";
import { omompTool } from "../omomp-shared/tool-entry.ts";
import { ARCHIVE_BRIDGE_CONTEXT, archiveBridgeResult } from "../src/archive-bridge.ts";
import { QueryProcesses } from "../src/engine/query.ts";
import {
	approval,
	DESCRIPTION,
	parameters,
	parseInstant,
	parseRequest,
	resolveSelection,
	sessionQuerySqlTopic,
	sessionQueryTool,
} from "../src/query/tool.ts";

const noopLogger = {
	debug() {},
	info() {},
	warn() {},
	error() {},
} as unknown as ConstructorParameters<typeof QueryProcesses>[0];

afterEach(() => {
	clearToolTopics("omp-sessions");
});

describe("archive fusion and retired sessions:// scheme", () => {
	test("extension does not register sessions:// and attaches help://eval/archive bridge", () => {
		const router = InternalUrlRouter.instance();
		router.unregister("sessions");
		const events: Record<string, (event: unknown) => unknown> = {};
		const tools: string[] = [];
		const fakePi = {
			logger: noopLogger,
			registerTool(tool: { name: string }) {
				tools.push(tool.name);
			},
			on(event: string, handler: (event: unknown) => unknown) {
				events[event] = handler;
			},
		};
		ompSessions(fakePi as unknown as Parameters<typeof ompSessions>[0]);
		expect(router.getHandler("sessions")).toBeUndefined();
		expect(tools).toEqual(["session_query"]);
		expect(typeof events.tool_result).toBe("function");
		const hit = events.tool_result?.({
			type: "tool_result",
			toolName: "read",
			input: { path: "help://eval/archive" },
			isError: false,
			content: [],
		});
		expect(hit).toEqual({ additionalContext: ARCHIVE_BRIDGE_CONTEXT });
	});

	test("archiveBridgeResult triggers only on successful reads of help://eval/archive", () => {
		expect(
			archiveBridgeResult({
				toolName: "read",
				input: { path: "help://eval/archive" },
				isError: false,
			}),
		).toEqual({ additionalContext: ARCHIVE_BRIDGE_CONTEXT });
		expect(
			archiveBridgeResult({
				toolName: "read",
				input: { path: "help:/eval/archive:1-40" },
				isError: false,
			}),
		).toEqual({ additionalContext: ARCHIVE_BRIDGE_CONTEXT });
		expect(
			archiveBridgeResult({
				toolName: "read",
				input: { path: "help://eval/archive" },
				isError: true,
			}),
		).toBeUndefined();
		expect(
			archiveBridgeResult({
				toolName: "read",
				input: { path: "help://eval/browser" },
				isError: false,
			}),
		).toBeUndefined();
		expect(
			archiveBridgeResult({
				toolName: "eval",
				input: { path: "help://eval/archive" },
				isError: false,
			}),
		).toBeUndefined();
		expect(ARCHIVE_BRIDGE_CONTEXT).toContain("tool.session_query");
		expect(ARCHIVE_BRIDGE_CONTEXT).toContain("help://session_query/sql");
	});
});

describe("session_query archive-aligned schema and scoping", () => {
	test("description is <= 200 chars, frames archive companion role, and points to help://session_query/sql", () => {
		expect(DESCRIPTION.length).toBeLessThanOrEqual(200);
		expect(DESCRIPTION).toContain("archive");
		expect(DESCRIPTION).toContain("help://session_query/sql");
	});

	test("accepts archive-aligned scope (project, sids, subagents, since, until), tables, tagged params, and export_to", () => {
		const parsed = parseRequest({
			query: "SELECT * FROM src.events WHERE kind = $kind",
			project: "*",
			sids: ["019a", "/tmp/sessions/2026-12-01T00-00-00-000Z_019b.jsonl"],
			subagents: false,
			since: "7d",
			until: "2026-12-06",
			tables: [{ name: "custom_events", sids: ["019a"], agent: "AgentA" }],
			params: {
				bindings: [
					{ key: "kind", kind: "text", text: "call" },
					{ key: "limit", kind: "number", number: 10 },
					{ key: "ok", kind: "boolean", boolean: true },
					{ key: "empty", kind: "null" },
				],
			},
			export_to: { path: "/tmp/out.parquet", format: "parquet" },
		});
		expect(parsed.project).toBe("*");
		expect(parsed.subagents).toBe(false);
		expect(parsed.since).toBe("7d");
		expect(parsed.until).toBe("2026-12-06");
		expect(parsed.export_to).toEqual({ path: "/tmp/out.parquet", format: "parquet" });
		expect(parsed.params).toEqual({
			bindings: [
				{ key: "kind", kind: "text", value: "call" },
				{ key: "limit", kind: "number", value: 10 },
				{ key: "ok", kind: "boolean", value: true },
				{ key: "empty", kind: "null" },
			],
		});
		expect(parsed.tables).toEqual([{ name: "custom_events", sids: ["019a"], agent: "AgentA" }]);
	});

	test("parseInstant matches archive time syntax for ages, local dates, and ISO timestamps", () => {
		const now = Date.UTC(2026, 11, 6, 12, 0, 0);
		expect(parseInstant("90m", "since", now)).toBe(now - 90 * 60_000);
		expect(parseInstant("24h", "since", now)).toBe(now - 24 * 3_600_000);
		expect(parseInstant("7d", "since", now)).toBe(now - 7 * 86_400_000);
		expect(parseInstant("2w", "since", now)).toBe(now - 2 * 604_800_000);
		expect(parseInstant("2026-11-16", "since", now)).toBe(new Date(2026, 10, 16).getTime());
		expect(parseInstant("2026-11-16T08:30:00Z", "until", now)).toBe(Date.UTC(2026, 10, 16, 8, 30, 0));
		expect(() => parseInstant("not-a-date", "since", now)).toThrow(/since/);
	});

	test("resolveSelection maps project, sids, subagents, and time window onto Selection", () => {
		const context = {
			sessionsDir: "/tmp/omp-sessions-root",
			hereDir: "/tmp/omp-sessions-root/--work--",
			cacheDir: "/tmp/omp-cache",
			cwd: "/work",
		};
		const now = Date.UTC(2026, 11, 6, 12, 0, 0);
		expect(resolveSelection(parseRequest({ query: "SELECT 1" }), context, now)).toBeUndefined();
		expect(resolveSelection(parseRequest({ query: "SELECT 1", project: "*", subagents: false, since: "7d" }), context, now)).toEqual({
			allProjects: true,
			subagents: false,
			sinceMs: now - 7 * 86_400_000,
		});
		const byPath = resolveSelection(parseRequest({ query: "SELECT 1", project: "/other/repo" }), context, now);
		expect(byPath?.allProjects).toBeUndefined();
		expect(byPath?.dir).toContain("/tmp/omp-sessions-root/");
		expect(() =>
			resolveSelection(parseRequest({ query: "SELECT 1", since: "2026-12-06T00:00:00Z", until: "2026-12-05T00:00:00Z" }), context, now),
		).toThrow(/before/);
	});

	test("preserves explicit SQL NULL and empty-string bindings", () => {
		const parsed = parseRequest({
			query: "SELECT $missing IS NULL, $empty = ''",
			params: {
				bindings: [
					{ key: "missing", kind: "null" },
					{ key: "empty", kind: "empty_text" },
					{ key: "zero", kind: "number", number: 0 },
					{ key: "false", kind: "boolean", boolean: false },
				],
			},
		});
		expect(parsed.params).toEqual({
			bindings: [
				{ key: "missing", kind: "null" },
				{ key: "empty", kind: "empty_text" },
				{ key: "zero", kind: "number", value: 0 },
				{ key: "false", kind: "boolean", value: false },
			],
		});
	});

	test("through the shared entry, empty text is omitted while empty_text, null and spaced text survive", async () => {
		let received: unknown;
		const tool = omompTool({
			name: "session_query",
			parameters,
			async execute(_id: string, args: unknown) {
				received = args;
				return { content: [] };
			},
		});
		await tool.execute("probe", {
			query: "SELECT $a, $b, $c, $d",
			params: {
				bindings: [
					{ key: "a", kind: "null" },
					{ key: "b", kind: "empty_text" },
					{ key: "c", kind: "text", text: "  " },
					{ key: "d", kind: "text", text: "" },
				],
			},
		});
		expect(received).toEqual({
			query: "SELECT $a, $b, $c, $d",
			params: {
				bindings: [
					{ key: "a", kind: "null" },
					{ key: "b", kind: "empty_text" },
					{ key: "c", kind: "text", text: "  " },
					{ key: "d", kind: "text" },
				],
			},
		});
		expect(() => parseRequest(received)).toThrow("kind text requires only text");
	});

	test("rejects retired fields (from, agent_scope, agents, action) and stringified params/tables", () => {
		expect(() => parseRequest({ query: "SELECT 1", from: "here" })).toThrow();
		expect(() => parseRequest({ query: "SELECT 1", agent_scope: "root_only" })).toThrow();
		expect(() => parseRequest({ query: "SELECT 1", agents: ["A"] })).toThrow();
		expect(() => parseRequest({ action: "sql", query: "SELECT 1" })).toThrow();
		expect(() => parseRequest({ query: "SELECT 1", params: '{"a":1}' })).toThrow();
		expect(() => parseRequest({ query: "SELECT 1", tables: '{"t":[{"a":1}]}' })).toThrow();
	});

	test("approval is read for queries and write for export_to", () => {
		expect(approval({ query: "SELECT 1" })).toBe("read");
		expect(approval({ query: "SELECT 1", export_to: null })).toBe("read");
		expect(approval({ query: "SELECT 1", export_to: {} })).toBe("read");
		expect(approval({ query: "SELECT 1", export_to: { path: "   ", format: "   " } })).toBe("read");
		expect(approval({ query: "SELECT 1", export_to: { path: "", format: null } })).toBe("read");
		expect(approval({ query: "SELECT 1", sids: [], export_to: {} })).toBe("read");
		expect(approval(null)).toBe("read");
		expect(approval({ query: "SELECT 1", export_to: { path: "/tmp/out.csv", format: "csv" } })).toBe("write");
		expect(approval({ query: "SELECT 1", sids: [], export_to: { path: "/tmp/out.csv", format: "csv" } })).toBe("write");
		expect(approval({ query: "SELECT 1", export_to: { path: "/tmp/out.csv" } })).toBe("write");
		expect(approval({ query: "SELECT 1", export_to: { path: "   ", format: "csv" } })).toBe("write");
	});

	test("registers help://session_query/sql via registerToolTopics and native docTopics", () => {
		registerToolTopics("omp-sessions", [sessionQuerySqlTopic()]);
		const resolved = resolveToolTopic("session_query", "sql");
		expect(resolved).toBeDefined();
		expect(resolved?.content).toContain("export_to");
		expect(resolved?.content).toContain("cost_total");
		expect(resolved?.content).toContain("dur_ms");
		expect(resolved?.content).not.toContain("sessions://");
		const tool = sessionQueryTool(new QueryProcesses(noopLogger));
		expect(tool.docTopics().sql).toContain("export_to");
	});
});
