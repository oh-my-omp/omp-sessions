use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::json::Value;

pub const PROTOCOL: u32 = 2;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Context {
	pub sessions_dir: String,
	pub here_dir: String,
	pub cache_dir: String,
	pub cwd: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub session_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Request {
	pub id: u64,
	pub protocol: u32,
	pub context: Context,
	#[serde(flatten)]
	pub op: Op,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Selection {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub dir: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub all_projects: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub sids: Option<Vec<String>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub subagents: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub since_ms: Option<f64>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub until_ms: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TableSpec {
	pub name: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub sids: Option<Vec<String>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[cfg_attr(feature = "ts", ts(optional))]
	pub agent: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
	Parquet,
	Csv,
	Json,
}

impl ExportFormat {
	pub fn name(self) -> &'static str {
		match self {
			ExportFormat::Parquet => "parquet",
			ExportFormat::Csv => "csv",
			ExportFormat::Json => "json",
		}
	}
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Cancel {
	pub op: CancelOp,
	pub id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum CancelOp {
	Cancel,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Op {
	Sql {
		query: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[cfg_attr(feature = "ts", ts(optional))]
		from: Option<Selection>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[cfg_attr(feature = "ts", ts(optional))]
		tables: Option<Vec<TableSpec>>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[cfg_attr(
			feature = "ts",
			ts(optional, type = "Array<string | number | boolean | null> | Record<string, string | number | boolean | null>")
		)]
		params: Option<Value>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[cfg_attr(feature = "ts", ts(optional))]
		limit: Option<u64>,
	},
	Export {
		query: String,
		path: String,
		format: ExportFormat,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[cfg_attr(feature = "ts", ts(optional))]
		from: Option<Selection>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[cfg_attr(feature = "ts", ts(optional))]
		tables: Option<Vec<TableSpec>>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[cfg_attr(
			feature = "ts",
			ts(optional, type = "Array<string | number | boolean | null> | Record<string, string | number | boolean | null>")
		)]
		params: Option<Value>,
	},
}

impl Op {
	pub fn name(&self) -> &'static str {
		match self {
			Op::Sql { .. } => "sql",
			Op::Export { .. } => "export",
		}
	}
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Reply {
	SqlRows {
		columns: Vec<String>,
		#[cfg_attr(feature = "ts", ts(type = "Array<Record<string, unknown>>"))]
		rows: Vec<Value>,
		truncated: bool,
	},
	Changes {
		changes: u64,
	},
	Exported {
		path: String,
		format: ExportFormat,
		rows: u64,
		columns: Vec<String>,
	},
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(untagged)]
pub enum Response {
	Ok {
		id: u64,
		#[cfg_attr(feature = "ts", ts(type = "true"))]
		ok: bool,
		result: Reply,
	},
	Err {
		id: u64,
		#[cfg_attr(feature = "ts", ts(type = "false"))]
		ok: bool,
		error: EngineError,
	},
}

impl Response {
	pub fn of(id: u64, outcome: crate::error::Result<Reply>) -> Self {
		match outcome {
			Ok(result) => Response::Ok { id, ok: true, result },
			Err(error) => Response::Err { id, ok: false, error },
		}
	}
}
