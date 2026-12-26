# Changelog

## [Unreleased]

## [0.6.6] - 2026-12-26

### Changed

- Updated the shared copies of `internal-url.ts`, `tool-entry.ts` to oh-my-omp/shared@afd2c4e.

## [0.6.5] - 2026-12-26

### Changed

- Updated the shared copies of `internal-url.ts`, `tool-entry.ts` to oh-my-omp/shared@b91d813.

## [0.6.4] - 2026-12-23

### Changed

- Updated the shared copy of `tool-entry.ts` to oh-my-omp/shared@cdfac9e.
- Changed the session_query tool description to a short body that indexes the SQL help topic

## [0.6.3] - 2026-12-13

### Fixed

- The `session_query` card's "No rows", "N more rows" and truncation notes are muted in the terminal and in Tern, and in the terminal its query summary is muted and a failed call's error text takes the error color; all of them used to take the plain text color

## [0.6.2] - 2026-12-10

### Fixed

- A query process that writes a line that is not a protocol frame is now stopped after its pending `session_query` calls fail with `engine_exited`, so the next call starts a new engine instead of failing again on the same one

## [0.6.1] - 2026-12-08

### Changed

- Updated the shared copy of `tool-entry.ts` to oh-my-omp/shared@f01c91d.

## [0.6.0] - 2026-12-07

### Breaking Changes

- Retired the `sessions://` URL scheme and all `read`/`grep`/`glob` extensions (`help://read/urls` grammar, timeline rendering, `jq`, grep tree, and `omp-sessions-engine read`), leaving everyday session discovery, search, and reading to omp's native `archive` and `session://`; removed the `url` columns and `sessions://` reference rewriting from `src.sessions`, `src.transcripts`, and `src.events`, and bumped the wire protocol to version 2
- Aligned `session_query` scope parameters with native `archive`: replaced `from`, `agents`, and `agent_scope` with `project` (omitted = current project, `"*"` = all projects, or a project path), `sids` (ids, prefixes, or `.jsonl` file paths), `subagents` (default `true`), and `since`/`until` file-level time pruning

### Added

- Added an on-demand `tool_result` bridge on `read help://eval/archive` that injects concise escalation context pointing to `tool.session_query` and `help://session_query/sql` without adding always-on system prompt noise
- Replaced the per-file binary cold cache with a persistent, lock-free ZSTD Parquet columnar index under `~/.omp/agent/cache/omp-sessions/index-v1/` (incremental per-transcript shards plus automatic monthly compaction for cold past months) so DuckDB serves `src.events` via `read_parquet` with column projection and row-group zone-map pruning
- Promoted analytical columns on `src.events` and `src.transcripts` (`dur_ms`, `model`, `provider`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `reasoning_tokens`, `cost_total`) and exposed real disk paths (`file`, `artifacts_dir`, `local_dir`) on `src.sessions`

## [0.5.1] - 2026-12-06

### Changed

- The `session_query` card draws its result from `details` instead of the JSON text: returned rows as a table with the query's columns (the first 10 rows until the card is expanded), changed rows and exports as key–value rows; in a plain terminal the card's first row is a head with a status glyph, `Session Query` and the arguments, query first, and in Tern the native tool card gives the head. The JSON text the model receives and its 8192-character cap are unchanged

## [0.5.0] - 2026-12-02

### Breaking Changes

