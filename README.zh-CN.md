# omp-sessions

[English](README.md) | 简体中文

- **与原生 `archive` 融合**
  - 零额外 URL 协议 — 功能：不注册 `read`/`grep`/`glob` 协议扩展，`session://`、`history://` 与 `archive` 完全交由 omp 原生承担，让模型只维护一套主力历史查询心智。
  - `help://eval/archive` 按需联动 — 功能：监听 `tool_result`，只在模型读取 `help://eval/archive` 时通过 `additionalContext` 附带一小段升级指引，说明需要索引化 DuckDB SQL、token/cost/耗时分析、活跃分支语义事件、全分支原始 JSONL 或导出时在同一个 eval cell 调用 `tool.session_query`（详见 `help://session_query/sql`）。平时零常驻系统提示词负担。
- **`session_query` 工具（基于持久列式索引的 DuckDB SQL 与导出）**
  - 工具注册与启用 — 功能：以 `discoverable` 且未启用状态注册 `session_query`，再在 `session_start` 经 `applyActiveTools` 按规范顺序启用，保证 `/restart` 前后基础 system prompt 稳定。实例：eval 单元里 `(await tool.session_query({ project: "*", since: "7d", query: "select model, round(sum(cost_total), 4) usd from src.events group by model" })).details`。
  - 与 `archive` 对齐的作用域参数 — 功能：支持 `project`（省略=当前项目、`"*"`=全部项目、或指定项目路径）、`sids`（会话 id、唯一前缀或 `archive` 返回的 `.jsonl` 文件路径）、`subagents`（默认 `true`）与 `since`/`until`（`"90m"`、`"8d"`、`"2w"`、`"2026-11-16"` 或 ISO 时间），在加载和索引前按文件时间剪枝。仅查 `main.*` 时不扫描会话。
  - 列式索引的 `src` 关系 — 功能：仅构建 SQL 解析树实际引用的关系（`src.files`、`src.sessions`、`src.transcripts`、`src.events`、`src.entries` 以及 `tables` 指定的命名表），调用结束后自动清理。`src.events` 直接暴露强类型列 `dur_ms`、`model`、`provider`、token 计数（`input_tokens`、`output_tokens`、`cache_read_tokens`、`cache_write_tokens`、`reasoning_tokens`）与 `cost_total`（每条助手消息仅记一次，避免重复汇总），并保留活跃分支的 `irc_in`/`irc_out`、`dispatch`/`subresult`、`developer`、`exec`、`marker` 语义事件；`src.sessions` 暴露真实磁盘路径 `file`、`artifacts_dir`、`local_dir`；`src.entries` 原位读取全部分支（含 `/rewind` 回滚分支）的原始 JSONL。
  - 持久化 Parquet 列式索引 — 功能：按文件身份 `(dev, ino, size, mtime)` 增量同步各 transcript 到 `~/.omp/agent/cache/omp-sessions/index-v1/` 下的 ZSTD 压缩 Parquet 分片与元数据 sidecar（无锁原子重命名，多 omp 会话并发安全），并将历史冷月份自动压实为有序月度 Parquet 包；DuckDB 通过 `read_parquet` 直接享有列裁剪与行组 min/max zone map 剪枝。整个缓存目录纯派生，随时可删除重建。
  - 查询进程 — 功能：每个 omp 会话独享一个查询进程，`main` schema 里创建的表、视图和宏在会话内持久复用（内存上限 4 GB，超出部分溢写私有临时目录并在退出时自动清理）；在 `session_switch`（`/new`、恢复、fork）、`session_shutdown` 或会话切换时结束，意外退出报 `engine_exited`。
  - SQL 安全边界与 `export_to` — 功能：拒绝 `COPY`、`EXPORT`、`ATTACH`、`INSTALL`、`LOAD`、`SET`、`PRAGMA`、`CALL` 等引擎/文件语句，SQL 仅允许读取会话目录与 Parquet 索引目录。传入 `export_to: { path, format }` 时由独立写入引擎将单条 `SELECT` 结果导出为 `parquet`/`csv`/`json`（路径必须在会话与缓存目录之外，触发 `write` 审批；纯查询触发 `read` 审批）。
  - 输出上限与工具卡 — 功能：直接调用仅在 JSON ≤ 8192 字符时输出文本；工具卡按 `details` 绘制表格（默认展示前 10 行，展开看全量）或键值行，工具标签跟随 omomp 语言（`Session Query` / `会话查询`）。
  - 工具说明 — 功能：写给模型的正文少于 100 个字符，只说 `session_query` 的用途；后面的 topic 索引与 `docTopics()` 用同一个 `sessionQuerySqlTopic()` 生成，索引与 topic 始终一致；其余内容都在 topic 里。时机：`session_query` 启用时出现在系统提示的工具条目里。实例：`src/query/tool.ts` 的 `DESCRIPTION` 正文是 "Query or export session history with indexed DuckDB SQL; the SQL companion to `archive`."，索引行是 `` - `help://session_query/sql` — before querying or exporting with session_query: … ``。
  - `help://session_query/sql` — 功能：完整说明作用域、索引化 `src` 关系、token/耗时列、`tables`、带标签的 `params.bindings`、`main` 持久化、`export_to` 与允许的 SQL。时机：用 `session_query` 查询或导出之前读。实例：`src/query/topics/sql.md`，经 `docTopics: toDocTopics([sessionQuerySqlTopic()])` 提供。
- **引擎二进制**
  - 引擎二进制 — 功能：优先运行包内 `engine/bin/omp-sessions-engine`；缺失时在首次调用从对应版本 GitHub Release（`v<version>`）下载本平台资产并用 `digests.json` 校验 sha256。支持 `darwin-arm64`、`darwin-x64`、`linux-x64`、`linux-arm64`、`win32-x64`、`win32-arm64`。不可用时返回 `engine_unavailable`（`unsupported_platform`、`not_built`、`download_failed`、`digest_mismatch`）。
