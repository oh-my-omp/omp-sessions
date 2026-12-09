import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { z } from "@oh-my-pi/omptype/zod";
import { ptree } from "@oh-my-pi/pi-utils";
import { type DevEngine, devEngine } from "../scripts/cargo.ts";
import { EngineFailure } from "../src/engine/failure.ts";
import type { Logger } from "../src/engine/frames.ts";
import type { Context, Reply } from "../src/engine/protocol.ts";
import { type EngineProcess, type QueryOp, QueryProcesses } from "../src/engine/query.ts";
import { type Tap, traceEntry } from "./engine-tap.ts";

const TAP = path.join(import.meta.dir, "engine-tap.ts");
const SID = "01ff0000-0000-7000-8000-0000000000b1";
const QUESTIONS = ["first question", "second question"];
const USER_TEXT = "SELECT text FROM src.events WHERE kind = $kind ORDER BY seq";
const USER_ROWS: QueryOp = { op: "sql", query: USER_TEXT, params: { kind: "user" } };
const HEAVY: QueryOp = { op: "sql", query: "SELECT count(*) AS n FROM range(100000000000) AS t(i) WHERE hash(i) % 7 = 3" };
const quietLogger: Logger = { info() {}, warn() {} };

let engine: DevEngine;
let root: string;
let context: Context;
let traceCount = 0;

beforeAll(() => {
	engine = devEngine();
	root = realpathSync(mkdtempSync(path.join(os.tmpdir(), "omp-sessions-boundary-")));
	const sessionsDir = path.join(root, "sessions");
	const hereDir = path.join(sessionsDir, "--work--");
	mkdirSync(hereDir, { recursive: true });
	mkdirSync(path.join(root, "exports"));
	const entries = [
		{ type: "session", version: 3, id: SID, timestamp: "2026-01-01T00:00:00.000Z", cwd: "/work" },
		...QUESTIONS.map((text, index) => ({
			type: "message",
			id: `a000000${index + 1}`,
			parentId: index === 0 ? null : `a000000${index}`,
			timestamp: `2026-01-01T00:00:0${index + 1}.000Z`,
			message: { role: "user", content: [{ type: "text", text }], timestamp: Date.UTC(2026, 0, 1, 0, 0, index + 1) },
		})),
	];
	writeFileSync(path.join(hereDir, `2026-01-01T00-00-00-000Z_${SID}.jsonl`), entries.map((entry) => `${JSON.stringify(entry)}\n`).join(""));
	context = { sessionsDir, hereDir, cacheDir: path.join(root, "cache"), cwd: "/work" };
}, 900_000);

afterAll(() => {
	rmSync(root, { recursive: true, force: true });
});

class Harness {
	readonly spawned: EngineProcess[] = [];
	readonly traces: string[] = [];
	readonly processes: QueryProcesses;
	readonly #taps: Tap[];

	constructor(taps: readonly Tap[] = []) {
		this.#taps = [...taps];
		this.processes = new QueryProcesses(quietLogger, async () => this.#spawn());
	}

	#spawn(): EngineProcess {
		const tap = this.#taps.shift();
		let command = [engine.binary, "query"];
		if (tap !== undefined) {
			const trace = path.join(root, `trace-${++traceCount}.jsonl`);
			this.traces.push(trace);
			command = [process.execPath, TAP, tap, trace, ...command];
		}
		const child = ptree.spawn(command, { stdin: "pipe", stderr: "full", env: engine.env });
		this.spawned.push(child);
		return child;
	}

	pids(): number[] {
		return this.spawned.map((child) => child.pid);
	}

	pid(index: number): number {
		const child = this.spawned[index];
		if (child === undefined) throw new Error(`no engine process #${index} was spawned`);
		return child.pid;
	}

	trace(index: number): string {
		const file = this.traces[index];
		if (file === undefined) throw new Error(`no tap #${index} was spawned`);
		return file;
	}
}

const requestFrame = z.object({ id: z.number(), op: z.string() });
const responseFrame = z.object({ id: z.number(), ok: z.boolean(), error: z.object({ kind: z.string() }).optional() });

function wire(file: string) {
	const entries = existsSync(file)
		? readFileSync(file, "utf8")
				.split("\n")
				.filter((line) => line !== "")
				.map((line) => traceEntry.parse(JSON.parse(line)))
		: [];
	return {
		engine: entries.flatMap((entry) => (entry.dir === "spawn" ? [entry.pid] : [])).at(0),
		written: entries.flatMap((entry) => (entry.dir === "in" ? [requestFrame.parse(JSON.parse(entry.line))] : [])),
		forwarded: entries.flatMap((entry) => (entry.dir === "in" && !entry.dropped ? [requestFrame.parse(JSON.parse(entry.line))] : [])),
		answered: entries.flatMap((entry) => (entry.dir === "out" ? [responseFrame.parse(JSON.parse(entry.line))] : [])),
	};
}

