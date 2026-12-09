import { appendFileSync } from "node:fs";
import { z } from "@oh-my-pi/omptype/zod";
import { eachLine } from "../src/engine/query.ts";

const TAPS = ["pass", "garbage", "schema", "drop-cancel"] as const;
export type Tap = (typeof TAPS)[number];

export const traceEntry = z.union([
	z.object({ dir: z.literal("spawn"), pid: z.number() }),
	z.object({ dir: z.literal("in"), line: z.string(), dropped: z.boolean() }),
	z.object({ dir: z.literal("out"), line: z.string(), sent: z.string() }),
]);
export type TraceEntry = z.infer<typeof traceEntry>;

const framed = z.object({ id: z.number() });
const cancelFrame = z.object({ op: z.literal("cancel"), id: z.number() });

function frame(line: string): unknown {
	try {
		return JSON.parse(line);
	} catch {
		return undefined;
	}
}

function sent(tap: Tap, line: string): string {
	switch (tap) {
		case "garbage":
			return "engine-tap: this line is not a response frame";
		case "schema":
			return JSON.stringify({
				id: framed.parse(frame(line)).id,
				ok: true,
				result: { kind: "sqlRows", columns: "text", rows: [], truncated: false },
			});
		case "pass":
		case "drop-cancel":
			return line;
		default: {
			const unreachable: never = tap;
			throw new Error(`unknown tap ${String(unreachable)}`);
		}
	}
}

async function serve(tap: Tap, trace: string, command: string[]): Promise<number> {
	const record = (entry: TraceEntry): void => appendFileSync(trace, `${JSON.stringify(entry)}\n`);
	const engine = Bun.spawn(command, { stdin: "pipe", stdout: "pipe", stderr: "inherit" });
	record({ dir: "spawn", pid: engine.pid });
	const out = Bun.stdout.writer();
	void eachLine(Bun.stdin.stream(), (line) => {
		const dropped = tap === "drop-cancel" && cancelFrame.safeParse(frame(line)).success;
		record({ dir: "in", line, dropped });
		if (dropped) return;
		engine.stdin.write(`${line}\n`);
		engine.stdin.flush();
	}).then(() => engine.stdin.end());
	await eachLine(engine.stdout, (line) => {
		const answer = sent(tap, line);
		record({ dir: "out", line, sent: answer });
		out.write(`${answer}\n`);
		out.flush();
	});
	await out.end();
	return engine.exited;
}

if (import.meta.main) {
	const [name = "", trace = "", ...command] = Bun.argv.slice(2);
	const tap = TAPS.find((candidate) => candidate === name);
	if (tap === undefined || trace === "" || command.length === 0) {
		process.stderr.write(`usage: bun test/engine-tap.ts ${TAPS.join("|")} <trace file> <engine command…>\n`);
		process.exit(2);
	}
	process.exit(await serve(tap, trace, command));
}
