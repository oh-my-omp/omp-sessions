const ARCHIVE_HELP_RE = /^help:\/{1,2}eval\/archive(?::|$|\?|#)/i;

export const ARCHIVE_BRIDGE_CONTEXT = [
	"Indexed SQL & deep analytics extension (`omp-sessions`):",
	"- Stay on native `archive.*` for listing sessions, full-text search, prompts, recaps, and simple calls/grep/stats/transcripts.",
	"- Escalate to `await tool.session_query({ ... })` inside the same eval cell when you need indexed DuckDB SQL (joins, percentiles, CTEs, persistent `main.*` tables, `export_to` parquet/csv/json), token/cost/cache usage or tool latency (`dur_ms`) analytics, active-branch semantic events (`irc`/`dispatch`/`marker`/`developer`/`exec`), raw JSONL across all branches including `/rewind` (`src.entries`), or historical `artifacts_dir`/`local_dir` paths.",
	'- Scope options mirror `archive`: `project` (omitted = current project, `"*"` = all, or a path), `sids` (ids, prefixes, or `file` paths from `archive`), `subagents` (default `true`), `since`/`until` (`"90m"`, `"8d"`, `"2026-11-16"`, ISO date-time).',
	"- Read `help://session_query/sql` before writing a query.",
].join("\n");

export function isArchiveHelpRead(toolName: string, input: unknown): boolean {
	if (toolName !== "read") return false;
	if (typeof input !== "object" || input === null || !("path" in input)) return false;
	const raw = (input as { path?: unknown }).path;
	return typeof raw === "string" && ARCHIVE_HELP_RE.test(raw.trim());
}

export function archiveBridgeResult(event: {
	readonly toolName: string;
	readonly input: unknown;
	readonly isError: boolean;
}): { readonly additionalContext: string } | undefined {
	if (event.isError) return undefined;
	if (!isArchiveHelpRead(event.toolName, event.input)) return undefined;
	return { additionalContext: ARCHIVE_BRIDGE_CONTEXT };
}