function alive(pid: number): boolean {
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

async function until(holds: () => boolean, ms: number): Promise<boolean> {
	const deadline = Date.now() + ms;
	while (!holds()) {
		if (Date.now() > deadline) return false;
		await Bun.sleep(20);
	}
	return true;
}

async function within<T>(promise: Promise<T>, ms: number, what: string): Promise<T> {
	const { promise: late, reject } = Promise.withResolvers<never>();
	const timer = setTimeout(() => reject(new Error(`${what} did not settle within ${ms} ms`)), ms);
	try {
		return await Promise.race([promise, late]);
	} finally {
		clearTimeout(timer);
	}
}

async function failure(call: Promise<Reply>): Promise<EngineFailure> {
	let reply: Reply;
	try {
		reply = await call;
	} catch (error) {
		if (error instanceof EngineFailure) return error;
		throw error;
	}
	throw new Error(`the call answered ${JSON.stringify(reply)} instead of failing`);
}

async function expectUserRows(processes: QueryProcesses, sessionId: string): Promise<void> {
	const reply = await within(processes.call(sessionId, USER_ROWS, context, undefined), 20_000, "the indexed query");
	expect(reply).toEqual({ kind: "sqlRows", columns: ["text"], rows: QUESTIONS.map((text) => ({ text })), truncated: false });
}

async function expectReaped(target: Pick<QueryProcesses, "close">, pids: readonly number[]): Promise<void> {
	await within(target.close(), 10_000, "close");
	expect(await until(() => pids.every((pid) => !alive(pid)), 2_000)).toBe(true);
}

async function expectAbortPropagates(harness: Harness, sessionId: string): Promise<void> {
	const controller = new AbortController();
	const running = harness.processes.call(sessionId, HEAVY, context, controller.signal);
	const sentHeavy = (): number | undefined =>
		harness.traces.length === 0
			? undefined
			: wire(harness.trace(harness.traces.length - 1)).written.findLast((frame) => frame.op === "sql")?.id;
	await until(() => sentHeavy() !== undefined, 10_000);
	const id = sentHeavy();
	if (id === undefined) throw new Error("the query frame never reached the engine wire");
	controller.abort();
	const stopped = await within(failure(running), 3_000, "the aborted query");
	expect(stopped.kind).toBe("aborted");
	const { forwarded, answered } = wire(harness.trace(harness.traces.length - 1));
	expect(forwarded).toContainEqual({ op: "cancel", id });
	expect(answered.find((frame) => frame.id === id)).toEqual({ id, ok: false, error: { kind: "aborted" } });
}

describe("QueryProcesses ↔ omp-sessions-engine over NDJSON stdio", () => {
	test("indexed SQL with tagged params and export runs on one engine process whose main schema survives between calls", async () => {
		const harness = new Harness();
		try {
			await expectUserRows(harness.processes, "s1");
			expect([...new Bun.Glob("**/*.parquet").scanSync(context.cacheDir)].length).toBeGreaterThan(0);
			const tagged = await harness.processes.call(
				"s1",
				{
					op: "sql",
					query: "SELECT $empty = '' AS blank, $missing IS NULL AS absent, $n + 1 AS next, $flag AS flag",
					params: { empty: "", missing: null, n: 41, flag: true },
				},
				context,
				undefined,
			);
			expect(tagged).toEqual({
				kind: "sqlRows",
				columns: ["blank", "absent", "next", "flag"],
				rows: [{ blank: true, absent: true, next: 42, flag: true }],
				truncated: false,
			});
			const target = path.join(root, "exports", "questions.csv");
			const exported = await harness.processes.call(
				"s1",
				{ op: "export", query: USER_TEXT, params: { kind: "user" }, path: target, format: "csv" },
				context,
				undefined,
			);
			expect(exported).toEqual({ kind: "exported", path: target, format: "csv", rows: 2, columns: ["text"] });
			expect(readFileSync(target, "utf8")).toBe(`text\n${QUESTIONS.join("\n")}\n`);
			await harness.processes.call("s1", { op: "sql", query: "CREATE TABLE notes AS SELECT 42 AS answer" }, context, undefined);
			expect(await harness.processes.call("s1", { op: "sql", query: "SELECT answer FROM notes" }, context, undefined)).toEqual({
				kind: "sqlRows",
				columns: ["answer"],
				rows: [{ answer: 42 }],
				truncated: false,
			});
			expect(harness.pids()).toHaveLength(1);
		} finally {
			await harness.processes.close();
		}
	}, 60_000);

	test("an abort puts a cancel frame on the wire, ends the call as aborted, and the same engine keeps serving", async () => {
		const harness = new Harness(["pass"]);
		try {
			await expectAbortPropagates(harness, "s1");
			const writtenBefore = wire(harness.trace(0)).written.length;
			const early = await failure(harness.processes.call("s1", USER_ROWS, context, AbortSignal.abort()));
			expect([early.kind, early.message]).toEqual(["aborted", "the sql call was cancelled before it started"]);
			expect(wire(harness.trace(0)).written).toHaveLength(writtenBefore);
			await expectUserRows(harness.processes, "s1");
			expect(harness.pids()).toHaveLength(1);
		} finally {
			await harness.processes.close();
		}
	}, 60_000);

	test("malformed reply frames fail the pending call as engine_exited without hanging, and the next call runs on a new engine", async () => {
		const harness = new Harness(["garbage", "schema"]);
		try {
			const garbled = await within(failure(harness.processes.call("s1", USER_ROWS, context, undefined)), 10_000, "the garbled reply");
			expect(garbled.kind).toBe("engine_exited");
			expect(garbled.message).toContain("is not a response frame");
			const mismatched = await within(failure(harness.processes.call("s1", USER_ROWS, context, undefined)), 10_000, "the mismatched reply");
			expect(mismatched.kind).toBe("engine_exited");
			expect(mismatched.message).toContain("columns does not match the protocol");
			await expectUserRows(harness.processes, "s1");
			const abandoned = [harness.pid(0), harness.pid(1), ...harness.traces.map((file) => wire(file).engine ?? -1)];
			expect(await until(() => abandoned.every((pid) => pid > 0 && !alive(pid)), 3_000)).toBe(true);
			expect(alive(harness.pid(2))).toBe(true);
		} finally {
			await harness.processes.close();
		}
	}, 60_000);

	test("a SIGKILLed engine fails its call as engine_exited and the next call spawns a new engine", async () => {
		const harness = new Harness();
		try {
			await expectUserRows(harness.processes, "s1");
			const running = harness.processes.call("s1", HEAVY, context, undefined);
			await Bun.sleep(200);
			process.kill(harness.pid(0), "SIGKILL");
			const crashed = await within(failure(running), 5_000, "the crashed call");
			expect(crashed.kind).toBe("engine_exited");
			expect(crashed.message).toContain("signal SIGKILL");
			await expectUserRows(harness.processes, "s1");
			expect(harness.pid(1)).not.toBe(harness.pid(0));
			expect([alive(harness.pid(0)), alive(harness.pid(1))]).toEqual([false, true]);
			process.kill(harness.pid(1), "SIGKILL");
			await harness.spawned[1]?.proc.exited;
			const lost = await within(
				failure(harness.processes.call("s1", USER_ROWS, context, undefined)),
				5_000,
				"the call after an idle crash",
			);
			expect(lost.kind).toBe("engine_exited");
			expect(lost.message).toContain("the tables, views and macros in main are lost");
			await expectUserRows(harness.processes, "s1");
			expect(harness.pids()).toHaveLength(3);
		} finally {
			await harness.processes.close();
		}
	}, 60_000);

	test("switching sessions and closing (session_switch, session_shutdown) reap every engine process, also mid-query", async () => {
		const harness = new Harness();
		try {
			await expectUserRows(harness.processes, "s1");
			await expectUserRows(harness.processes, "s2");
			expect(await until(() => !alive(harness.pid(0)), 3_000)).toBe(true);
			expect(alive(harness.pid(1))).toBe(true);
			const ended = failure(harness.processes.call("s2", HEAVY, context, undefined));
			await expectReaped(harness.processes, harness.pids());
			expect((await within(ended, 5_000, "the query running at close")).kind).toBe("aborted");
		} finally {
			await harness.processes.close();
		}
	}, 60_000);
});

describe("tamper counterexamples: each boundary oracle turns red when its invariant is broken", () => {
	test("reply frames corrupted on the wire turn the indexed-query oracle red", async () => {
		const harness = new Harness(["schema"]);
		try {
			await expect(expectUserRows(harness.processes, "s1")).rejects.toThrow();
		} finally {
			await harness.processes.close();
		}
	}, 60_000);

	test("cancel frames dropped on the wire turn the abort oracle red", async () => {
		const harness = new Harness(["drop-cancel"]);
		try {
			await expect(expectAbortPropagates(harness, "s1")).rejects.toThrow("did not settle");
			const { written, forwarded } = wire(harness.trace(0));
			expect(written.some((frame) => frame.op === "cancel")).toBe(true);
			expect(forwarded.some((frame) => frame.op === "cancel")).toBe(false);
		} finally {
			const behind = wire(harness.trace(0)).engine;
			if (behind !== undefined) process.kill(behind, "SIGKILL");
			await harness.processes.close();
		}
	}, 60_000);

	test("a close that leaves the engine running turns the reaping oracle red", async () => {
		const harness = new Harness();
		try {
			await expectUserRows(harness.processes, "s1");
			const leaky: Pick<QueryProcesses, "close"> = { close: () => Promise.resolve() };
			await expect(expectReaped(leaky, harness.pids())).rejects.toThrow();
			expect(alive(harness.pid(0))).toBe(true);
		} finally {
			await harness.processes.close();
		}
		expect(alive(harness.pid(0))).toBe(false);
	}, 60_000);
});
