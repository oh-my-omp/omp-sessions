use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::duck::{Appender, ColumnSlice, Duck};
use crate::error::{EngineError, ErrorKind, Result};
use crate::events::{self, LoadedSession};
use crate::json::{self, Obj, Value};
use crate::metrics;
use crate::ops::TranscriptRow;
use crate::protocol::Context;
use crate::query::Cancel;
use crate::time;

const INDEX_DIR_NAME: &str = "index-v1";
const SHARD_VERSION: u32 = 1;
const MANIFEST_VERSION: u32 = 1;
const COLD_MS: i64 = 24 * 60 * 60 * 1000;
const COMPACT_MIN_SHARDS: usize = 16;

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnKind {
	Varchar,
	Bigint,
	Double,
	Boolean,
	Json,
}

impl ColumnKind {
	pub fn sql(self) -> &'static str {
		match self {
			ColumnKind::Varchar => "VARCHAR",
			ColumnKind::Bigint => "BIGINT",
			ColumnKind::Double => "DOUBLE",
			ColumnKind::Boolean => "BOOLEAN",
			ColumnKind::Json => "JSON",
		}
	}
}

use ColumnKind::{Bigint, Double, Json, Varchar};

pub const EVENTS_SPEC: [(&str, ColumnKind); 24] = [
	("sid", Varchar),
	("agent", Varchar),
	("seq", Bigint),
	("turn", Bigint),
	("t", Varchar),
	("kind", Varchar),
	("entry", Varchar),
	("block", Bigint),
	("line", Bigint),
	("call_id", Varchar),
	("tool", Varchar),
	("status", Varchar),
	("result_entry", Varchar),
	("dur_ms", Bigint),
	("model", Varchar),
	("provider", Varchar),
	("input_tokens", Bigint),
	("output_tokens", Bigint),
	("cache_read_tokens", Bigint),
	("cache_write_tokens", Bigint),
	("reasoning_tokens", Bigint),
	("cost_total", Double),
	("text", Varchar),
	("data", Json),
];

pub type EventColumns = [bool; EVENTS_SPEC.len()];
pub const EVERY_EVENT_COLUMN: EventColumns = [true; EVENTS_SPEC.len()];

#[derive(Default)]
struct TextColumn {
	bytes: String,
	ends: Vec<usize>,
	valid: Vec<bool>,
}

impl TextColumn {
	fn push(&mut self, text: Option<&str>) {
		if let Some(text) = text {
			self.bytes.push_str(text);
		}
		self.end_row(text.is_some());
	}

	fn end_row(&mut self, valid: bool) {
		self.ends.push(self.bytes.len());
		self.valid.push(valid);
	}

	fn slice(&self) -> ColumnSlice<'_> {
		ColumnSlice::Text { bytes: &self.bytes, ends: &self.ends, valid: &self.valid }
	}
}

#[derive(Default)]
struct IntColumn {
	values: Vec<i64>,
	valid: Vec<bool>,
}

impl IntColumn {
	fn push(&mut self, value: Option<i64>) {
		self.values.push(value.unwrap_or(0));
		self.valid.push(value.is_some());
	}

	fn slice(&self) -> ColumnSlice<'_> {
		ColumnSlice::Int { values: &self.values, valid: &self.valid }
	}
}

#[derive(Default)]
struct DoubleColumn {
	values: Vec<f64>,
	valid: Vec<bool>,
}

impl DoubleColumn {
	fn push(&mut self, value: Option<f64>) {
		self.values.push(value.unwrap_or(0.0));
		self.valid.push(value.is_some());
	}

	fn slice(&self) -> ColumnSlice<'_> {
		ColumnSlice::Double { values: &self.values, valid: &self.valid }
	}
}

#[derive(Default)]
pub struct EventRows {
	wanted: EventColumns,
	sid: TextColumn,
	agent: TextColumn,
	seq: IntColumn,
	turn: IntColumn,
	t: TextColumn,
	kind: TextColumn,
	entry: TextColumn,
	block: IntColumn,
	line: IntColumn,
	call_id: TextColumn,
	tool: TextColumn,
	status: TextColumn,
	result_entry: TextColumn,
	dur_ms: IntColumn,
	model: TextColumn,
	provider: TextColumn,
	input_tokens: IntColumn,
	output_tokens: IntColumn,
	cache_read_tokens: IntColumn,
	cache_write_tokens: IntColumn,
	reasoning_tokens: IntColumn,
	cost_total: DoubleColumn,
	text: TextColumn,
	data: TextColumn,
}

