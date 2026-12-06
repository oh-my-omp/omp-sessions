use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::error::{EngineError, ErrorKind, Result};
use crate::protocol::{Context, Selection};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRef {
	pub sid: String,
	pub file: PathBuf,
	pub bucket: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketSession {
	pub sid: String,
	pub created_ms: i64,
	pub modified_ms: i64,
	pub file: PathBuf,
}

fn is_digits(bytes: &[u8]) -> bool {
	!bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit)
}

fn is_date(s: &str) -> bool {
	let b = s.as_bytes();
	b.len() == 10 && b[4] == b'-' && b[7] == b'-' && is_digits(&b[0..4]) && is_digits(&b[5..7]) && is_digits(&b[8..10])
}

fn is_id_prefix(s: &str) -> bool {
	!s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_agent_id(s: &str) -> bool {
	!s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn base_name(path: &Path) -> String {
	path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn file_stamp(name: &str) -> Option<(String, i64)> {
	let b = name.as_bytes();
	let stem = name.strip_suffix(".jsonl")?;
	if b.len() < 26 || !is_date(&name[..10]) {
		return None;
	}
	let fields = [(10, b'T'), (13, b'-'), (16, b'-'), (19, b'-'), (23, b'Z'), (24, b'_')];
	if fields.iter().any(|&(at, want)| b[at] != want) {
		return None;
	}
	if !is_digits(&b[11..13]) || !is_digits(&b[14..16]) || !is_digits(&b[17..19]) || !is_digits(&b[20..23]) {
		return None;
	}
	let sid = stem.get(25..)?;
	if sid.is_empty() || sid.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
		return None;
	}
	let iso = format!("{}T{}:{}:{}.{}Z", &name[..10], &name[11..13], &name[14..16], &name[17..19], &name[20..23]);
	crate::time::parse_ms(&iso).map(|created| (sid.to_owned(), created))
}

fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
	a.encode_utf16().cmp(b.encode_utf16())
}

fn unavailable(error: &io::Error) -> bool {
	matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied)
}

fn mtime_ms(path: &Path) -> Option<i64> {
	let stat = fs::metadata(path).ok()?;
	if !stat.is_file() {
		return None;
	}
	let ms = stat
		.modified()
		.ok()
		.and_then(|at| at.duration_since(UNIX_EPOCH).ok())
		.map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX));
	Some(ms)
}

fn dir_names(dir: &Path) -> io::Result<Vec<(String, PathBuf)>> {
	let mut names = Vec::new();
	for entry in fs::read_dir(dir)? {
		let entry = entry?;
		names.push((entry.file_name().to_string_lossy().into_owned(), entry.path()));
	}
	Ok(names)
}

fn bucket_sessions_io(dir: &Path, since_ms: Option<i64>, until_ms: Option<i64>) -> io::Result<Vec<BucketSession>> {
	let mut names = dir_names(dir)?;
	names.sort_by(|a, b| js_cmp(&b.0, &a.0));
	let mut stamped = Vec::new();
	let mut other = Vec::new();
	for (name, file) in names {
		if name.starts_with('.') || !name.ends_with(".jsonl") {
			continue;
		}
		let Some(modified_ms) = mtime_ms(&file) else { continue };
		if since_ms.is_some_and(|since| modified_ms < since) {
			continue;
		}
		if let Some((sid, created_ms)) = file_stamp(&name) {
			if until_ms.is_some_and(|until| created_ms >= until) {
				continue;
			}
			stamped.push(BucketSession { sid, created_ms, modified_ms, file });
			continue;
		}
		if let Some(info) = crate::info::read_session_info(&file, false)
			&& let Some(created_ms) = info.created_ms
		{
			if until_ms.is_some_and(|until| created_ms >= until) {
				continue;
			}
			other.push(BucketSession { sid: info.id, created_ms, modified_ms, file });
		}
	}
	stamped.extend(other);
	Ok(stamped)
}

fn bucket_dirs(root: &Path) -> Vec<PathBuf> {
	let Ok(entries) = fs::read_dir(root) else { return Vec::new() };
	entries
		.filter_map(|entry| entry.ok())
		.filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
		.map(|entry| entry.path())
		.collect()
}

fn id_from_name(name: &str) -> Option<&str> {
	let stem = name.strip_suffix(".jsonl")?;
	let sep = stem.rfind('_').filter(|&sep| sep > 0)?;
	Some(&stem[sep + 1..]).filter(|id| !id.is_empty())
}

