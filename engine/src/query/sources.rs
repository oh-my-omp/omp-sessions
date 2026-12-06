use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, mpsc};

use regex::Regex;

use super::{Cancel, failed};
use crate::duck::{Appender, Duck, Scalar};
use crate::error::{EngineError, Result};
use crate::events;
use crate::index::{
	ColumnKind, EVERY_EVENT_COLUMN, EVENTS_SPEC, EventColumns, EventParquetPlan, EventRows, Index, empty_events_select, events_table_ddl,
};
use crate::info;
use crate::json::{self, Value};
use crate::ops::{self, TranscriptRow};
use crate::protocol::{Context, Selection, TableSpec};
use crate::routes::{self, SessionRef};
use crate::time;

pub const SOURCE_RELATIONS: [&str; 5] = ["files", "entries", "sessions", "transcripts", "events"];

static DEFINITION_REACHES_SRC: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r"(?i)\b(?:src|query|query_table|pragma_\w+|duckdb_\w+|pg_\w+|sqlite_\w+|information_schema|show|describe|summarize)\b")
		.expect("valid pattern")
});
static CATALOG_SCHEMA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:information_schema|pg_catalog)$").expect("valid pattern"));
static CATALOG_RELATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:duckdb|pg|sqlite)_\w+$").expect("valid pattern"));
static TABLE_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,63}$").expect("valid pattern"));

const LINE_SLACK_BYTES: u64 = 16 << 20;
const LOAD_WINDOW_BYTES: u64 = 1 << 30;

pub fn literal(value: &str) -> String {
	format!("'{}'", value.replace('\'', "''"))
}

pub fn identifier(value: &str) -> String {
	format!("\"{}\"", value.replace('"', "\"\""))
}

enum Needed {
	All,
	Some { relations: HashSet<&'static str>, event_columns: EventColumns },
}

impl Needed {
	fn has(&self, name: &str) -> bool {
		match self {
			Needed::All => true,
			Needed::Some { relations, .. } => relations.contains(name),
		}
	}

	fn is_empty(&self) -> bool {
		matches!(self, Needed::Some { relations, .. } if relations.is_empty())
	}

	fn event_columns(&self) -> EventColumns {
		match self {
			Needed::All => EVERY_EVENT_COLUMN,
			Needed::Some { event_columns, .. } => *event_columns,
		}
	}
}

#[derive(Default)]
struct References {
	relations: HashSet<&'static str>,
	event_names: HashSet<String>,
	columns: HashSet<String>,
	unnamed_columns: bool,
}

impl References {
	fn walk(&mut self, node: &serde_json::Value) -> bool {
		match node {
			serde_json::Value::Array(items) => items.iter().all(|item| self.walk(item)),
			serde_json::Value::Object(fields) => {
				let text = |name: &str| fields.get(name).and_then(serde_json::Value::as_str);
				match text("type") {
					Some("TABLE_FUNCTION" | "SHOW_REF") => return false,
					Some("BASE_TABLE") => {
						let field = |name: &str| text(name).unwrap_or("").to_lowercase();
						let (schema, table) = (field("schema_name"), field("table_name"));
						if CATALOG_SCHEMA.is_match(&schema) || CATALOG_RELATION.is_match(&table) {
							return false;
						}
						if schema == "src"
							&& let Some(name) = SOURCE_RELATIONS.iter().find(|name| **name == table)
						{
							self.relations.insert(*name);
							if *name == "events" {
								let alias = field("alias");
								if !alias.is_empty() {
									self.event_names.insert(alias);
								}
								self.event_names.insert(table);
								let renamed = fields.get("column_name_alias").and_then(serde_json::Value::as_array).is_some_and(|names| !names.is_empty());
								if renamed {
									self.unnamed_columns = true;
								}
							}
						}
					}
					Some("COLUMN_REF") => {
						match fields
							.get("column_names")
							.and_then(serde_json::Value::as_array)
							.and_then(|names| names.last())
							.and_then(serde_json::Value::as_str)
						{
							Some(name) => {
								self.columns.insert(name.to_lowercase());
							}
							None => self.unnamed_columns = true,
						}
					}
					Some("STAR" | "POSITIONAL_REFERENCE" | "PIVOT") => self.unnamed_columns = true,
					Some("JOIN") => {
						if text("ref_type") == Some("NATURAL") {
							self.unnamed_columns = true;
						}
						let using = fields.get("using_columns").and_then(serde_json::Value::as_array).into_iter().flatten();
						self.columns.extend(using.filter_map(serde_json::Value::as_str).map(str::to_lowercase));
					}
					_ => {}
				}
				fields.values().all(|value| self.walk(value))
			}
			_ => true,
		}
	}