fn text_of<'a>(record: &'a Obj, key: &str) -> Option<Cow<'a, str>> {
	match record.get(key)? {
		Value::Str(text) => Some(Cow::Borrowed(text)),
		Value::Clipped(clipped) => Some(Cow::Owned(clipped.marked())),
		_ => None,
	}
}

#[allow(clippy::cast_possible_truncation)]
fn int_of(record: &Obj, key: &str) -> Option<i64> {
	match record.get(key)? {
		Value::Num(number) if number.is_finite() => Some(*number as i64),
		_ => None,
	}
}

fn double_of(record: &Obj, key: &str) -> Option<f64> {
	match record.get(key)? {
		Value::Num(number) if number.is_finite() => Some(*number),
		_ => None,
	}
}

impl EventRows {
	pub fn new(wanted: EventColumns) -> Self {
		EventRows { wanted, ..EventRows::default() }
	}

	pub fn len(&self) -> usize {
		self.seq.values.len()
	}

	pub fn is_empty(&self) -> bool {
		self.len() == 0
	}

	pub fn push(&mut self, sid_val: &str, agent_val: &str, seq: usize, record: &Obj) {
		let [
			sid,
			agent,
			seq_col,
			turn,
			t,
			kind,
			entry,
			block,
			line,
			call_id,
			tool,
			status,
			result_entry,
			dur_ms,
			model,
			provider,
			input_tokens,
			output_tokens,
			cache_read_tokens,
			cache_write_tokens,
			reasoning_tokens,
			cost_total,
			text,
			data,
		] = self.wanted;
		let text_at = |wanted: bool, key: &str| if wanted { text_of(record, key) } else { None };
		let int_at = |wanted: bool, key: &str| if wanted { int_of(record, key) } else { None };
		let double_at = |wanted: bool, key: &str| if wanted { double_of(record, key) } else { None };
		let shown = if text || data {
			text_of(record, "text").map(|value| (value, "text")).or_else(|| text_of(record, "source").map(|value| (value, "source")))
		} else {
			None
		};
		self.sid.push(sid.then_some(sid_val));
		self.agent.push(agent.then_some(agent_val));
		self.seq.push(seq_col.then_some(seq as i64));
		self.turn.push(int_at(turn, "turn"));
		self.t.push(text_at(t, "t").as_deref());
		self.kind.push(text_at(kind, "kind").as_deref());
		self.entry.push(text_at(entry, "entry").as_deref());
		self.block.push(int_at(block, "block"));
		self.line.push(int_at(line, "line"));
		self.call_id.push(text_at(call_id, "callId").as_deref());
		self.tool.push(text_at(tool, "tool").as_deref());
		self.status.push(text_at(status, "status").as_deref());
		self.result_entry.push(text_at(result_entry, "resultEntry").as_deref());
		self.dur_ms.push(int_at(dur_ms, "durMs"));
		self.model.push(text_at(model, "model").as_deref());
		self.provider.push(text_at(provider, "provider").as_deref());
		self.input_tokens.push(int_at(input_tokens, "inputTokens"));
		self.output_tokens.push(int_at(output_tokens, "outputTokens"));
		self.cache_read_tokens.push(int_at(cache_read_tokens, "cacheReadTokens"));
		self.cache_write_tokens.push(int_at(cache_write_tokens, "cacheWriteTokens"));
		self.reasoning_tokens.push(int_at(reasoning_tokens, "reasoningTokens"));
		self.cost_total.push(double_at(cost_total, "costTotal"));
		self.text.push(shown.as_ref().filter(|_| text).map(|(value, _)| value.as_ref()));
		if data {
			json::write_without(&mut self.data.bytes, record, shown.as_ref().map_or("", |(_, field)| field));
		}
		self.data.end_row(data);
	}

	pub fn from_loaded(loaded: &LoadedSession, wanted: EventColumns) -> Self {
		let records = events::event_records(loaded);
		let mut rows = EventRows::new(wanted);
		for (seq, record) in records.iter().enumerate() {
			rows.push(&loaded.meta.sid, &loaded.meta.agent, seq, record);
		}
		rows
	}

