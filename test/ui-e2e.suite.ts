import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { z } from "@oh-my-pi/omptype/zod";
import { sessionDirForCwd } from "@oh-my-pi/pi-coding-agent/session/session-paths";
import {
	type CommonVerifyContext,
	defineUiE2eSuite,
	type TernScreen,
	type TuiCell,
	type TuiScreen,
	type TuiTextMatch,
	tuiColorKey,
	tuiStyleKey,
	tuiStylesDiffer,
	type UiE2eFixtureContext,
	type UiE2eRequest,
	type UiE2eToolCall,
} from "../omomp-shared/ui-e2e.ts";
import { binaryPath } from "../src/engine/binary.ts";
import { TOOL } from "../src/query/tool.ts";

const LABEL = "Session Query";
const PROMPT = "Summarise the fixture sessions";
const FINAL_REPLY = "Fixture sessions summarised";

type FixtureSession = {
	readonly sid: string;
	readonly title: string;
	readonly second: number;
	readonly questions: readonly string[];
};

const ALPHA: FixtureSession = {
	sid: "01a26a27-0000-7000-8000-0000000e2e01",
	title: "Fixture alpha session",
	second: 0,
	questions: ["first alpha question", "second alpha question"],
};
const BETA: FixtureSession = {
	sid: "01a26a27-0000-7000-8000-0000000e2e02",
	title: "Fixture beta session",
	second: 30,
	questions: ["only beta question"],
};
const SESSIONS = [ALPHA, BETA] as const;

// `project: "*"` reads every project under the run's isolated sessions directory, so the rows are the fixture's
// whichever project bucket omp derives for the run's cwd (the Tern pane's temp root differs from the runner's).
const ROWS_QUERY = "SELECT title, assistant_turns::INTEGER AS turns FROM src.sessions ORDER BY title";
const EMPTY_QUERY = "SELECT title FROM src.sessions WHERE assistant_turns > 99";
const ERROR_QUERY = "SELECT title FROM src.no_such_relation";
const CALLS: readonly UiE2eToolCall[] = [
	{ name: TOOL, arguments: { query: ROWS_QUERY, project: "*" } },
	{ name: TOOL, arguments: { query: EMPTY_QUERY, project: "*" } },
	{ name: TOOL, arguments: { query: ERROR_QUERY } },
];
const NO_ROWS = "No rows";
const FAILED = "session_query sql failed:";

const ToolMessageSchema = z.object({
	role: z.literal("tool"),
	content: z.union([z.string(), z.array(z.object({ type: z.string(), text: z.string().optional() }))]),
});

/** The text of each tool result the request carries back to the model, in transcript order. */
function toolResults(request: UiE2eRequest): string[] {
	return request.messages.flatMap((message) => {
		const parsed = ToolMessageSchema.safeParse(message);
		if (!parsed.success) return [];
		const { content } = parsed.data;
		return [typeof content === "string" ? content : content.map((part) => part.text ?? "").join("")];
	});
}

function at(second: number): string {
	return new Date(Date.UTC(2026, 11, 12, 0, 0, second)).toISOString();
}

/** One v3 session transcript: the header with its title, then a user question and an assistant answer per question. */
function transcript(session: FixtureSession, cwd: string): string {
	const usage = {
		input: 10,
		output: 5,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 15,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
	};
	const entries: Record<string, unknown>[] = [
		{ type: "session", version: 3, id: session.sid, timestamp: at(session.second), cwd, title: session.title },
	];
	let parentId: string | null = null;
	for (const [index, question] of session.questions.entries()) {
		const askedAt = session.second + 2 * index + 1;
		const userId = `${session.sid.slice(-4)}u${index}`;
		const assistantId = `${session.sid.slice(-4)}a${index}`;
		entries.push(
			{
				type: "message",
				id: userId,
				parentId,
				timestamp: at(askedAt),
				message: { role: "user", content: [{ type: "text", text: question }], timestamp: Date.parse(at(askedAt)) },
			},
			{
				type: "message",
				id: assistantId,
				parentId: userId,
				timestamp: at(askedAt + 1),
				message: {
					role: "assistant",
					content: [{ type: "text", text: `answer to ${question}` }],
					api: "openai-completions",
					provider: "scripted",
					model: "main",
					usage,
					stopReason: "stop",
					timestamp: Date.parse(at(askedAt + 1)),
				},
			},
		);
		parentId = assistantId;
	}
	return `${entries.map((entry) => JSON.stringify(entry)).join("\n")}\n`;
}