	fn event_columns(&self) -> EventColumns {
		if self.unnamed_columns || self.columns.iter().any(|name| self.event_names.contains(name)) {
			return EVERY_EVENT_COLUMN;
		}
		EVENTS_SPEC.map(|(name, _)| self.columns.contains(name))
	}
}

fn parse_references(duck: &Duck, sql: &str) -> Needed {
	let Ok(rows) = duck.strings("SELECT json_serialize_sql(?)", &[Scalar::Str(sql.to_owned())]) else { return Needed::All };
	let Some(Some(text)) = rows.into_iter().next() else { return Needed::All };
	let Ok(tree) = serde_json::from_str::<serde_json::Value>(&text) else { return Needed::All };
	if tree.get("error").and_then(serde_json::Value::as_bool) == Some(true) {
		return Needed::All;
	}
	let Some(statements) = tree.get("statements").and_then(serde_json::Value::as_array) else { return Needed::All };
	let mut references = References::default();
	for statement in statements {
		if !references.walk(statement) {
			return Needed::All;
		}
	}
	let event_columns = references.event_columns();
	Needed::Some { relations: references.relations, event_columns }
}

fn definition_texts(duck: &Duck) -> std::result::Result<Vec<String>, crate::duck::DuckError> {
	Ok(duck
		.strings(
			"SELECT sql FROM duckdb_views() WHERE NOT internal AND sql IS NOT NULL UNION ALL SELECT macro_definition FROM duckdb_functions() WHERE NOT internal AND macro_definition IS NOT NULL",
			&[],
		)?
		.into_iter()
		.flatten()
		.collect())
}

fn referenced_relations(duck: &Duck, sql: &str, definitions: &[String]) -> Needed {
	if definitions.iter().any(|text| DEFINITION_REACHES_SRC.is_match(text)) {
		return Needed::All;
	}
	parse_references(duck, sql)
}

enum Cell {
	Null,
	Str(String),
	Int(i64),
	Double(f64),
}

impl Cell {
	fn text(value: Option<String>) -> Cell {
		value.map_or(Cell::Null, Cell::Str)
	}
}

struct Column {
	name: String,
	kind: ColumnKind,
}

fn columns(spec: &[(&str, ColumnKind)]) -> Vec<Column> {
	spec.iter().map(|(name, kind)| Column { name: (*name).to_owned(), kind: *kind }).collect()
}

use ColumnKind::{Bigint, Double, Varchar};

const FILES: [(&str, ColumnKind); 7] = [
	("sid", Varchar),
	("agent", Varchar),
	("parent", Varchar),
	("project", Varchar),
	("file", Varchar),
	("bytes", Bigint),
	("modified", Varchar),
];

const SESSIONS: [(&str, ColumnKind); 13] = [
	("sid", Varchar),
	("project", Varchar),
	("cwd", Varchar),
	("title", Varchar),
	("created", Varchar),
	("modified", Varchar),
	("status", Varchar),
	("assistant_turns", Bigint),
	("size", Bigint),
	("parent", Varchar),
	("file", Varchar),
	("artifacts_dir", Varchar),
	("local_dir", Varchar),
];

const TRANSCRIPTS: [(&str, ColumnKind); 16] = [
	("sid", Varchar),
	("agent", Varchar),
	("parent", Varchar),
	("title", Varchar),
	("created", Varchar),
	("parent_session", Varchar),
	("file", Varchar),
	("entries", Bigint),
	("on_branch", Bigint),
	("events", Bigint),
	("input_tokens", Bigint),
	("output_tokens", Bigint),
	("cache_read_tokens", Bigint),
	("cache_write_tokens", Bigint),
	("reasoning_tokens", Bigint),
	("cost_total", Double),
];

struct Table {
	appender: Appender,
	columns: Vec<Column>,
}

impl Table {
	fn create(duck: &Duck, name: &str, columns: Vec<Column>, cancel: &Cancel) -> Result<Table> {
		let defs: Vec<String> = columns.iter().map(|column| format!("{} {}", identifier(&column.name), column.kind.sql())).collect();
		duck.run(&format!("CREATE TABLE src.{} ({})", identifier(name), defs.join(", "))).map_err(|error| failed(error, cancel))?;
		let appender = duck.appender("src", name).map_err(|error| failed(error, cancel))?;
		Ok(Table { appender, columns })
	}