	pub fn columns(&self) -> [ColumnSlice<'_>; EVENTS_SPEC.len()] {
		[
			self.sid.slice(),
			self.agent.slice(),
			self.seq.slice(),
			self.turn.slice(),
			self.t.slice(),
			self.kind.slice(),
			self.entry.slice(),
			self.block.slice(),
			self.line.slice(),
			self.call_id.slice(),
			self.tool.slice(),
			self.status.slice(),
			self.result_entry.slice(),
			self.dur_ms.slice(),
			self.model.slice(),
			self.provider.slice(),
			self.input_tokens.slice(),
			self.output_tokens.slice(),
			self.cache_read_tokens.slice(),
			self.cache_write_tokens.slice(),
			self.reasoning_tokens.slice(),
			self.cost_total.slice(),
			self.text.slice(),
			self.data.slice(),
		]
	}
}

pub fn events_table_ddl(table: &str) -> String {
	let cols: Vec<String> = EVENTS_SPEC.iter().map(|(name, kind)| format!("\"{name}\" {}", kind.sql())).collect();
	format!("CREATE TABLE {table} ({})", cols.join(", "))
}

pub fn empty_events_select() -> String {
	let cols: Vec<String> = EVENTS_SPEC.iter().map(|(name, kind)| format!("NULL::{} AS \"{name}\"", kind.sql())).collect();
	format!("SELECT {} WHERE false", cols.join(", "))
}

