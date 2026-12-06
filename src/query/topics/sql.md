# Indexed SQL over session history

`session_query` is the indexed DuckDB SQL & export companion to omp's native `archive` eval global. Stay on `archive.*` for finding sessions, full-text search, prompts, recaps, and simple `calls`/`grep`/`stats`/`transcript` views; escalate to `await tool.session_query({ ... })` inside the same eval cell for arbitrary SQL analytics, token/cost/latency metrics, active-branch semantic events, all-branch raw JSONL, persistent `main.*` tables, or Parquet/CSV/JSON export.

## Scope (mirrors `archive`)

- `project`: omitted → current project; `"*"` → every project; otherwise a project path (`~` and relative paths resolve against the session cwd).
- `sids`: explicit session ids, unique id prefixes, or `.jsonl` file paths (directly accepts `id` or `file` returned by `archive`).
- `subagents`: `true` by default; pass `false` to load root transcripts only.
- `since` (inclusive) / `until` (exclusive): prune session files before indexing. Accepts ages (`"90m"`, `"36h"`, `"8d"`, `"2w"`), local calendar dates (`"2026-11-16"`), or ISO date-times.
- When your SQL references only `main.*`, no sessions are scanned even if scope fields are omitted.

## Schema `src`: indexed relations for this call

Built when the call starts and dropped when it ends. Transcripts are synced incrementally into a persistent ZSTD Parquet columnar index under omp's agent cache directory (keyed by file identity; cold past months compact automatically into monthly Parquet bundles), so `src.events` benefits from DuckDB column projection and row-group zone-map pruning across repeated queries. Only relations named by the SQL parse tree are built.

- `src.files`(sid, agent, parent, project, file, bytes, modified): each transcript file in scope (root has `agent = ''`, subagents carry their parent agent id).
- `src.sessions`(sid, project, cwd, title, created, modified, status, assistant_turns, size, parent, file, artifacts_dir, local_dir): root session metadata plus real disk paths (`file`, and `artifacts_dir` / `local_dir` when present so `eval` can `read(path)` historical artifacts or local files directly).
- `src.transcripts`(sid, agent, parent, title, created, parent_session, file, entries, on_branch, events, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, cost_total): active-branch size and aggregated token/cost totals per transcript, served directly from index metadata without scanning event rows.
- `src.events`(sid, agent, seq, turn, t, kind, entry, block, line, call_id, tool, status, result_entry, dur_ms, model, provider, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, cost_total, text, data): active-branch events (`user`, `developer`, `thinking`, `say`, `call`, `irc_out`, `irc_in`, `dispatch`, `subresult`, `exec`, `marker`). Usage/cost columns are populated on the first emitted event of each assistant message so `SUM(cost_total)` and `SUM(input_tokens)` never double-count. Long text ends with `…[clipped: N chars total]`; join `src.entries` on `(file, id = entry)` via `src.files` when you need the unclipped raw JSONL line.
- `src.entries`(file, json, type, id, parent_id, t): every raw JSONL line read in place from disk, across ALL branches (including `/rewind` abandoned branches and non-message entries). Join to `src.files` on `file`.
- `src.<name>`: each `{ name, sids?, agent? }` entry in `tables` materialized from the corresponding transcript events.

Each entry in `params.bindings` pairs `kind` with only its matching value field (omit all value fields for kinds without one), using unique `$key` names across the call; e.g. `params: { bindings: [{ key: "note", kind: "empty_text" }, { key: "missing", kind: "null" }, { key: "ok", kind: "boolean", boolean: false }, { key: "count", kind: "number", number: 0 }] }`.

## Schema `main`: results that last

Tables, views and macros created without a schema (`CREATE TABLE hot AS SELECT …`) persist across calls for the rest of this omp session in the session's dedicated query process (up to 4 GB RAM, spilling to a private temp dir). `/new`, resume, fork or ending the session closes the process; an unexpected exit reports `engine_exited`.

## Result size & Export (`export_to`)

- Without `export_to`, queries return at most 1000 rows by default within a 16 MiB character budget (`truncated: true` if cut).
- Setting `export_to: { path, format }` writes the full single-`SELECT` result with DuckDB `COPY` (`parquet`, `csv`, or `json`) from an isolated writer engine to an absolute path outside the omp sessions and cache directories (requires `write` approval).

## What SQL may do

- Admitted: `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `CREATE`, `ALTER`, `DROP`, `EXPLAIN`. Multi-statement scripts return the last statement's result (`params` binds single statements only).
- Refused: `ATTACH`, `INSTALL`, `LOAD`, `SET`, `CALL`, `PRAGMA`, `COPY`, `EXPORT`. File reads are locked to omp's sessions directory and the Parquet index directory; no files can be written except via `export_to`.

```js
const hits = await archive.search("rate limit", { project: "*", silent: true });
const { details } = await tool.session_query({
  sids: hits.map((h) => h.id),
  query: `
    SELECT tool, count(*) AS calls,
           count(*) FILTER (WHERE status = 'error') AS errors,
           round(quantile_cont(dur_ms, 0.95)) AS p95_ms
    FROM src.events
    WHERE kind = 'call'
    GROUP BY tool
    ORDER BY calls DESC
  `,
});

const costByModel = await tool.session_query({
  project: "*",
  since: "30d",
  query: `
    SELECT model,
           count(DISTINCT sid) AS sessions,
           round(sum(cost_total), 4) AS usd,
           sum(input_tokens) AS inp,
           sum(cache_read_tokens) AS cache_read
    FROM src.events
    WHERE model IS NOT NULL
    GROUP BY model
    ORDER BY usd DESC
  `,
});
```