	fn row(&mut self, cells: Vec<Cell>, cancel: &Cancel) -> Result<()> {
		let mut cells = cells.into_iter();
		for column in &self.columns {
			let cell = cells.next().unwrap_or(Cell::Null);
			let appended = match (cell, column.kind) {
				(Cell::Null, _) => self.appender.null(),
				(Cell::Str(text), _) => self.appender.varchar(&text),
				(Cell::Int(number), ColumnKind::Varchar | ColumnKind::Json) => self.appender.varchar(&number.to_string()),
				(Cell::Int(number), ColumnKind::Double) => self.appender.double(number as f64),
				(Cell::Int(number), _) => self.appender.int64(number),
				(Cell::Double(number), ColumnKind::Varchar | ColumnKind::Json) => {
					self.appender.varchar(&json::stringify(&Value::Num(number), None))
				}
				(Cell::Double(number), _) => self.appender.double(number),
			};
			appended.map_err(|error| failed(error, cancel))?;
		}
		self.appender.end_row().map_err(|error| failed(error, cancel))
	}

	fn events(&mut self, rows: &EventRows, cancel: &Cancel) -> Result<()> {
		self.appender.columns(rows.len(), &rows.columns()).map_err(|error| failed(error, cancel))
	}

	fn close(self, cancel: &Cancel) -> Result<()> {
		self.appender.close().map_err(|error| failed(error, cancel))
	}
}

fn session_row(session: &SessionRef) -> Option<Vec<Cell>> {
	let info = info::read_session_info(&session.file, true)?;
	let project = info.path.parent().and_then(|dir| dir.file_name()).map(|name| name.to_string_lossy().into_owned());
	let title = info
		.title
		.clone()
		.unwrap_or_else(|| json::utf16_prefix(info.first_message.split('\n').next().unwrap_or(""), 200).to_owned());
	let (artifacts_dir, local_dir) = routes::session_asset_dirs(&session.file);
	Some(vec![
		Cell::Str(info.id.clone()),
		Cell::text(project),
		Cell::Str(info.cwd.clone()),
		Cell::Str(title),
		Cell::text(info.created_ms.map(time::iso_utc)),
		Cell::Str(time::iso_utc(info.modified_ms)),
		Cell::text(info.status.map(|status| status.name().to_owned())),
		Cell::Int(info.assistant_turns as i64),
		Cell::Int(info.size as i64),
		Cell::text(info.parent_session_path.clone()),
		Cell::Str(session.file.to_string_lossy().into_owned()),
		Cell::text(artifacts_dir.map(|p| p.to_string_lossy().into_owned())),
		Cell::text(local_dir.map(|p| p.to_string_lossy().into_owned())),
	])
}

fn entries_scan(file: &TranscriptRow) -> String {
	format!(
		"SELECT filename AS file, json FROM read_json([{}], format = 'newline_delimited', records = false, columns = {{'json': 'JSON'}}, filename = true, maximum_object_size = {})",
		literal(&file.file.to_string_lossy()),
		file.bytes + LINE_SLACK_BYTES
	)
}

struct MemoryTranscript {
	transcript: Vec<Cell>,
	events: EventRows,
}

fn load_memory_transcript(transcript: &TranscriptRow, event_columns: Option<EventColumns>) -> Result<MemoryTranscript> {
	let loaded = events::load_session(&transcript.file, &transcript.sid, &transcript.agent)?;
	let event_count = loaded.events.len() as i64;
	let events = match event_columns {
		Some(wanted) => EventRows::from_loaded(&loaded, wanted),
		None => EventRows::default(),
	};
	let meta = &loaded.meta;
	let row = vec![
		Cell::Str(transcript.sid.clone()),
		Cell::Str(transcript.agent.clone()),
		Cell::text(transcript.parent.clone()),
		Cell::text(meta.title.clone()),
		Cell::Str(meta.created.clone()),
		Cell::text(meta.parent_session.clone()),
		Cell::Str(transcript.file.to_string_lossy().into_owned()),
		Cell::Int(meta.entries as i64),
		Cell::Int(meta.on_branch as i64),
		Cell::Int(event_count),
		Cell::Int(meta.usage.input_tokens),
		Cell::Int(meta.usage.output_tokens),
		Cell::Int(meta.usage.cache_read_tokens),
		Cell::Int(meta.usage.cache_write_tokens),
		Cell::Int(meta.usage.reasoning_tokens),
		Cell::Double(meta.usage.cost_total),
	];
	Ok(MemoryTranscript { transcript: row, events })
}

fn load_in_order(
	transcripts: &[TranscriptRow],
	event_columns: Option<EventColumns>,
	cancel: &Cancel,
	window_bytes: u64,
	mut append: impl FnMut(MemoryTranscript) -> Result<()>,
) -> Result<()> {
	if transcripts.is_empty() {
		return Ok(());
	}
	let workers = std::thread::available_parallelism().map_or(1, NonZeroUsize::get).min(transcripts.len()).max(1);
	let ends: Vec<u64> = std::iter::once(0)
		.chain(transcripts.iter().scan(0u64, |total, transcript| {
			*total += transcript.bytes;
			Some(*total)
		}))
		.collect();
	let next = AtomicUsize::new(0);
	let stop = AtomicBool::new(false);
	let appended = Mutex::new(0usize);
	let moved = Condvar::new();
	let (sender, receiver) = mpsc::channel::<(usize, Result<MemoryTranscript>)>();
	std::thread::scope(|scope| {
		for _ in 0..workers {
			let sender = sender.clone();
			let (next, stop, appended, moved, ends) = (&next, &stop, &appended, &moved, &ends);
			scope.spawn(move || {
				loop {
					let index = next.fetch_add(1, Ordering::Relaxed);
					let Some(transcript) = transcripts.get(index) else { return };
					{
						let mut waited = appended.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
						while index > *waited && ends[index + 1] - ends[*waited] > window_bytes && !stop.load(Ordering::Relaxed) {
							waited = moved.wait(waited).unwrap_or_else(std::sync::PoisonError::into_inner);
						}
					}
					if stop.load(Ordering::Relaxed) {
						return;
					}
					let rows = cancel.check().and_then(|()| load_memory_transcript(transcript, event_columns));
					if sender.send((index, rows)).is_err() {
						return;
					}
				}
			});
		}
		std::mem::drop(sender);
		let mut pending: BTreeMap<usize, Result<MemoryTranscript>> = BTreeMap::new();
		let mut waiting = 0usize;
		let mut outcome = Ok(());
		'receive: for (index, rows) in &receiver {
			pending.insert(index, rows);
			while let Some(rows) = pending.remove(&waiting) {
				waiting += 1;
				*appended.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = waiting;
				moved.notify_all();
				if let Err(error) = rows.and_then(&mut append) {
					outcome = Err(error);
					break 'receive;
				}
			}
		}
		if outcome.is_err() {
			let _guard = appended.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
			stop.store(true, Ordering::Relaxed);
			moved.notify_all();
		}
		outcome
	})
}