/**
 * Writes the fixture sessions into the run's project bucket under its isolated agent directory. The engine binary
 * must already be built: without it the plugin would download the Release engine, tying the run to the network and
 * to a published version instead of this checkout.
 */
async function writeFixtureSessions(context: UiE2eFixtureContext): Promise<undefined> {
	if (!existsSync(binaryPath())) {
		throw new Error(`${binaryPath()} does not exist; build it with \`bun run engine:build\` before running the UI E2E suite`);
	}
	const bucket = sessionDirForCwd(context.cwd, path.join(context.agentDir, "sessions"));
	await mkdir(bucket, { recursive: true });
	for (const session of SESSIONS) {
		const stamp = at(session.second).replaceAll(":", "-").replace(".", "-");
		await writeFile(path.join(bucket, `${stamp}_${session.sid}.jsonl`), transcript(session, context.cwd));
	}
	return undefined;
}

/** The real engine answered each call from the fixture sessions alone: no host session reaches the rows. */
function assertEngineResults(ctx: CommonVerifyContext): void {
	const first = ctx.requests[0];
	const last = ctx.requests.at(-1);
	assert.ok(first !== undefined && last !== undefined, "omp sent no request");
	assert.ok(first.toolNames.includes(TOOL), `${TOOL} is not active in the first request: ${first.toolNames.join(", ")}`);
	assert.ok(last.body.includes(PROMPT), "the last request lacks the prompt");
	const results = toolResults(last);
	assert.equal(results.length, CALLS.length, `expected ${CALLS.length} ${TOOL} results, got ${results.length}`);
	const [rows = "", empty = "", failed = ""] = results;
	assert.deepEqual(JSON.parse(rows), {
		kind: "rows",
		columns: ["title", "turns"],
		rows: SESSIONS.map((session) => ({ title: session.title, turns: session.questions.length })),
		truncated: false,
	});
	assert.deepEqual(JSON.parse(empty), { kind: "rows", columns: ["title"], rows: [], truncated: false });
	assert.ok(failed.startsWith(FAILED) && failed.includes("no_such_relation"), `the failing query answered ${failed}`);
}

function only(screen: TuiScreen, needle: string): TuiTextMatch {
	const [match, ...more] = screen.findText(needle);
	assert.ok(match !== undefined, `${JSON.stringify(needle)} is not on screen\n${screen.dumpAnnotated()}`);
	assert.equal(more.length, 0, `${JSON.stringify(needle)} is on screen ${more.length + 1} times\n${screen.dumpAnnotated()}`);
	return match;
}

/** The foreground colour of a match's dominant style: the plugin's span tokens set it, the host's card chrome does not. */
function fg(match: TuiTextMatch): string {
	return tuiColorKey(match.dominantStyle.fg);
}

/** The head row of the card whose call ran `query`: status glyph, bold label and query summary on one line. */
function tuiHead(screen: TuiScreen, query: string): { readonly row: number; readonly glyph: TuiCell; readonly summary: TuiTextMatch } {
	const labels = screen.findText(LABEL);
	const summary = screen.findText(query).find((match) => labels.some((label) => label.row === match.row));
	const label = labels.find((match) => match.row === summary?.row);
	assert.ok(
		summary !== undefined && label !== undefined && label.col < summary.col,
		`no card head shows "${LABEL}" before ${JSON.stringify(query)}\n${screen.dumpAnnotated()}`,
	);
	assert.ok(label.dominantStyle.bold, `the "${LABEL}" label is not bold (${tuiStyleKey(label.dominantStyle)})`);
	assert.ok(
		tuiStylesDiffer(label.dominantStyle, summary.dominantStyle),
		`label (${tuiStyleKey(label.dominantStyle)}) and query summary (${tuiStyleKey(summary.dominantStyle)}) share a style`,
	);
	const glyph = screen.rowAt(summary.row)?.cells.find((cell) => cell.col < label.col && cell.char.trim() !== "");
	assert.ok(glyph !== undefined, `the ${JSON.stringify(query)} card has no status glyph before its label\n${screen.dumpAnnotated()}`);
	return { row: summary.row, glyph, summary };
}

