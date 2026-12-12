import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { isUiNode, resolveChildren, setNativeRenderingForTest, type UiKind, type UiNode } from "@oh-my-pi/pi-tui";
import { LANGUAGE_ENV } from "../omomp-shared/i18n.ts";
import { omompTool } from "../omomp-shared/tool-entry.ts";
import type { Logger } from "../src/engine/frames.ts";
import { QueryProcesses } from "../src/engine/query.ts";
import { queryDetails, rowKeys } from "../src/query/details.ts";
import { PREVIEW_ROWS, renderSessionQueryCall, renderSessionQueryResult } from "../src/query/render.ts";
import { sessionQueryTool } from "../src/query/tool.ts";

const quietLogger: Logger = { info() {}, warn() {} };

const tool = omompTool(sessionQueryTool(new QueryProcesses(quietLogger)));

const args = { query: "SELECT sid, title, modified FROM src.sessions", project: "*" };

const previousLanguage = process.env[LANGUAGE_ENV];

beforeEach(() => {
	process.env[LANGUAGE_ENV] = "en";
});

afterEach(() => {
	setNativeRenderingForTest(false);
	if (previousLanguage === undefined) delete process.env[LANGUAGE_ENV];
	else process.env[LANGUAGE_ENV] = previousLanguage;
});

function nodesIn(value: unknown): UiNode[] {
	return resolveChildren(value)().flatMap((node) => [node, ...nodesIn(node.children())]);
}

function ofKind<K extends UiKind>(value: unknown, kind: K): UiNode<K>[] {
	return nodesIn(value).filter((node): node is UiNode<K> => node.kind === kind);
}

function rowsReply(count: number) {
	return queryDetails("sql", {
		kind: "sqlRows",
		columns: ["sid", "title", "modified"],
		rows: Array.from({ length: count }, (_unused, index) => ({
			sid: `s${index}`,
			title: index === 0 ? "a\tb\u001b[31mred" : `title ${index}`,
			modified: index === 1 ? null : 1_700_000_000 + index,
		})),
		truncated: false,
	});
}

function draw(details: unknown, options: { expanded?: boolean; isError?: boolean } = {}) {
	const isError = options.isError === true;
	const result = {
		content: [{ type: "text" as const, text: isError ? "session_query sql failed: bad_request: nope" : JSON.stringify(details) }],
		...(details === undefined ? {} : { details }),
		...(isError ? { isError } : {}),
	};
	return renderSessionQueryResult(result, { expanded: options.expanded ?? false, isPartial: false }, args);
}