fn create_events_view_from_plan(duck: &Duck, view_name: &str, plan: &EventParquetPlan, cancel: &Cancel) -> Result<()> {
	let mut unions: Vec<String> = Vec::new();
	if !plan.direct_files.is_empty() {
		let paths: Vec<String> = plan.direct_files.iter().map(|p| literal(&p.to_string_lossy())).collect();
		unions.push(format!("SELECT * FROM read_parquet([{}])", paths.join(", ")));
	}
	for (idx, (bundle_path, keys)) in plan.filtered_bundles.iter().enumerate() {
		let filter_table = format!("__bf_{view_name}_{idx}");
		duck.run(&format!("CREATE TABLE src.{} (sid VARCHAR, agent VARCHAR)", identifier(&filter_table)))
			.map_err(|error| failed(error, cancel))?;
		let mut appender = duck.appender("src", &filter_table).map_err(|error| failed(error, cancel))?;
		for (sid, agent) in keys {
			appender.varchar(sid).map_err(|error| failed(error, cancel))?;
			appender.varchar(agent).map_err(|error| failed(error, cancel))?;
			appender.end_row().map_err(|error| failed(error, cancel))?;
		}
		appender.close().map_err(|error| failed(error, cancel))?;
		unions.push(format!(
			"SELECT e.* FROM read_parquet({}) e SEMI JOIN src.{} k ON e.sid = k.sid AND e.agent = k.agent",
			literal(&bundle_path.to_string_lossy()),
			identifier(&filter_table)
		));
	}
	let body = if unions.is_empty() { empty_events_select() } else { unions.join(" UNION ALL ") };
	duck.run(&format!("CREATE VIEW src.{} AS {body}", identifier(view_name)))
		.map_err(|error| failed(error, cancel))
}