async function ternTexts(screen: TernScreen, selector: string): Promise<string[]> {
	return (await screen.tree(selector)).filter((node) => node.rect[2] > 0 && node.rect[3] > 0).map((node) => node.text);
}

export default defineUiE2eSuite({
	scenarios: [
		{
			id: "session-query-cards",
			covers: [{ kind: "tool-render", file: "src/query/tool.ts", name: TOOL }],
			rows: 60,
			fixture: writeFixtureSessions,
			provider: {
				kind: "dynamic",
				reply(request) {
					const call = CALLS[toolResults(request).length];
					return call === undefined ? { text: FINAL_REPLY } : { calls: [call] };
				},
			},
			steps: [
				{ kind: "type", text: PROMPT },
				{ kind: "key", combo: "Enter" },
				{ kind: "expect-text", text: FINAL_REPLY },
				// Tern folds each finished call into a one-line work row; open the three cards in call order.
				{ kind: "tern-click", selector: ".sf-work-line:not(.open)" },
				{ kind: "tern-click", selector: ".sf-work-line:not(.open)" },
				{ kind: "tern-click", selector: ".sf-work-line:not(.open)" },
				{ kind: "wait", ms: 300 },
			],
			activationMarkers: [ALPHA.title, BETA.title, NO_ROWS, FAILED, FINAL_REPLY],
			assertCommon: assertEngineResults,
			assertTui({ screen }) {
				const rowsHead = tuiHead(screen, ROWS_QUERY);
				const emptyHead = tuiHead(screen, EMPTY_QUERY);
				const errorHead = tuiHead(screen, ERROR_QUERY);
				assert.ok(
					rowsHead.row < emptyHead.row && emptyHead.row < errorHead.row,
					`the cards are out of call order\n${screen.dumpAnnotated()}`,
				);

				const tableHead = screen.findText("turns").find((match) => match.row > rowsHead.row && match.lineText.trim().startsWith("title"));
				const alpha = only(screen, ALPHA.title);
				const beta = only(screen, BETA.title);
				assert.ok(
					tableHead !== undefined &&
						tableHead.row < alpha.row &&
						alpha.row < beta.row &&
						beta.row < emptyHead.row &&
						rowsHead.row < tableHead.row,
					`the rows card does not draw a "title  turns" header, then one row per session, under its head\n${screen.dumpAnnotated()}`,
				);
				const turns = screen.rowAt(alpha.row)?.cells.find((cell) => cell.col > alpha.endCol && cell.char.trim() !== "");
				assert.ok(turns?.char === "2", `the alpha row shows no 2 turns after its title\n${screen.dumpAnnotated()}`);
				assert.ok(
					tuiStylesDiffer(turns.style, alpha.dominantStyle),
					`number cell (${tuiStyleKey(turns.style)}) and text cell (${tuiStyleKey(alpha.dominantStyle)}) share a style`,
				);
				for (const head of [rowsHead, emptyHead, errorHead]) {
					assert.notEqual(
						fg(head.summary),
						fg(alpha),
						`the query summary ${JSON.stringify(head.summary.lineText.trim())} is not muted: it has the table cell's fg=${fg(alpha)}\n${screen.dumpAnnotated()}`,
					);
				}

				const noRows = only(screen, NO_ROWS);
				assert.ok(
					emptyHead.row < noRows.row && noRows.row < errorHead.row,
					`the empty card shows no "${NO_ROWS}" note\n${screen.dumpAnnotated()}`,
				);
				const failure = only(screen, FAILED);
				assert.ok(errorHead.row < failure.row, `the failed card shows no error text under its head\n${screen.dumpAnnotated()}`);

				assert.ok(
					tuiStylesDiffer(rowsHead.glyph.style, errorHead.glyph.style),
					`success glyph (${tuiStyleKey(rowsHead.glyph.style)}) and error glyph (${tuiStyleKey(errorHead.glyph.style)}) share a style`,
				);
				assert.equal(
					tuiStyleKey(emptyHead.glyph.style),
					tuiStyleKey(rowsHead.glyph.style),
					"an empty result is a success: its glyph must match the rows card's",
				);
				// Foreground only: the host already paints the failed card's background, so a background-inclusive key
				// would tell the error text apart from the table cell even when the plugin drew it in the body colour.
				const colors = [alpha, noRows, failure].map(fg);
				assert.equal(
					new Set(colors).size,
					colors.length,
					`table cell, empty note and error text must each have their own foreground: ${colors.join(" | ")}\n${screen.dumpAnnotated()}`,
				);
			},
			async assertTern({ screen }) {
				assert.deepEqual(await ternTexts(screen, ".sf-work-line .sf-work-text"), [LABEL, LABEL, LABEL]);
				const commands = await ternTexts(screen, ".sf-work-line .sf-work-cmd");
				assert.equal(commands.length, CALLS.length, `expected ${CALLS.length} call heads, got ${JSON.stringify(commands)}`);
				for (const [index, command] of commands.entries()) {
					assert.ok(command.startsWith('query="SELECT title'), `call head ${index} shows ${JSON.stringify(command)}`);
					assert.equal(command.includes('project="*"'), index < 2, `call head ${index} shows ${JSON.stringify(command)}`);
				}

				const cards = (await screen.tree(".sf-tool")).map((node) => node.className);
				assert.deepEqual(
					cards.map((className) => className.split(" ").find((name) => name.startsWith("st-"))),
					["st-done", "st-done", "st-error"],
					`card states: ${JSON.stringify(cards)}`,
				);
				const icons = (await screen.dump(".sf-work-line .sf-work-ic")).map((node) => node.color);
				assert.equal(icons.length, 3, `expected 3 status icons, got ${JSON.stringify(icons)}`);
				assert.equal(icons[1], icons[0], `the empty result's icon (${icons[1]}) differs from the rows result's (${icons[0]})`);
				assert.notEqual(icons[2], icons[0], `the failed call's icon has the success color ${icons[0]}`);

				assert.deepEqual(await ternTexts(screen, ".sf-tool .sf-tbl-row.head .sf-tbl-h"), ["title", "turns"]);
				assert.deepEqual(await ternTexts(screen, ".sf-tool .sf-tbl-body .sf-tbl-c"), [ALPHA.title, "2", BETA.title, "1"]);
				assert.deepEqual(await ternTexts(screen, ".sf-tool .sf-tbl-body .sf-t-num"), ["2", "1"]);
				const cell = await screen.findByText(".sf-tool .sf-tbl-c", ALPHA.title);
				const note = await screen.findByText(".sf-tool .sf-t-muted", NO_ROWS);
				assert.ok(cell !== undefined && note !== undefined, `the table cell or the muted "${NO_ROWS}" note is missing`);
				assert.ok(note.computed.visible && note.computed.rect[2] > 0, `the "${NO_ROWS}" note is not visible`);
				assert.notEqual(note.computed.color, cell.computed.color, `the "${NO_ROWS}" note has the table cell color ${cell.computed.color}`);

				assert.deepEqual(await screen.tree(".sf-tool.st-error .sf-tbl"), [], "the failed card draws a table");
				const [errorBody] = await screen.dump(".sf-tool.st-error .sf-ansi");
				assert.ok(errorBody?.visible === true && errorBody.rect[3] > 0, "the failed card shows no error output");
				assert.notEqual(
					errorBody.backgroundColor,
					cell.computed.backgroundColor,
					"the error output is not set apart from the result table",
				);
			},
		},
	],
});
