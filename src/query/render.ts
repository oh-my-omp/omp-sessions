import type { ToolDefinition, ToolRenderResultOptions } from "@oh-my-pi/pi-coding-agent";
import { type JSX, type JSXNode, jsx, nativeRendering } from "@oh-my-pi/pi-tui";
import { replaceTabs } from "@oh-my-pi/pi-tui/text/width";
import { sanitizeText } from "@oh-my-pi/pi-utils";
import { tr } from "../../omomp-shared/i18n.ts";
import { type ChangesDetails, type Details, type ExportedDetails, parseDetails, type RowsDetails } from "./details.ts";
import type { parameters } from "./tool.ts";

type SessionQueryDefinition = ToolDefinition<typeof parameters, Details>;
type SessionQueryArgs = Parameters<NonNullable<SessionQueryDefinition["renderCall"]>>[0];
type SessionQueryResult = Parameters<NonNullable<SessionQueryDefinition["renderResult"]>>[0];
type TableRows = Exclude<NonNullable<JSX.IntrinsicElements["table"]["rows"]>, () => unknown>;
type CellText = TableRows[number]["cells"][string];

type Outcome = "running" | "success" | "error";

export const PREVIEW_ROWS = 10;

function node<K extends keyof JSX.IntrinsicElements>(kind: K, props: JSX.IntrinsicElements[K] & Parameters<typeof jsx>[1]): JSXNode {
	return jsx(kind, props);
}

function clean(text: string): string {
	return replaceTabs(sanitizeText(text));
}

function oneLine(text: string): string {
	return clean(text).replace(/\s+/g, " ").trim();
}

function argsSummary(args: SessionQueryArgs | undefined): string {
	const query = typeof args?.query === "string" ? oneLine(args.query) : "";
	const target = args?.export_to ? `→ ${args.export_to.format} ${oneLine(args.export_to.path)}` : "";
	const scope = args?.sids ? args.sids.map(oneLine).join(",") : (args?.from ?? "");
	return [query, target, scope].filter((part) => part !== "").join("  ");
}

function glyph(outcome: Outcome): JSXNode {
	switch (outcome) {
		case "running":
			return node("spinner", {});
		case "success":
			return node("icon", { name: "status.success", tone: "success" });
		case "error":
			return node("icon", { name: "status.error", tone: "error" });
		default: {
			const unreachable: never = outcome;
			throw new Error(`Unhandled outcome ${String(unreachable)}`);
		}
	}
}

function headRow(args: SessionQueryArgs | undefined, outcome: Outcome): JSXNode {
	return node("row", {
		gap: "sm",
		align: "baseline",
		children: [
			glyph(outcome),
			node("text", { spans: [{ t: tr("Session Query", "会话查询"), s: "toolTitle strong" }], wrap: "none" }),
			node("text", { tone: "muted", spans: [{ t: argsSummary(args) }], wrap: "none", truncate: "end" }),
		],
	});
}

function cellText(value: unknown): CellText {
	if (value === null || value === undefined) return [{ t: "NULL", s: "dim" }];
	if (typeof value === "string") return oneLine(value);
	if (typeof value === "number" || typeof value === "bigint") return [{ t: String(value), s: "num" }];
	if (typeof value === "boolean") return String(value);
	return oneLine(JSON.stringify(value) ?? String(value));
}

function columnId(index: number): string {
	return `c${index}`;
}

function note(text: string): JSXNode {
	return node("text", { tone: "muted", spans: [{ t: text }], wrap: "word" });
}

function rowsBody(details: RowsDetails, folded: boolean): JSXNode {
	if (details.rows.length === 0) return note(tr("No rows", "没有结果行"));
	const shown = folded ? details.rows.slice(0, PREVIEW_ROWS) : details.rows;
	const hidden = details.rows.length - shown.length;
	return [
		node("table", {
			cols: details.columns.map((column, index) => ({ id: columnId(index), head: oneLine(column), truncate: "end" })),
			rows: shown.map((row, rowIndex) => ({
				id: String(rowIndex),
				cells: Object.fromEntries(details.columns.map((column, index) => [columnId(index), cellText(row[column])])),
			})),
		}),
		hidden > 0 && note(tr(`${hidden} more rows`, `另有 ${hidden} 行`)),
		details.truncated && note(tr("The result was truncated", "结果已截断")),
	];
}

function changesBody(details: ChangesDetails): JSXNode {
	return node("kv", { items: [{ k: tr("Changed rows", "变更行数"), v: [{ t: String(details.changes), s: "num" }] }] });
}

function exportedBody(details: ExportedDetails): JSXNode {
	return node("kv", {
		items: [
			{ k: tr("File", "文件"), v: [{ t: oneLine(details.path), s: "path" }] },
			{ k: tr("Format", "格式"), v: details.format },
			{ k: tr("Rows", "行数"), v: [{ t: String(details.rows), s: "num" }] },
			{ k: tr("Columns", "列"), v: details.columns.map(oneLine).join(", ") },
		],
	});
}

function detailsBody(raw: unknown, folded: boolean): JSXNode {
	const details = parseDetails(raw);
	if (details === undefined) return undefined;
	switch (details.kind) {
		case "rows":
			return rowsBody(details, folded);
		case "changes":
			return changesBody(details);
		case "exported":
			return exportedBody(details);
		default: {
			const unreachable: never = details;
			throw new Error(`Unhandled details ${String(unreachable)}`);
		}
	}
}

function errorBody(result: SessionQueryResult): JSXNode {
	const text = clean(result.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")).trim();
	return text === "" ? undefined : node("text", { tone: "error", spans: [{ t: text }], wrap: "word" });
}

export function renderSessionQueryCall(args: SessionQueryArgs): JSXNode | undefined {
	if (nativeRendering()) return undefined;
	return headRow(args, "running");
}

export function renderSessionQueryResult(
	result: SessionQueryResult,
	options: ToolRenderResultOptions,
	args: SessionQueryArgs | undefined,
): JSXNode | undefined {
	const failed = result.isError === true;
	if (nativeRendering()) return failed ? undefined : detailsBody(result.details, !options.expanded || options.isPartial);
	if (failed) return [headRow(args, "error"), errorBody(result)];
	return [headRow(args, "success"), detailsBody(result.details, !options.expanded || options.isPartial)];
}