fn build_events_relation(
	duck: &Duck,
	relation_name: &str,
	transcripts: &[TranscriptRow],
	index: Option<&Index>,
	event_columns: EventColumns,
	cancel: &Cancel,
) -> Result<()> {
	if let Some(index) = index {
		let synced = index.sync_transcripts(transcripts, cancel)?;
		let plan = index.plan_event_sources(&synced, cancel)?;
		return create_events_view_from_plan(duck, relation_name, &plan, cancel);
	}
	duck.run(&events_table_ddl(&format!("src.{}", identifier(relation_name))))
		.map_err(|error| failed(error, cancel))?;
	let mut table = Table {
		appender: duck.appender("src", relation_name).map_err(|error| failed(error, cancel))?,
		columns: columns(&EVENTS_SPEC),
	};
	load_in_order(transcripts, Some(event_columns), cancel, LOAD_WINDOW_BYTES, |rows| {
		if !rows.events.is_empty() {
			table.events(&rows.events, cancel)?;
		}
		Ok(())
	})?;
	table.close(cancel)
}

fn session_relations(
	duck: &Duck,
	selection: &Selection,
	needed: &Needed,
	context: &Context,
	index: Option<&Index>,
	cancel: &Cancel,
) -> Result<Vec<SessionRef>> {
	if needed.is_empty() {
		return Ok(Vec::new());
	}
	let refs = routes::discover_sessions(selection, context)?;
	let wants_files = needed.has("files") || needed.has("entries");
	let wants_tree = wants_files || needed.has("transcripts") || needed.has("events");
	let open = |name: &str, spec: &[(&str, ColumnKind)]| -> Result<Option<Table>> {
		if needed.has(name) { Table::create(duck, name, columns(spec), cancel).map(Some) } else { Ok(None) }
	};
	let mut files_table = open("files", &FILES)?;
	let mut sessions_table = open("sessions", &SESSIONS)?;
	let mut transcripts_table = open("transcripts", &TRANSCRIPTS)?;
	let mut transcripts: Vec<TranscriptRow> = Vec::new();
	let include_subagents = selection.subagents.unwrap_or(true);
	for session in &refs {
		cancel.check()?;
		let tree = if wants_tree { ops::transcript_tree(session)? } else { Vec::new() };
		if let Some(table) = sessions_table.as_mut()
			&& let Some(row) = session_row(session)
		{
			table.row(row, cancel)?;
		}
		let take = if include_subagents { tree.len() } else { tree.len().min(1) };
		for transcript in tree.into_iter().take(take) {
			cancel.check()?;
			if let Some(table) = files_table.as_mut() {
				table.row(
					vec![
						Cell::Str(transcript.sid.clone()),
						Cell::Str(transcript.agent.clone()),
						Cell::text(transcript.parent.clone()),
						Cell::Str(transcript.project.clone()),
						Cell::Str(transcript.file.to_string_lossy().into_owned()),
						Cell::Int(transcript.bytes as i64),
						Cell::Str(transcript.modified.clone()),
					],
					cancel,
				)?;
			}
			transcripts.push(transcript);
		}
	}
	if needed.has("transcripts") || needed.has("events") {
		if let Some(index) = index {
			let synced = index.sync_transcripts(&transcripts, cancel)?;
			if let Some(table) = transcripts_table.as_mut() {
				for item in &synced {
					table.row(
						vec![
							Cell::Str(item.meta.sid.clone()),
							Cell::Str(item.meta.agent.clone()),
							Cell::text(item.row.parent.clone()),
							Cell::text(item.meta.title.clone()),
							Cell::Str(item.meta.created.clone()),
							Cell::text(item.meta.parent_session.clone()),
							Cell::Str(item.row.file.to_string_lossy().into_owned()),
							Cell::Int(item.meta.entries as i64),
							Cell::Int(item.meta.on_branch as i64),
							Cell::Int(item.meta.events as i64),
							Cell::Int(item.meta.input_tokens),
							Cell::Int(item.meta.output_tokens),
							Cell::Int(item.meta.cache_read_tokens),
							Cell::Int(item.meta.cache_write_tokens),
							Cell::Int(item.meta.reasoning_tokens),
							Cell::Double(item.meta.cost_total),
						],
						cancel,
					)?;
				}
			}
			if needed.has("events") {
				let plan = index.plan_event_sources(&synced, cancel)?;
				create_events_view_from_plan(duck, "events", &plan, cancel)?;
			}
		} else {
			let mut events_table = if needed.has("events") {
				duck.run(&events_table_ddl("src.events")).map_err(|error| failed(error, cancel))?;
				Some(Table {
					appender: duck.appender("src", "events").map_err(|error| failed(error, cancel))?,
					columns: columns(&EVENTS_SPEC),
				})
			} else {
				None
			};
			let event_columns = events_table.is_some().then(|| needed.event_columns());
			load_in_order(&transcripts, event_columns, cancel, LOAD_WINDOW_BYTES, |rows| {
				if let Some(table) = transcripts_table.as_mut() {
					table.row(rows.transcript, cancel)?;
				}
				if let Some(table) = events_table.as_mut()
					&& !rows.events.is_empty()
				{
					table.events(&rows.events, cancel)?;
				}
				Ok(())
			})?;
			if let Some(table) = events_table {
				table.close(cancel)?;
			}
		}
	}
	for table in [files_table, sessions_table, transcripts_table].into_iter().flatten() {
		table.close(cancel)?;
	}
	if needed.has("entries") {
		let scans: Vec<String> = if transcripts.is_empty() {
			vec!["SELECT NULL::VARCHAR AS file, NULL::JSON AS json WHERE false".to_owned()]
		} else {
			transcripts.iter().map(entries_scan).collect()
		};
		duck.run(&format!(
			"CREATE VIEW src.entries AS SELECT file, json, json->>'type' AS type, json->>'id' AS id, json->>'parentId' AS parent_id, json->>'timestamp' AS t FROM ({})",
			scans.join(" UNION ALL ")
		))
		.map_err(|error| failed(error, cancel))?;
	}
	Ok(refs)
}

