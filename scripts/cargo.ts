import * as path from "node:path";
import { z } from "@oh-my-pi/omptype/zod";

export const ROOT = path.resolve(import.meta.dir, "..");
const MANIFEST = path.join(ROOT, "engine", "Cargo.toml");
export const BINARY = `omp-sessions-engine${process.platform === "win32" ? ".exe" : ""}`;

export const DEV_FEATURES = ["--no-default-features", "--features", "prebuilt,ts"] as const;

/** `cargo <subcommand> --manifest-path engine/Cargo.toml <rest>`: the path goes before a `--` that `rest` may carry. */
export function cargoArgv([subcommand = "", ...rest]: readonly string[]): string[] {
	return ["cargo", subcommand, "--manifest-path", MANIFEST, ...rest];
}

const LIBRARY_PATH =
	process.platform === "darwin" ? "DYLD_FALLBACK_LIBRARY_PATH" : process.platform === "win32" ? "PATH" : "LD_LIBRARY_PATH";

const cargoMessage = z.union([
	z.object({ reason: z.literal("compiler-artifact"), target: z.object({ name: z.string() }), executable: z.string().nullable() }),
	z.object({ reason: z.literal("build-script-executed"), linked_paths: z.array(z.string()) }),
]);

export interface DevEngine {
	readonly binary: string;
	readonly env: Record<string, string | undefined>;
}

export function devEngine(): DevEngine {
	const args = ["build", ...DEV_FEATURES, "--bin", "omp-sessions-engine", "--message-format", "json-render-diagnostics"];
	const run = Bun.spawnSync(cargoArgv(args), { cwd: ROOT, stdout: "pipe", stderr: "inherit" });
	if (run.exitCode !== 0) throw new Error(`cargo ${args.join(" ")} failed with exit code ${run.exitCode}`);
	let binary: string | undefined;
	const libraries: string[] = [];
	for (const line of run.stdout.toString().split("\n")) {
		if (line.trim() === "") continue;
		const parsed = cargoMessage.safeParse(JSON.parse(line));
		if (!parsed.success) continue;
		const message = parsed.data;
		if (message.reason === "build-script-executed") {
			libraries.push(...message.linked_paths.map((entry) => entry.replace(/^[a-z-]+=/, "")));
		} else if (message.target.name === "omp-sessions-engine" && message.executable !== null) {
			binary = message.executable;
		}
	}
	if (binary === undefined) throw new Error(`cargo ${args.join(" ")} reported no omp-sessions-engine executable`);
	const inherited = Bun.env[LIBRARY_PATH];
	const searchPath = [...libraries, ...(inherited ? [inherited] : [])].join(path.delimiter);
	return { binary, env: { ...Bun.env, [LIBRARY_PATH]: searchPath } };
}