- The URL scheme is now `sessions://` instead of `session://`, because omp 19.4.0 owns `session://` as a built-in (it lists the project's sessions and renders one whole transcript) and the plugin's registration of it failed with `omp-sessions: omp owns session://`; every route keeps its path under `sessions://` (`sessions://<sid>/timeline`, `sessions://<sid>/entry/<id>`, `sessions://here/agents`, `sessions://here/<date>/*/timeline`), and the `url` columns of `session_query` and the references the engine rewrites now start with `sessions://`; transcripts already in the cold cache are parsed again on their first read, so their references are rewritten to `sessions://` as well

## [0.4.0] - 2026-11-28

### Breaking Changes

- `session_query.params` changes from a named scalar map to `{ bindings: [{ key, kind, text?, number?, boolean? }] }`, with `kind: "null"` for SQL `NULL` and `kind: "empty_text"` for an empty string, so SQL `NULL`, an empty string, `false` and `0` remain expressible when empty argument values are omitted; `agent_scope: "root_only"` replaces `agents: []` for root transcripts only.

## [0.3.0] - 2026-11-24

### Breaking Changes

- `session_query` takes one flat request instead of an `action`: `query` is the DuckDB SQL, `from` (`"here"` or `"all"`), `sids`, `agents` and `tables` choose the relations it reads, and `export_to` writes the result to a file instead of returning it; the `sid`, `agent`, `type`, `offset`, `limit`, `path` and `format` parameters are gone
- The `agents` and `events` actions are gone: a transcript tree comes from `read session://<sid>/agents` (or `session://here/agents`) and a page of active-branch events from `read session://<sid>/events?type=…&agent=…&limit=…&offset=…` (or `session://here/events`), each as JSON with `rows` and, for events, `total`, `offset` and `next`
- `tables` is now an array of `{name, sids?, agent?}` entries that materialize named event tables in schema `src`, instead of JSON text of pre-built rows, and `params` is an object of named `$key` bindings instead of JSON text that also accepted positional arrays

## [0.2.0] - 2026-11-22

### Breaking Changes

- `session_query` no longer has the `sessions` action or its `project`, `text`, `since` and `until` parameters; a `sessions` call fails with `bad_request` naming omp's `archive` eval global, which lists sessions, searches prompts and reads recaps
- `session://find`, `session://README` and the three `sessions.jsonl` URLs are gone, and `src.sessions` has no `recap` column; the `session://` grammar is now at `help://read/urls`

### Changed

- `session://` reads and `session_query` calls run in a separate engine process (Rust, `engine/`) instead of inside omp, so omp's memory no longer grows with the sessions a query reads; `sql` and `export` run in one query process per omp session, which keeps the tables created in `main` until `/new` or exit
- The engine binary is downloaded from the GitHub Release of the installed version on first use and checked against the sha256 that Release's `digests.json` lists; the DuckDB native addon (`@duckdb/node-api`) is no longer installed
- A transcript whose last message is more than 24 hours old is parsed once and kept under omp's agent cache directory (`omp-sessions`), so repeated reads and queries of it skip the session file; transcripts still being written are read from the file every time
- Failures name their kind: `session://: <kind>: <message>` for reads and `session_query <action> failed: <kind>: <message>` for tool calls, with kinds such as `not_found`, `query_failed`, `aborted`, `engine_exited` and `engine_unavailable`

## [0.1.23] - 2026-11-20

### Fixed

- A sid-prefix lookup now also matches header-named session files when a stamped name shares the prefix, and distinct ids from stamped names and headers make the prefix ambiguous
- A session file whose name carries no timestamp (one kept under its own name, such as `current.jsonl`, after `omp --resume <path>`) is now reachable: its date directory, its date URL and its sid-prefix URL resolve it, taking the id and creation date from its header. Such a file was listed in `sessions.jsonl` but `session://<sid>` reported it missing. Stamped names keep their id and date from the name, and a stamped file still wins a shared id; a date directory lists an id shared by several files of that day once, and its URL opens the stamped file, or without one the file whose name sorts first.

## [0.1.22] - 2026-11-19

### Changed

- Updated the shared copy of `i18n.ts` to oh-my-omp/shared@33dbe00.

## [0.1.21] - 2026-11-15

### Security

- `session_query` `export` now refuses a target that reaches the omp sessions directory under another spelling (different letter case, a Windows 8.3 short name) or through a symbolic link; such a target used to be written into the sessions directory

## [0.1.20] - 2026-11-12

### Changed

- omp-sessions publishes from a daily release instead of a patch version on every push to `main`: installs come from the `release` branch (`https://github.com/oh-my-omp/omp-sessions#release`), and the package declares `omomp.changelog` and ships `CHANGELOG.md`, so the merged What's New shows what changed here.