fn build_named_tables(
	duck: &Duck,
	specs: &[TableSpec],
	fallback_refs: &[SessionRef],
	selection: Option<&Selection>,
	context: &Context,
	index: Option<&Index>,
	cancel: &Cancel,
) -> Result<()> {
	let mut seen_names: HashSet<&str> = HashSet::new();
	for spec in specs {
		if !TABLE_NAME.is_match(&spec.name) {
			return Err(EngineError::bad_request(format!(
				"tables.{}: a table name is a letter or _ then up to 63 letters, digits or _",
				spec.name
			)));
		}
		if SOURCE_RELATIONS.contains(&spec.name.as_str()) {
			return Err(EngineError::bad_request(format!(
				"tables.{}: src.{} is built from the named sessions; pick another name",
				spec.name, spec.name
			)));
		}
		if !seen_names.insert(spec.name.as_str()) {
			return Err(EngineError::bad_request(format!("tables.{}: duplicate table name", spec.name)));
		}
		let sessions: Vec<SessionRef> = if let Some(sids) = &spec.sids {
			let mut out = Vec::new();
			let mut seen = HashSet::new();
			for sid in sids {
				let found = routes::locate_session_ref(sid, context)?;
				if seen.insert(found.sid.clone()) {
					out.push(found);
				}
			}
			out
		} else if !fallback_refs.is_empty() {
			fallback_refs.to_vec()
		} else if let Some(sel) = selection {
			routes::discover_sessions(sel, context)?
		} else if let Some(session_id) = &context.session_id {
			vec![routes::locate_session_ref(session_id, context)?]
		} else {
			return Err(EngineError::bad_request(format!(
				"tables.{}: provide sids on the table or a session scope",
				spec.name
			)));
		};
		let mut transcripts: Vec<TranscriptRow> = Vec::new();
		for session in &sessions {
			if let Some(agent) = spec.agent.as_deref().filter(|a| !a.is_empty()) {
				let file = routes::agent_file(session, agent)?;
				transcripts.push(TranscriptRow::of(&session.sid, agent, Some(""), &session.bucket, file)?);
			} else {
				transcripts.push(TranscriptRow::of(&session.sid, "", None, &session.bucket, session.file.clone())?);
			}
		}
		build_events_relation(duck, &spec.name, &transcripts, index, EVERY_EVENT_COLUMN, cancel)?;
	}
	Ok(())
}