fn find_session_files(root: &Path, prefix: &str) -> Result<Vec<PathBuf>> {
	let entries = match fs::read_dir(root) {
		Ok(entries) => entries,
		Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(Vec::new()),
		Err(error) => return Err(EngineError::io(root, &error)),
	};
	let mut files = Vec::new();
	for entry in entries {
		let entry = entry.map_err(|error| EngineError::io(root, &error))?;
		if !entry.file_type().is_ok_and(|t| t.is_dir()) {
			continue;
		}
		let dir = entry.path();
		match dir_names(&dir) {
			Ok(names) => {
				for (name, file) in names {
					if name.starts_with('.') || !id_from_name(&name).is_some_and(|id| id.starts_with(prefix)) {
						continue;
					}
					if fs::metadata(&file).is_ok_and(|m| m.is_file()) {
						files.push(file);
					}
				}
			}
			Err(error) if unavailable(&error) => {}
			Err(error) => return Err(EngineError::io(&dir, &error)),
		}
	}
	let mut seen = HashSet::new();
	files.retain(|file| {
		let key = fs::canonicalize(file).unwrap_or_else(|_| std::path::absolute(file).unwrap_or_else(|_| file.clone()));
		seen.insert(key)
	});
	Ok(files)
}

fn prefix_matches(prefix: &str, context: &Context) -> Result<Vec<SessionRef>> {
	if !is_id_prefix(prefix) {
		return Ok(Vec::new());
	}
	let root = Path::new(&context.sessions_dir);
	let mut refs: Vec<SessionRef> = find_session_files(root, prefix)?
		.into_iter()
		.filter_map(|file| {
			let (sid, _) = file_stamp(&base_name(&file))?;
			let bucket = file.parent().map(base_name).unwrap_or_default();
			Some(SessionRef { sid, file, bucket })
		})
		.collect();
	let stamped: HashSet<String> = refs.iter().map(|r| r.sid.clone()).collect();
	for dir in bucket_dirs(root) {
		let sessions = match bucket_sessions_io(&dir, None, None) {
			Ok(sessions) => sessions,
			Err(error) if unavailable(&error) => continue,
			Err(error) => return Err(EngineError::io(&dir, &error)),
		};
		for session in sessions {
			if file_stamp(&base_name(&session.file)).is_some() {
				continue;
			}
			if session.sid.starts_with(prefix) && !stamped.contains(&session.sid) {
				refs.push(SessionRef { sid: session.sid, file: session.file, bucket: base_name(&dir) });
			}
		}
	}
	Ok(refs)
}

fn looks_like_path(value: &str) -> bool {
	value.contains('/') || value.contains('\\') || value.ends_with(".jsonl")
}

fn locate_by_file(raw: &str, context: &Context) -> Result<SessionRef> {
	let path = PathBuf::from(raw);
	if !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
		return Err(EngineError::not_found(format!("Session file not found: {raw}")));
	}
	let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
	let root = fs::canonicalize(&context.sessions_dir).unwrap_or_else(|_| PathBuf::from(&context.sessions_dir));
	if !canonical.starts_with(&root) {
		return Err(EngineError::bad_request(format!("Session file lies outside sessionsDir: {raw}")));
	}
	let name = base_name(&path);
	let sid = file_stamp(&name)
		.map(|(sid, _)| sid)
		.or_else(|| crate::info::read_session_info(&path, false).map(|info| info.id))
		.ok_or_else(|| EngineError::not_found(format!("Not a readable session file: {raw}")))?;
	let bucket = path.parent().map(base_name).unwrap_or_default();
	Ok(SessionRef { sid, file: path, bucket })
}

pub fn locate_session_ref(id_or_file: &str, context: &Context) -> Result<SessionRef> {
	if looks_like_path(id_or_file) {
		return locate_by_file(id_or_file, context);
	}
	let mut refs = prefix_matches(id_or_file, context)?;
	match refs.len() {
		0 => Err(EngineError::not_found(format!(
			"No session id starts with \"{id_or_file}\". Use archive.sessions() or archive.search() to find session ids."
		))),
		1 => Ok(refs.remove(0)),
		count => {
			let shown: Vec<String> = refs.iter().take(8).map(|r| format!("{} ({})", r.sid, r.bucket)).collect();
			Err(EngineError::new(
				ErrorKind::Ambiguous,
				format!("\"{id_or_file}\" matches {count} sessions: {}; use a longer prefix.", shown.join(", ")),
			))
		}
	}
}