fn literal(value: &str) -> String {
	format!("'{}'", value.replace('\'', "''"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
	pub dev: u64,
	pub ino: u64,
	pub size: u64,
	pub mtime_ns: i128,
}

impl Identity {
	pub fn of(file: &Path) -> Option<Self> {
		let meta = fs::metadata(file).ok()?;
		let mtime_ns = meta
			.modified()
			.ok()
			.and_then(|at| at.duration_since(UNIX_EPOCH).ok())
			.map_or(0, |since| i128::try_from(since.as_nanos()).unwrap_or(i128::MAX));
		#[cfg(unix)]
		let (dev, ino) = {
			use std::os::unix::fs::MetadataExt;
			(meta.dev(), meta.ino())
		};
		#[cfg(not(unix))]
		let (dev, ino) = (0u64, 0u64);
		Some(Identity { dev, ino, size: meta.len(), mtime_ns })
	}
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShardMeta {
	pub version: u32,
	pub source: String,
	pub identity: Identity,
	pub sid: String,
	pub agent: String,
	pub title: Option<String>,
	pub created: String,
	pub parent_session: Option<String>,
	pub entries: u64,
	pub on_branch: u64,
	pub events: u64,
	pub input_tokens: i64,
	pub output_tokens: i64,
	pub cache_read_tokens: i64,
	pub cache_write_tokens: i64,
	pub reasoning_tokens: i64,
	pub cost_total: f64,
}

#[derive(Clone, Debug)]
pub struct IndexedTranscript {
	pub row: TranscriptRow,
	pub meta: ShardMeta,
	pub parquet: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BundleEntry {
	source: String,
	identity: Identity,
	sid: String,
	agent: String,
	events: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BundleManifest {
	version: u32,
	month: String,
	files: Vec<BundleEntry>,
}

pub struct EventParquetPlan {
	pub direct_files: Vec<PathBuf>,
	pub filtered_bundles: Vec<(PathBuf, Vec<(String, String)>)>,
}

pub struct Index {
	root: PathBuf,
}

fn fnv1a(bytes: &[u8]) -> u64 {
	let mut hash = 0xcbf2_9ce4_8422_2325u64;
	for &byte in bytes {
		hash ^= u64::from(byte);
		hash = hash.wrapping_mul(0x0100_0000_01b3);
	}
	hash
}

fn real(path: &Path) -> PathBuf {
	fs::canonicalize(path).unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn month_of(created: &str) -> Option<&str> {
	let b = created.as_bytes();
	if b.len() >= 7
		&& b[4] == b'-'
		&& b[0..4].iter().all(u8::is_ascii_digit)
		&& b[5..7].iter().all(u8::is_ascii_digit)
	{
		Some(&created[..7])
	} else {
		None
	}
}

fn current_utc_month(now_ms: i64) -> String {
	time::iso_utc(now_ms).chars().take(7).collect()
}

fn write_parquet_via_duck(duck: &Duck, rows: &EventRows, target: &Path) -> Result<()> {
	let parent = target.parent().unwrap_or_else(|| Path::new("."));
	fs::create_dir_all(parent).map_err(|error| EngineError::io(parent, &error))?;
	let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
	let tmp = parent.join(format!(".tmp.{}.{seq}.parquet", std::process::id()));
	duck.run("DROP TABLE IF EXISTS __idx_events").map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
	duck.run(&events_table_ddl("__idx_events")).map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
	let mut appender: Appender =
		duck.appender("main", "__idx_events").map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
	appender.columns(rows.len(), &rows.columns()).map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
	appender.close().map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
	let copy = format!(
		"COPY (SELECT * FROM __idx_events ORDER BY t, seq) TO {} (FORMAT PARQUET, COMPRESSION ZSTD)",
		literal(&tmp.to_string_lossy())
	);
	let outcome = duck.run(&copy).map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message));
	let _ = duck.run("DROP TABLE IF EXISTS __idx_events");
	if let Err(error) = outcome {
		let _ = fs::remove_file(&tmp);
		return Err(error);
	}
	if let Err(error) = fs::rename(&tmp, target) {
		let _ = fs::remove_file(&tmp);
		return Err(EngineError::io(target, &error));
	}
	Ok(())
}

fn write_json_atomic<T: Serialize>(target: &Path, value: &T) -> Result<()> {
	let parent = target.parent().unwrap_or_else(|| Path::new("."));
	fs::create_dir_all(parent).map_err(|error| EngineError::io(parent, &error))?;
	let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
	let tmp = parent.join(format!(".tmp.{}.{seq}.json", std::process::id()));
	let bytes = serde_json::to_vec(value).map_err(|error| EngineError::new(ErrorKind::Io, format!("serialize index meta: {error}")))?;
	fs::write(&tmp, bytes).map_err(|error| EngineError::io(&tmp, &error))?;
	if let Err(error) = fs::rename(&tmp, target) {
		let _ = fs::remove_file(&tmp);
		return Err(EngineError::io(target, &error));
	}
	Ok(())
}

impl Index {
	pub fn of(context: &Context) -> Result<Option<Index>> {
		if context.cache_dir.is_empty() {
			return Ok(None);
		}
		let base = PathBuf::from(&context.cache_dir);
		if !context.sessions_dir.is_empty() && real(&base).starts_with(real(Path::new(&context.sessions_dir))) {
			return Err(EngineError::bad_request(format!("cacheDir {} lies inside sessionsDir {}", context.cache_dir, context.sessions_dir)));
		}
		let root = base.join(INDEX_DIR_NAME);
		fs::create_dir_all(root.join("shards")).map_err(|error| EngineError::io(&root, &error))?;
		fs::create_dir_all(root.join("months")).map_err(|error| EngineError::io(&root, &error))?;
		Ok(Some(Index { root }))
	}

	pub fn root(&self) -> &Path {
		&self.root
	}

	fn shard_hash(&self, file: &Path) -> String {
		format!("{:016x}", fnv1a(file.as_os_str().as_encoded_bytes()))
	}

	fn shard_meta_path(&self, hash: &str) -> PathBuf {
		self.root.join("shards").join(format!("{hash}.meta.json"))
	}

	fn shard_parquet_path(&self, hash: &str) -> PathBuf {
		self.root.join("shards").join(format!("{hash}.events.parquet"))
	}

	fn month_parquet_path(&self, month: &str) -> PathBuf {
		self.root.join("months").join(format!("{month}.events.parquet"))
	}

	fn month_manifest_path(&self, month: &str) -> PathBuf {
		self.root.join("months").join(format!("{month}.manifest.json"))
	}

	fn sweep_once(&self) {
		static SWEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
		let mut swept = SWEPT.lock().unwrap_or_else(PoisonError::into_inner);
		if swept.contains(&self.root) {
			return;
		}
		swept.push(self.root.clone());
		let Ok(listing) = fs::read_dir(self.root.join("shards")) else { return };
		for item in listing.flatten() {
			let path = item.path();
			let name = item.file_name().to_string_lossy().into_owned();
			let Some(hash) = name.strip_suffix(".meta.json") else { continue };
			let Ok(bytes) = fs::read(&path) else { continue };
			let Ok(meta) = serde_json::from_slice::<ShardMeta>(&bytes) else { continue };
			if !Path::new(&meta.source).exists() {
				let _ = fs::remove_file(&path);
				let _ = fs::remove_file(self.shard_parquet_path(hash));
				metrics::cache_delete();
			}
		}
	}

	fn lookup_shard(&self, row: &TranscriptRow, identity: &Identity) -> Option<IndexedTranscript> {
		let hash = self.shard_hash(&row.file);
		let meta_path = self.shard_meta_path(&hash);
		let bytes = fs::read(&meta_path).ok()?;
		let meta: ShardMeta = serde_json::from_slice(&bytes).ok()?;
		if meta.version != SHARD_VERSION
			|| meta.source != row.file.to_string_lossy()
			|| meta.identity != *identity
			|| meta.sid != row.sid
			|| meta.agent != row.agent
		{
			return None;
		}
		let parquet = if meta.events > 0 {
			let p = self.shard_parquet_path(&hash);
			if !fs::metadata(&p).is_ok_and(|m| m.is_file()) {
				return None;
			}
			Some(p)
		} else {
			None
		};
		metrics::cache_hit();
		Some(IndexedTranscript { row: row.clone(), meta, parquet })
	}

	pub fn sync_transcripts(&self, transcripts: &[TranscriptRow], cancel: &Cancel) -> Result<Vec<IndexedTranscript>> {
		self.sweep_once();
		let mut results: Vec<Option<IndexedTranscript>> = vec![None; transcripts.len()];
		let mut missing: Vec<(usize, Identity)> = Vec::new();
		for (idx, row) in transcripts.iter().enumerate() {
			cancel.check()?;
			let identity = Identity::of(&row.file).ok_or_else(|| EngineError::not_found(format!("Transcript not readable: {}", row.file.display())))?;
			if let Some(hit) = self.lookup_shard(row, &identity) {
				results[idx] = Some(hit);
			} else {
				metrics::cache_miss();
				missing.push((idx, identity));
			}
		}
		if !missing.is_empty() {
			let workers = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get).min(missing.len()).max(1);
			let next = AtomicUsize::new(0);
			let stop = AtomicBool::new(false);
			let (sender, receiver) = mpsc::channel::<(usize, Result<(ShardMeta, EventRows)>)>();
			let indexer = Duck::open().map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
			std::thread::scope(|scope| {
				for _ in 0..workers {
					let sender = sender.clone();
					let next = &next;
					let stop = &stop;
					let missing = &missing;
					scope.spawn(move || {
						loop {
							if stop.load(Ordering::Relaxed) {
								return;
							}
							let pos = next.fetch_add(1, Ordering::Relaxed);
							let Some(&(idx, ref identity)) = missing.get(pos) else { return };
							let row = &transcripts[idx];
							let parsed = cancel.check().and_then(|()| {
								let loaded = events::load_session(&row.file, &row.sid, &row.agent)?;
								let event_rows = EventRows::from_loaded(&loaded, EVERY_EVENT_COLUMN);
								let meta = ShardMeta {
									version: SHARD_VERSION,
									source: row.file.to_string_lossy().into_owned(),
									identity: identity.clone(),
									sid: row.sid.clone(),
									agent: row.agent.clone(),
									title: loaded.meta.title,
									created: loaded.meta.created,
									parent_session: loaded.meta.parent_session,
									entries: loaded.meta.entries as u64,
									on_branch: loaded.meta.on_branch as u64,
									events: event_rows.len() as u64,
									input_tokens: loaded.meta.usage.input_tokens,
									output_tokens: loaded.meta.usage.output_tokens,
									cache_read_tokens: loaded.meta.usage.cache_read_tokens,
									cache_write_tokens: loaded.meta.usage.cache_write_tokens,
									reasoning_tokens: loaded.meta.usage.reasoning_tokens,
									cost_total: loaded.meta.usage.cost_total,
								};
								Ok((meta, event_rows))
							});
							if sender.send((idx, parsed)).is_err() {
								return;
							}
						}
					});
				}
				drop(sender);
				let mut outcome = Ok(());
				for (idx, item) in receiver {
					match item {
						Ok((meta, event_rows)) => {
							let row = &transcripts[idx];
							let hash = self.shard_hash(&row.file);
							let parquet = if event_rows.is_empty() {
								let _ = fs::remove_file(self.shard_parquet_path(&hash));
								None
							} else {
								let target = self.shard_parquet_path(&hash);
								if let Err(error) = write_parquet_via_duck(&indexer, &event_rows, &target) {
									stop.store(true, Ordering::Relaxed);
									outcome = Err(error);
									break;
								}
								Some(target)
							};
							if let Err(error) = write_json_atomic(&self.shard_meta_path(&hash), &meta) {
								stop.store(true, Ordering::Relaxed);
								outcome = Err(error);
								break;
							}
							metrics::cache_write();
							results[idx] = Some(IndexedTranscript { row: row.clone(), meta, parquet });
						}
						Err(error) => {
							stop.store(true, Ordering::Relaxed);
							outcome = Err(error);
							break;
						}
					}
				}
				outcome
			})?;
		}
		results
			.into_iter()
			.map(|item| item.ok_or_else(|| EngineError::new(ErrorKind::Io, "missing indexed transcript")))
			.collect()
	}

	fn load_bundle_manifest(&self, month: &str) -> Option<BundleManifest> {
		let parquet = self.month_parquet_path(month);
		if !fs::metadata(&parquet).is_ok_and(|m| m.is_file()) {
			return None;
		}
		let bytes = fs::read(self.month_manifest_path(month)).ok()?;
		let manifest: BundleManifest = serde_json::from_slice(&bytes).ok()?;
		(manifest.version == MANIFEST_VERSION && manifest.month == month).then_some(manifest)
	}

	fn compact_month(&self, month: &str, existing: Option<&BundleManifest>, new_items: &[&IndexedTranscript]) -> Result<BundleManifest> {
		let mut kept_entries: Vec<BundleEntry> = Vec::new();
		let mut new_keys: HashSet<(&str, &str)> = HashSet::new();
		let mut valid_existing: Vec<BundleEntry> = Vec::new();
		for item in new_items {
			new_keys.insert((item.meta.sid.as_str(), item.meta.agent.as_str()));
		}
		if let Some(manifest) = existing {
			for entry in &manifest.files {
				if new_keys.contains(&(entry.sid.as_str(), entry.agent.as_str())) {
					continue;
				}
				if Identity::of(Path::new(&entry.source)).is_some_and(|id| id == entry.identity) {
					valid_existing.push(entry.clone());
				}
			}
		}
		let duck = Duck::open().map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
		let mut unions: Vec<String> = Vec::new();
		if !valid_existing.is_empty() && existing.is_some() {
			let old_path = self.month_parquet_path(month);
			duck.run("CREATE TABLE __keep (sid VARCHAR, agent VARCHAR)").map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
			let mut app = duck.appender("main", "__keep").map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
			for entry in &valid_existing {
				app.varchar(&entry.sid).map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
				app.varchar(&entry.agent).map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
				app.end_row().map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
			}
			app.close().map_err(|e| EngineError::new(ErrorKind::QueryFailed, e.message))?;
			unions.push(format!(
				"SELECT e.* FROM read_parquet({}) e SEMI JOIN __keep k ON e.sid = k.sid AND e.agent = k.agent",
				literal(&old_path.to_string_lossy())
			));
			kept_entries.extend(valid_existing);
		}
		let shard_paths: Vec<String> = new_items
			.iter()
			.filter_map(|item| item.parquet.as_ref().map(|p| literal(&p.to_string_lossy())))
			.collect();
		if !shard_paths.is_empty() {
			unions.push(format!("SELECT * FROM read_parquet([{}])", shard_paths.join(", ")));
		}
		for item in new_items {
			if item.meta.events > 0 {
				kept_entries.push(BundleEntry {
					source: item.meta.source.clone(),
					identity: item.meta.identity.clone(),
					sid: item.meta.sid.clone(),
					agent: item.meta.agent.clone(),
					events: item.meta.events,
				});
			}
		}
		let target = self.month_parquet_path(month);
		let parent = target.parent().unwrap_or_else(|| Path::new("."));
		let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
		let tmp = parent.join(format!(".tmp.{}.{seq}.parquet", std::process::id()));
		let select = if unions.is_empty() { empty_events_select() } else { format!("SELECT * FROM ({}) ORDER BY t, sid, agent, seq", unions.join(" UNION ALL ")) };
		let copy = format!("COPY ({select}) TO {} (FORMAT PARQUET, COMPRESSION ZSTD)", literal(&tmp.to_string_lossy()));
		if let Err(error) = duck.run(&copy) {
			let _ = fs::remove_file(&tmp);
			return Err(EngineError::new(ErrorKind::QueryFailed, error.message));
		}
		if let Err(error) = fs::rename(&tmp, &target) {
			let _ = fs::remove_file(&tmp);
			return Err(EngineError::io(&target, &error));
		}
		let manifest = BundleManifest { version: MANIFEST_VERSION, month: month.to_owned(), files: kept_entries };
		write_json_atomic(&self.month_manifest_path(month), &manifest)?;
		Ok(manifest)
	}

	pub fn plan_event_sources(&self, indexed: &[IndexedTranscript], cancel: &Cancel) -> Result<EventParquetPlan> {
		let now_ms = time::now_ms();
		let current_month = current_utc_month(now_ms);
		let mut by_month: BTreeMap<String, Vec<&IndexedTranscript>> = BTreeMap::new();
		let mut direct_files: Vec<PathBuf> = Vec::new();
		for item in indexed {
			let Some(parquet) = &item.parquet else { continue };
			let is_cold = now_ms - item.row.modified_ms >= COLD_MS;
			if is_cold
				&& let Some(month) = month_of(&item.meta.created)
				&& month < current_month.as_str()
			{
				by_month.entry(month.to_owned()).or_default().push(item);
			} else {
				direct_files.push(parquet.clone());
			}
		}
		let mut filtered_bundles: Vec<(PathBuf, Vec<(String, String)>)> = Vec::new();
		for (month, items) in by_month {
			cancel.check()?;
			if items.len() < COMPACT_MIN_SHARDS {
				for item in items {
					if let Some(p) = &item.parquet {
						direct_files.push(p.clone());
					}
				}
				continue;
			}
			let mut manifest = self.load_bundle_manifest(&month);
			let (covered, uncovered): (Vec<&IndexedTranscript>, Vec<&IndexedTranscript>) = match manifest.as_ref() {
				Some(m) => {
					let map: HashMap<&str, &Identity> = m.files.iter().map(|f| (f.source.as_str(), &f.identity)).collect();
					items.into_iter().partition(|item| map.get(item.meta.source.as_str()).is_some_and(|id| **id == item.meta.identity))
				}
				None => (Vec::new(), items),
			};
			let final_covered = if uncovered.len() >= COMPACT_MIN_SHARDS || (manifest.is_none() && uncovered.len() >= COMPACT_MIN_SHARDS) {
				let compacted = self.compact_month(&month, manifest.as_ref(), &uncovered)?;
				manifest = Some(compacted);
				let mut all = covered;
				all.extend(uncovered);
				all
			} else {
				for item in uncovered {
					if let Some(p) = &item.parquet {
						direct_files.push(p.clone());
					}
				}
				covered
			};
			if final_covered.len() < COMPACT_MIN_SHARDS {
				for item in final_covered {
					if let Some(p) = &item.parquet {
						direct_files.push(p.clone());
					}
				}
				continue;
			}
			if let Some(m) = manifest {
				let bundle_path = self.month_parquet_path(&month);
				if final_covered.len() == m.files.len() {
					direct_files.push(bundle_path);
				} else {
					let keys: Vec<(String, String)> = final_covered.iter().map(|i| (i.meta.sid.clone(), i.meta.agent.clone())).collect();
					filtered_bundles.push((bundle_path, keys));
				}
			}
		}
		Ok(EventParquetPlan { direct_files, filtered_bundles })
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use super::*;
	use crate::query::Control;

	fn cancel() -> Cancel {
		Cancel::new(Arc::new(Control::default()), 1)
	}

	fn write_session(path: &Path, sid: &str, text: &str, cost: f64) {
		let lines = [
			format!(r#"{{"type":"session","id":"{sid}","timestamp":"2026-10-01T00:00:00.000Z","cwd":"/w"}}"#),
			format!(r#"{{"type":"message","id":"u1","parentId":null,"timestamp":"2026-10-01T00:00:01.000Z","message":{{"role":"user","content":"{text}"}}}}"#),
			format!(r#"{{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-10-01T00:00:02.000Z","message":{{"role":"assistant","model":"claude-opus-5-5","provider":"anthropic","usage":{{"input":12,"output":34,"cacheRead":56,"cacheWrite":78,"reasoningTokens":9,"cost":{{"total":{cost}}}}},"content":[{{"type":"text","text":"ok"}}]}}}}"#),
		];
		fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
	}

	#[test]
	fn shard_sync_caches_hits_and_invalidates_on_change() {
		let dir = tempfile::tempdir().unwrap();
		let sessions_dir = dir.path().join("sessions");
		let cache_dir = dir.path().join("cache");
		fs::create_dir_all(&sessions_dir).unwrap();
		let file = sessions_dir.join("2026-10-01T00-00-00-000Z_s1.jsonl");
		write_session(&file, "s1", "hello", 0.05);
		let ctx = Context {
			sessions_dir: sessions_dir.to_string_lossy().into_owned(),
			here_dir: sessions_dir.to_string_lossy().into_owned(),
			cache_dir: cache_dir.to_string_lossy().into_owned(),
			cwd: "/w".into(),
			session_id: None,
		};
		let index = Index::of(&ctx).unwrap().unwrap();
		let row = TranscriptRow::of("s1", "", None, "b", file.clone()).unwrap();
		let first = index.sync_transcripts(std::slice::from_ref(&row), &cancel()).unwrap();
		assert_eq!(first.len(), 1);
		assert_eq!(first[0].meta.events, 2);
		assert_eq!(first[0].meta.input_tokens, 12);
		assert!((first[0].meta.cost_total - 0.05).abs() < 1e-12);
		let parquet_path = first[0].parquet.as_ref().unwrap().clone();
		assert!(parquet_path.exists());
		let parquet_mtime = fs::metadata(&parquet_path).unwrap().modified().unwrap();

		let second = index.sync_transcripts(std::slice::from_ref(&row), &cancel()).unwrap();
		assert_eq!(second[0].meta.events, 2);
		assert_eq!(fs::metadata(&parquet_path).unwrap().modified().unwrap(), parquet_mtime);

		write_session(&file, "s1", "hello updated longer text", 0.12);
		let updated_row = TranscriptRow::of("s1", "", None, "b", file).unwrap();
		let third = index.sync_transcripts(&[updated_row], &cancel()).unwrap();
		assert!((third[0].meta.cost_total - 0.12).abs() < 1e-12);
	}

	#[test]
	fn cold_month_compacts_shards_into_one_monthly_parquet() {
		let dir = tempfile::tempdir().unwrap();
		let sessions_dir = dir.path().join("sessions");
		let cache_dir = dir.path().join("cache");
		fs::create_dir_all(&sessions_dir).unwrap();
		let ctx = Context {
			sessions_dir: sessions_dir.to_string_lossy().into_owned(),
			here_dir: sessions_dir.to_string_lossy().into_owned(),
			cache_dir: cache_dir.to_string_lossy().into_owned(),
			cwd: "/w".into(),
			session_id: None,
		};
		let index = Index::of(&ctx).unwrap().unwrap();
		let mut rows = Vec::new();
		for i in 0..COMPACT_MIN_SHARDS {
			let sid = format!("s{i:02}");
			let file = sessions_dir.join(format!("2026-10-01T00-00-00-000Z_{sid}.jsonl"));
			write_session(&file, &sid, &format!("msg {i}"), 0.01);
			let mut row = TranscriptRow::of(&sid, "", None, "b", file).unwrap();
			row.modified_ms -= COLD_MS + 60_000;
			rows.push(row);
		}
		let synced = index.sync_transcripts(&rows, &cancel()).unwrap();
		let plan = index.plan_event_sources(&synced, &cancel()).unwrap();
		assert_eq!(plan.direct_files.len(), 1);
		assert!(plan.direct_files[0].ends_with("months/2026-10.events.parquet"));
		assert!(plan.filtered_bundles.is_empty());

		let subset = &synced[..COMPACT_MIN_SHARDS - 1];
		let sub_plan = index.plan_event_sources(subset, &cancel()).unwrap();
		assert_eq!(sub_plan.direct_files.len(), COMPACT_MIN_SHARDS - 1);
	}
}