pub fn build(
	duck: &Duck,
	selection: Option<&Selection>,
	tables: Option<&[TableSpec]>,
	sql: &str,
	context: &Context,
	cancel: &Cancel,
) -> Result<()> {
	duck.run("DROP SCHEMA IF EXISTS src CASCADE; CREATE SCHEMA src").map_err(|error| failed(error, cancel))?;
	let definitions = definition_texts(duck).map_err(|error| failed(error, cancel))?;
	let needed = referenced_relations(duck, sql, &definitions);
	let index = Index::of(context)?;
	let default_selection = Selection::default();
	let active_selection = selection.unwrap_or(&default_selection);
	let fallback_refs = if !needed.is_empty() {
		session_relations(duck, active_selection, &needed, context, index.as_ref(), cancel)?
	} else {
		Vec::new()
	};
	if let Some(specs) = tables {
		build_named_tables(duck, specs, &fallback_refs, selection, context, index.as_ref(), cancel)?;
	}
	Ok(())
}

pub fn drop(duck: &Duck) {
	let _ = duck.run("DROP SCHEMA IF EXISTS src CASCADE");
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use super::*;
	use crate::protocol::{Op, Reply, Request};
	use crate::query::{Control, Database, handle};

	#[test]
	fn events_columns_a_query_reaches_are_filled_and_only_those() {
		let duck = Duck::open().unwrap();
		let filled = |sql: &str| -> Vec<&str> {
			let columns = parse_references(&duck, sql).event_columns();
			EVENTS_SPEC.iter().zip(columns).filter(|(_, filled)| *filled).map(|((name, _), _)| *name).collect()
		};
		let every: Vec<&str> = EVENTS_SPEC.iter().map(|(name, _)| *name).collect();
		assert_eq!(filled("select count(distinct agent) as agents, sum(cost_total) from src.events"), ["agent", "cost_total"]);
		assert_eq!(filled("select e.tool, avg(e.dur_ms) from src.events e group by e.tool"), ["tool", "dur_ms"]);
		assert_eq!(filled("SELECT \"TEXT\" FROM src.\"events\""), ["text"]);
		assert_eq!(filled("select count(*) from src.events"), Vec::<&str>::new());
		assert_eq!(filled("select * from src.events"), every);
		assert_eq!(filled("create table main.x as select text from src.events"), every);
	}

	#[test]
	fn indexed_query_returns_usage_dur_ms_and_asset_dirs_without_rebuilding_cache() {
		let dir = tempfile::tempdir().unwrap();
		let sessions_dir = dir.path().join("sessions");
		let bucket = sessions_dir.join("--proj--");
		let cache_dir = dir.path().join("cache");
		std::fs::create_dir_all(&bucket).unwrap();
		let sid = "01a00000-0000-7000-8000-000000000001";
		let file = bucket.join(format!("2026-12-01T10-00-00-000Z_{sid}.jsonl"));
		let artifacts = bucket.join(format!("2026-12-01T10-00-00-000Z_{sid}"));
		let local = artifacts.join("local");
		std::fs::create_dir_all(&local).unwrap();
		let lines = [
			format!(r#"{{"type":"session","id":"{sid}","timestamp":"2026-12-01T10:00:00.000Z","cwd":"/proj"}}"#),
			r#"{"type":"message","id":"u1","parentId":null,"timestamp":"2026-12-01T10:00:01.000Z","message":{"role":"user","content":"run test"}}"#.to_owned(),
			r#"{"type":"custom","id":"s1","parentId":"u1","timestamp":"2026-12-01T10:00:02.000Z","customType":"tool_execution_start","data":{"toolCallId":"c1","toolName":"bash","startedAt":"2026-12-01T10:00:02.000Z","intent":"check"}}"#.to_owned(),
			r#"{"type":"message","id":"a1","parentId":"s1","timestamp":"2026-12-01T10:00:02.000Z","message":{"role":"assistant","model":"claude-opus-5-5","provider":"anthropic","usage":{"input":100,"output":50,"cacheRead":2000,"cacheWrite":100,"reasoningTokens":25,"cost":{"total":0.042}},"content":[{"type":"thinking","thinking":"ok"},{"type":"toolCall","id":"c1","name":"bash","arguments":{"command":"echo hi"}}]}}"#.to_owned(),
			r#"{"type":"message","id":"r1","parentId":"a1","timestamp":"2026-12-01T10:00:03.250Z","message":{"role":"toolResult","toolCallId":"c1","toolName":"bash","isError":false,"content":[{"type":"text","text":"hi"}]}}"#.to_owned(),
		];
		std::fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();

		let ctx = Context {
			sessions_dir: sessions_dir.to_string_lossy().into_owned(),
			here_dir: bucket.to_string_lossy().into_owned(),
			cache_dir: cache_dir.to_string_lossy().into_owned(),
			cwd: "/proj".into(),
			session_id: Some(sid.to_owned()),
		};
		let control = Arc::new(Control::default());
		let mut db: Option<Database> = None;

		let req1 = Request {
			id: 1,
			protocol: crate::protocol::PROTOCOL,
			context: ctx.clone(),
			op: Op::Sql {
				query: "SELECT sum(cost_total) AS cost, CAST(sum(input_tokens) AS BIGINT) AS inp, max(dur_ms) AS max_dur, max(model) AS model FROM src.events".into(),
				from: None,
				tables: None,
				params: None,
				limit: None,
			},
		};
		let reply1 = handle(&mut db, &control, &req1, &Cancel::new(Arc::clone(&control), 1)).unwrap();
		let Reply::SqlRows { rows, .. } = reply1 else { panic!("expected rows") };
		assert_eq!(rows.len(), 1);
		let row = rows[0].as_obj().unwrap();
		assert_eq!(row.get("inp"), Some(&Value::Str("100".into())));
		assert_eq!(row.get("max_dur"), Some(&Value::Str("1250".into())));
		assert_eq!(row.get("model"), Some(&Value::Str("claude-opus-5-5".into())));
		let Some(Value::Num(cost)) = row.get("cost") else { panic!("cost") };
		assert!((cost - 0.042).abs() < 1e-9);

		let shards_dir = cache_dir.join("index-v1").join("shards");
		let meta_count = std::fs::read_dir(&shards_dir).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().ends_with(".meta.json")).count();
		assert_eq!(meta_count, 1);

		let req2 = Request {
			id: 2,
			protocol: crate::protocol::PROTOCOL,
			context: ctx.clone(),
			op: Op::Sql {
				query: "SELECT s.file, s.artifacts_dir, s.local_dir, t.cost_total FROM src.sessions s JOIN src.transcripts t USING (sid)".into(),
				from: Some(Selection { sids: Some(vec![file.to_string_lossy().into_owned()]), ..Selection::default() }),
				tables: None,
				params: None,
				limit: None,
			},
		};
		let reply2 = handle(&mut db, &control, &req2, &Cancel::new(Arc::clone(&control), 2)).unwrap();
		let Reply::SqlRows { rows: rows2, .. } = reply2 else { panic!("expected rows") };
		assert_eq!(rows2.len(), 1);
		let row2 = rows2[0].as_obj().unwrap();
		assert_eq!(row2.get("file"), Some(&Value::Str(file.to_string_lossy().into_owned())));
		assert_eq!(row2.get("artifacts_dir"), Some(&Value::Str(artifacts.to_string_lossy().into_owned())));
		assert_eq!(row2.get("local_dir"), Some(&Value::Str(local.to_string_lossy().into_owned())));
	}
}