fn collect_dir_sessions(dir: &Path, since_ms: Option<i64>, until_ms: Option<i64>, seen: &mut HashSet<String>, out: &mut Vec<SessionRef>) -> Result<()> {
	let sessions = match bucket_sessions_io(dir, since_ms, until_ms) {
		Ok(sessions) => sessions,
		Err(error) if unavailable(&error) => return Ok(()),
		Err(error) => return Err(EngineError::io(dir, &error)),
	};
	let bucket = base_name(dir);
	for session in sessions {
		if seen.insert(session.sid.clone()) {
			out.push(SessionRef { sid: session.sid, file: session.file, bucket: bucket.clone() });
		}
	}
	Ok(())
}

#[allow(clippy::cast_possible_truncation)]
pub fn discover_sessions(selection: &Selection, context: &Context) -> Result<Vec<SessionRef>> {
	let since_ms = selection.since_ms.map(|v| v as i64);
	let until_ms = selection.until_ms.map(|v| v as i64);
	if let Some(sids) = &selection.sids {
		let mut refs = Vec::new();
		let mut seen = HashSet::new();
		for item in sids {
			let session = locate_session_ref(item, context)?;
			if since_ms.is_some() || until_ms.is_some() {
				if let Some(modified) = mtime_ms(&session.file)
					&& since_ms.is_some_and(|since| modified < since)
				{
					continue;
				}
				if let Some((_, created)) = file_stamp(&base_name(&session.file))
					&& until_ms.is_some_and(|until| created >= until)
				{
					continue;
				}
			}
			if seen.insert(session.sid.clone()) {
				refs.push(session);
			}
		}
		return Ok(refs);
	}
	let mut seen = HashSet::new();
	let mut out = Vec::new();
	if selection.all_projects == Some(true) {
		let mut dirs = bucket_dirs(Path::new(&context.sessions_dir));
		dirs.sort();
		for dir in dirs {
			collect_dir_sessions(&dir, since_ms, until_ms, &mut seen, &mut out)?;
		}
		return Ok(out);
	}
	let target = selection.dir.as_deref().unwrap_or(&context.here_dir);
	collect_dir_sessions(Path::new(target), since_ms, until_ms, &mut seen, &mut out)?;
	Ok(out)
}

pub fn child_dir(file: &Path) -> PathBuf {
	file.with_extension("")
}

pub fn session_asset_dirs(file: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
	let artifacts = child_dir(file);
	let has_artifacts = fs::metadata(&artifacts).is_ok_and(|m| m.is_dir());
	let local = artifacts.join("local");
	let has_local = has_artifacts && fs::metadata(&local).is_ok_and(|m| m.is_dir());
	(has_artifacts.then_some(artifacts), has_local.then_some(local))
}

pub fn child_agents(file: &Path) -> Vec<String> {
	let Ok(entries) = fs::read_dir(child_dir(file)) else { return Vec::new() };
	let mut agents = Vec::new();
	for entry in entries.flatten() {
		if !entry.file_type().is_ok_and(|t| t.is_file()) {
			continue;
		}
		let name = entry.file_name().to_string_lossy().into_owned();
		if let Some(stem) = name.strip_suffix(".jsonl")
			&& is_agent_id(stem)
		{
			agents.push(stem.to_owned());
		}
	}
	agents.sort_by(|a, b| js_cmp(a, b));
	agents
}

pub fn agent_file(root: &SessionRef, agent: &str) -> Result<PathBuf> {
	let parts: Vec<&str> = agent.split('.').collect();
	let mut dir = child_dir(&root.file);
	for index in 1..parts.len() {
		dir.push(parts[..index].join("."));
	}
	let name = format!("{agent}.jsonl");
	let direct = dir.join(&name);
	if fs::metadata(&direct).is_ok_and(|m| m.is_file()) {
		return Ok(direct);
	}
	search_file(&child_dir(&root.file), &name, 0).ok_or_else(|| {
		EngineError::not_found(format!("No subagent {agent} in session {sid}.", sid = root.sid))
	})
}

fn search_file(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
	if depth > 8 {
		return None;
	}
	let entries: Vec<fs::DirEntry> = fs::read_dir(dir).ok()?.filter_map(|entry| entry.ok()).collect();
	if entries.iter().any(|entry| entry.file_type().is_ok_and(|t| t.is_file()) && entry.file_name() == name) {
		return Some(dir.join(name));
	}
	entries
		.iter()
		.filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
		.find_map(|entry| search_file(&entry.path(), name, depth + 1))
}
