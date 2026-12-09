import { ptree } from "@oh-my-pi/pi-utils";
import { engineBinary } from "./binary.ts";
import { aborted, EngineFailure } from "./failure.ts";
import { forwardLog, type Logger, parseResponse, replyOf, requestFrame } from "./frames.ts";
import type { Cancel, Context, Op, Reply, Response } from "./protocol.ts";

export type QueryOp = Extract<Op, { op: "sql" | "export" }>;

const CLOSE_GRACE_MS = 5000;

export type EngineProcess = ptree.ChildProcess<"pipe">;

export type SpawnEngine = () => Promise<EngineProcess>;

interface Pending {
	readonly resolve: (response: Response) => void;
	readonly reject: (failure: EngineFailure) => void;
}

function exitDescription(exitCode: number | null, signal: number | NodeJS.Signals | null): string {
	if (signal !== null) return `signal ${signal}`;
	if (exitCode !== null) return `exit code ${exitCode}`;
	return "unknown status";
}

export async function eachLine(stream: ReadableStream<Uint8Array>, line: (text: string) => void): Promise<void> {
	const decoder = new TextDecoder();
	let buffered = "";
	for await (const chunk of stream) {
		buffered += decoder.decode(chunk, { stream: true });
		let end = buffered.indexOf("\n");
		while (end >= 0) {
			line(buffered.slice(0, end));
			buffered = buffered.slice(end + 1);
			end = buffered.indexOf("\n");
		}
	}
	buffered += decoder.decode();
	if (buffered !== "") line(buffered);
}

class QueryProcess {
	readonly #child: EngineProcess;
	readonly #pending = new Map<number, Pending>();
	#nextId = 1;
	#exited: EngineFailure | null = null;
	readonly #closed: Promise<void>;

	constructor(child: EngineProcess, logger: Logger) {
		this.#child = child;
		const stderr = child.stderr;
		const logs = stderr === undefined ? Promise.resolve() : eachLine(stderr, (line) => forwardLog(logger, line));
		const responses = eachLine(child.stdout, (line) => this.#answer(line));
		this.#closed = Promise.allSettled([child.exited, logs, responses]).then(() => this.#exit());
	}

	#answer(line: string): void {
		if (line.trim() === "") return;
		let response: Response;
		try {
			response = parseResponse(line);
		} catch (error) {
			if (error instanceof EngineFailure) this.#abandon(error);
			return;
		}
		const pending = this.#pending.get(response.id);
		if (pending === undefined) return;
		this.#pending.delete(response.id);
		pending.resolve(response);
	}

	#failAll(failure: EngineFailure): void {
		for (const pending of this.#pending.values()) pending.reject(failure);
		this.#pending.clear();
	}

	#abandon(failure: EngineFailure): void {
		this.#exited ??= failure;
		this.#failAll(failure);
		this.#child.kill();
	}

	#exit(): void {
		this.#exited = new EngineFailure(
			"engine_exited",
			`the query process exited (${exitDescription(this.#child.exitCode, this.#child.proc.signalCode)}); the tables, views and macros in main are lost`,
		);
		this.#failAll(this.#exited);
	}

	#write(frame: string): boolean {
		try {
			this.#child.stdin.write(frame);
			this.#child.stdin.flush();
			return true;
		} catch {
			return false;
		}
	}

	#cancel(id: number): void {
		const cancel: Cancel = { op: "cancel", id };
		this.#write(`${JSON.stringify(cancel)}\n`);
	}

	async call(op: QueryOp, context: Context, signal: AbortSignal | undefined): Promise<Reply> {
		if (this.#exited !== null) throw this.#exited;
		if (signal?.aborted) throw aborted(`the ${op.op} call was cancelled before it started`);
		const id = this.#nextId++;
		const { promise, resolve, reject } = Promise.withResolvers<Response>();
		this.#pending.set(id, { resolve, reject });
		const onAbort = (): void => this.#cancel(id);
		signal?.addEventListener("abort", onAbort, { once: true });
		try {
			if (!this.#write(requestFrame(id, context, op))) {
				this.#pending.delete(id);
				await this.#closed;
				throw this.#exited ?? new EngineFailure("engine_exited", "the query process stopped reading requests");
			}
			return replyOf(await promise);
		} finally {
			signal?.removeEventListener("abort", onAbort);
		}
	}

	async close(): Promise<void> {
		for (const id of this.#pending.keys()) this.#cancel(id);
		try {
			this.#child.stdin.end();
		} catch {}
		const timer = setTimeout(() => this.#child.kill(undefined, 0), CLOSE_GRACE_MS);
		try {
			await this.#closed;
		} finally {
			clearTimeout(timer);
		}
	}

	get exited(): boolean {
		return this.#exited !== null;
	}
}

async function spawnReleasedEngine(): Promise<EngineProcess> {
	const binary = await engineBinary(undefined);
	return ptree.spawn([binary, "query"], { stdin: "pipe", stderr: "full" });
}

interface Open {
	readonly sessionId: string;
	readonly process: Promise<QueryProcess>;
}

export class QueryProcesses {
	readonly #logger: Logger;
	readonly #spawn: SpawnEngine;
	#open: Open | null = null;

	constructor(logger: Logger, spawn: SpawnEngine = spawnReleasedEngine) {
		this.#logger = logger;
		this.#spawn = spawn;
	}

	async call(sessionId: string, op: QueryOp, context: Context, signal: AbortSignal | undefined): Promise<Reply> {
		if (this.#open?.sessionId !== sessionId) {
			void this.close();
			this.#open = { sessionId, process: this.#spawn().then((child) => new QueryProcess(child, this.#logger)) };
		}
		const open = this.#open;
		let process: QueryProcess;
		try {
			process = await open.process;
		} catch (error) {
			if (this.#open === open) this.#open = null;
			throw error;
		}
		try {
			return await process.call(op, context, signal);
		} finally {
			if (process.exited && this.#open === open) this.#open = null;
		}
	}

	close(): Promise<void> {
		const open = this.#open;
		if (open === null) return Promise.resolve();
		this.#open = null;
		return open.process.then(
			(process) => process.close(),
			() => undefined,
		);
	}
}
