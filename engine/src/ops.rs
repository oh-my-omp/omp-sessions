use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use serde::Deserialize;

use crate::error::{EngineError, ErrorKind, Result};
use crate::protocol::{PROTOCOL, Request, Response};
use crate::{routes, time};

pub struct Answer {
	pub op: &'static str,
	pub id: u64,
	pub response: Response,
}

#[derive(Deserialize)]
struct Envelope {
	id: Option<u64>,
	protocol: Option<u64>,
	op: Option<String>,
}

pub enum Parsed {
	Request(Box<Request>),
	Invalid(Answer),
}

impl Parsed {
	pub fn of(frame: &str) -> Parsed {
		let invalid = |id: u64, error: EngineError| Parsed::Invalid(Answer { op: "invalid", id, response: Response::of(id, Err(error)) });
		let envelope: Envelope = match serde_json::from_str(frame) {
			Ok(envelope) => envelope,
			Err(error) => return invalid(0, EngineError::bad_request(format!("malformed request frame: {error}"))),
		};
		let id = envelope.id.unwrap_or(0);
		if let Some(protocol) = envelope.protocol
			&& protocol != u64::from(PROTOCOL)
		{
			return invalid(
				id,
				EngineError::new(ErrorKind::ProtocolMismatch, format!("engine protocol {PROTOCOL}, request protocol {protocol}")),
			);
		}
		match serde_json::from_str::<Request>(frame) {
			Ok(request) => Parsed::Request(Box::new(request)),
			Err(error) => invalid(id, EngineError::bad_request(format!("malformed request frame: {error}"))),
		}
	}

	pub fn is_cancel(frame: &str) -> bool {
		serde_json::from_str::<Envelope>(frame).is_ok_and(|envelope| envelope.op.as_deref() == Some("cancel"))
	}
}

#[derive(Clone, Debug)]
pub struct TranscriptRow {
	pub sid: String,
	pub agent: String,
	pub parent: Option<String>,
	pub project: String,
	pub file: PathBuf,
	pub bytes: u64,
	pub modified_ms: i64,
	pub modified: String,
}

impl TranscriptRow {
	pub fn of(sid: &str, agent: &str, parent: Option<&str>, project: &str, file: PathBuf) -> Result<Self> {
		let stat = std::fs::metadata(&file).map_err(|error| EngineError::io(&file, &error))?;
		let modified_ms = stat
			.modified()
			.ok()
			.and_then(|at| at.duration_since(UNIX_EPOCH).ok())
			.map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX));
		Ok(Self {
			sid: sid.to_owned(),
			agent: agent.to_owned(),
			parent: parent.map(str::to_owned),
			project: project.to_owned(),
			file,
			bytes: stat.len(),
			modified_ms,
			modified: time::iso_utc(modified_ms),
		})
	}
}

pub fn transcript_tree(session: &routes::SessionRef) -> Result<Vec<TranscriptRow>> {
	let mut rows = vec![TranscriptRow::of(&session.sid, "", None, &session.bucket, session.file.clone())?];
	let mut index = 0;
	while index < rows.len() {
		let (parent, file) = (rows[index].agent.clone(), rows[index].file.clone());
		index += 1;
		for agent in routes::child_agents(&file) {
			let child = routes::child_dir(&file).join(format!("{agent}.jsonl"));
			rows.push(TranscriptRow::of(&session.sid, &agent, Some(&parent), &session.bucket, child)?);
		}
	}
	Ok(rows)
}

#[cfg(test)]
mod tests {
	use super::*;

	const CONTEXT: &str = r#""context":{"sessionsDir":"/nonexistent","hereDir":"/nonexistent/-w","cacheDir":"","cwd":"/"}"#;

	#[test]
	fn frame_errors() {
		match Parsed::of("{not json") {
			Parsed::Invalid(answer) => match answer.response {
				Response::Err { id, error, .. } => assert_eq!((id, error.kind), (0, ErrorKind::BadRequest)),
				Response::Ok { .. } => panic!("expected error"),
			},
			Parsed::Request(_) => panic!("expected invalid"),
		}
		match Parsed::of(&format!(r#"{{"id":7,"protocol":9,"op":"sql","query":"SELECT 1",{CONTEXT}}}"#)) {
			Parsed::Invalid(answer) => match answer.response {
				Response::Err { id, error, .. } => {
					assert_eq!((id, error.kind, error.message.as_str()), (7, ErrorKind::ProtocolMismatch, "engine protocol 2, request protocol 9"));
				}
				Response::Ok { .. } => panic!("expected error"),
			},
			Parsed::Request(_) => panic!("expected invalid"),
		}
		match Parsed::of(&format!(r#"{{"id":8,"protocol":2,"op":"sql",{CONTEXT}}}"#)) {
			Parsed::Invalid(answer) => match answer.response {
				Response::Err { id, error, .. } => {
					assert_eq!((id, error.kind), (8, ErrorKind::BadRequest));
					assert!(error.message.starts_with("malformed request frame: "));
				}
				Response::Ok { .. } => panic!("expected error"),
			},
			Parsed::Request(_) => panic!("expected invalid"),
		}
	}
}