describe("session_query card", () => {
	test("in Tern a rows result's body is one table whose columns and rows come from details, with no head row and no JSON", () => {
		setNativeRenderingForTest(true);
		const body = draw(rowsReply(3));
		const tables = ofKind(body, "table");
		expect(tables).toHaveLength(1);
		const [table] = tables;
		expect(table?.props().cols.map((col) => col.head)).toEqual(["sid", "title", "modified"]);
		expect(table?.props().rows.map((row) => Object.values(row.cells))).toEqual([
			["s0", "a bred", [{ t: "1700000000", s: "num" }]],
			["s1", "title 1", [{ t: "NULL", s: "dim" }]],
			["s2", "title 2", [{ t: "1700000002", s: "num" }]],
		]);
		expect(nodesIn(body).map((node) => node.kind)).not.toContain("ansi");
		expect(ofKind(body, "row")).toEqual([]);
	});

	test("in the terminal the result draws the head row, then the table; the call part is merged into the result", () => {
		expect(tool.mergeCallAndResult).toBe(true);
		const drawing = draw(rowsReply(2));
		const [head] = ofKind(drawing, "row");
		const [glyph, label, summary] = head?.children() ?? [];
		expect(glyph?.kind).toBe("icon");
		expect(glyph?.props()).toMatchObject({ name: "status.success", tone: "success" });
		expect(label?.props()).toMatchObject({ spans: [{ t: "Session Query", s: "toolTitle strong" }] });
		expect(summary?.props()).toMatchObject({ spans: [{ t: `${args.query}  *`, s: "muted" }], truncate: "end" });
		expect(
			nodesIn(drawing)
				.map((node) => node.kind)
				.filter((kind) => kind === "row" || kind === "table"),
		).toEqual(["row", "table"]);
	});

	test("a collapsed card shows the first rows and says how many more there are; expanded shows them all", () => {
		const total = PREVIEW_ROWS + 5;
		const [collapsed] = ofKind(draw(rowsReply(total)), "table");
		expect(collapsed?.props().rows).toHaveLength(PREVIEW_ROWS);
		const notes = ofKind(draw(rowsReply(total)), "text").filter((node) => node.props().spans?.[0]?.s === "muted");
		expect(notes.at(-1)?.props().spans).toEqual([{ t: "5 more rows", s: "muted" }]);
		const [expanded] = ofKind(draw(rowsReply(total), { expanded: true }), "table");
		expect(expanded?.props().rows).toHaveLength(total);
	});

	test("changed-rows and export results draw kv from details", () => {
		setNativeRenderingForTest(true);
		const [changes] = ofKind(draw(queryDetails("sql", { kind: "changes", changes: 4 })), "kv");
		expect(changes?.props().items).toEqual([{ k: "Changed rows", v: [{ t: "4", s: "num" }] }]);
		const exported = queryDetails("export", {
			kind: "exported",
			path: "/tmp/out.csv",
			format: "csv",
			rows: 12,
			columns: ["sid", "title"],
		});
		const [kv] = ofKind(draw(exported), "kv");
		expect(kv?.props().items).toEqual([
			{ k: "File", v: [{ t: "/tmp/out.csv", s: "path" }] },
			{ k: "Format", v: "csv" },
			{ k: "Rows", v: [{ t: "12", s: "num" }] },
			{ k: "Columns", v: "sid, title" },
		]);
	});

	test("details that do not match the schema, and failures, draw nothing in Tern, so its generic card stays", () => {
		setNativeRenderingForTest(true);
		expect(draw({ kind: "rows", columns: "sid" })).toBeUndefined();
		expect(draw(undefined, { isError: true })).toBeUndefined();
	});

	test("in the terminal a failure draws the head with an error glyph and the error text", () => {
		const parts = draw(undefined, { isError: true });
		const [glyph] = ofKind(parts, "icon");
		expect(glyph?.props()).toMatchObject({ name: "status.error", tone: "error" });
		const errorText = ofKind(parts, "text").find((node) => node.props().spans?.[0]?.s === "error");
		expect(errorText?.props().spans).toEqual([{ t: "session_query sql failed: bad_request: nope", s: "error" }]);
	});

	test("before a result the terminal call part is the head row with a spinner; Tern draws nothing for the call", () => {
		const exportArgs = { query: "SELECT 1", export_to: { path: "/tmp/x.json", format: "json" } };
		const [head] = ofKind(renderSessionQueryCall(exportArgs), "row");
		expect(head?.children().map((node) => node.kind)).toEqual(["spinner", "text", "text"]);
		expect(head?.children()[2]?.props()).toMatchObject({ spans: [{ t: "SELECT 1  → json /tmp/x.json", s: "muted" }] });
		setNativeRenderingForTest(true);
		expect(renderSessionQueryCall(exportArgs)).toBeUndefined();
	});

	test("repeated column names read the engine's numbered row keys, so each column shows its own value", () => {
		expect(rowKeys(["a", "b", "a", "a"])).toEqual(["a", "b", "a:1", "a:2"]);
		const details = queryDetails("sql", {
			kind: "sqlRows",
			columns: ["a", "b", "a", "a"],
			rows: [{ a: 1, b: "x", "a:1": 2, "a:2": 3 }],
			truncated: false,
		});
		const [table] = ofKind(draw(details), "table");
		expect(table?.props().cols.map((col) => col.head)).toEqual(["a", "b", "a", "a"]);
		expect(table?.props().rows.map((row) => Object.values(row.cells))).toEqual([
			[[{ t: "1", s: "num" }], "x", [{ t: "2", s: "num" }], [{ t: "3", s: "num" }]],
		]);
	});

	test("while arguments stream in, the terminal head summarises only the fields that are already whole", () => {
		const summaryOf = (partial: Record<string, unknown>) => {
			const [head] = ofKind(renderSessionQueryCall(partial), "row");
			expect(head?.children().map((node) => node.kind)).toEqual(["spinner", "text", "text"]);
			return ofKind(head, "text").at(-1)?.props().spans;
		};
		expect(summaryOf({ query: "SELECT 1", export_to: {} })).toEqual([{ t: "SELECT 1", s: "muted" }]);
		expect(summaryOf({ query: "SELECT 1", export_to: { path: "/tmp/x" } })).toEqual([{ t: "SELECT 1  → /tmp/x", s: "muted" }]);
		expect(summaryOf({ query: "SELECT 1", sids: [] })).toEqual([{ t: "SELECT 1", s: "muted" }]);
		expect(summaryOf({ query: "SELECT 1", sids: ["01a", 7] })).toEqual([{ t: "SELECT 1", s: "muted" }]);
		expect(summaryOf({})).toEqual([{ t: "", s: "muted" }]);
	});

	test("labels follow the language at render time", () => {
		process.env[LANGUAGE_ENV] = "zh";
		const parts = draw(rowsReply(0));
		const [head] = ofKind(parts, "row");
		expect(head?.children()[1]?.props()).toMatchObject({ spans: [{ t: "会话查询", s: "toolTitle strong" }] });
		expect(ofKind(parts, "text").at(-1)?.props().spans).toEqual([{ t: "没有结果行", s: "muted" }]);
		expect([parts].flat().every(isUiNode)).toBe(true);
	});
});
