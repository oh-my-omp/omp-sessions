pub mod run;
pub mod sources;

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use tempfile::TempDir;

use crate::duck::{Duck, DuckError, Interrupter};
use crate::error::{EngineError, ErrorKind, Result};
use crate::index::Index;
use crate::metrics;
use crate::ops::{Answer, Parsed};
use crate::protocol::{Cancel as CancelFrame, Context, Op, Reply, Request, Response};

const SQL_LIMIT: u64 = 1000;
const SQL_LIMIT_MAX: u64 = 100_000;
const MEMORY_LIMIT: &str = "4GB";

pub struct Database {
	pub duck: Duck,
	pub spill: TempDir,
	pub sessions_dir: String,
	pub cache_dir: String,
}

impl Database {
	pub(crate) fn open(context: &Context) -> Result<Database> {
		let spill = tempfile::Builder::new()
			.prefix("omp-sessions-duckdb-")
			.tempdir()
			.map_err(|error| EngineError::new(ErrorKind::Io, format!("could not create the spill directory: {error}")))?;
		let duck = Duck::open().map_err(query_failed)?;
		let sessions = format!("{}/", context.sessions_dir.trim_end_matches('/'));
		let mut allowed = vec![sources::literal(&sessions)];
		if let Some(index) = Index::of(context)? {
			let index_root = format!("{}/", index.root().to_string_lossy().trim_end_matches('/'));
			allowed.push(sources::literal(&index_root));
		}
		let settings = [
			format!("SET memory_limit = {}", sources::literal(MEMORY_LIMIT)),
			format!("SET temp_directory = {}", sources::literal(&spill.path().to_string_lossy())),
			format!("SET allowed_directories = [{}]", allowed.join(", ")),
			"SET autoinstall_known_extensions = false".to_owned(),
			"SET autoload_known_extensions = false".to_owned(),
			"SET enable_external_access = false".to_owned(),
			"SET lock_configuration = true".to_owned(),
		];
		for setting in settings {
			duck.run(&setting).map_err(query_failed)?;
		}
		Ok(Database {
			duck,
			spill,
			sessions_dir: context.sessions_dir.clone(),
			cache_dir: context.cache_dir.clone(),
		})
	}
}

fn query_failed(error: DuckError) -> EngineError {
	EngineError::new(ErrorKind::QueryFailed, error.message)
}

#[derive(Default)]
struct State {
	running: Option<u64>,
	queued: HashSet<u64>,
	cancelled: HashSet<u64>,
	interrupter: Option<Interrupter>,
}

#[derive(Default)]
pub(crate) struct Control {
	state: Mutex<State>,
}

impl Control {
	fn lock(&self) -> MutexGuard<'_, State> {
		self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
	}

	fn cancel(&self, id: u64) {
		let mut state = self.lock();
		if state.running == Some(id) {
			state.cancelled.insert(id);
			if let Some(interrupter) = &state.interrupter {
				interrupter.interrupt();
			}
		} else if state.queued.contains(&id) {
			state.cancelled.insert(id);
		}
	}
}

pub struct Cancel {
	control: Arc<Control>,
	id: u64,
}

impl Cancel {
	#[cfg(test)]
	pub(crate) fn new(control: Arc<Control>, id: u64) -> Self {
		Self { control, id }
	}

	pub fn is_cancelled(&self) -> bool {
		self.control.lock().cancelled.contains(&self.id)
	}

	pub fn check(&self) -> Result<()> {
		if self.is_cancelled() { Err(aborted(self.id)) } else { Ok(()) }
	}
}

fn aborted(id: u64) -> EngineError {
	EngineError::new(ErrorKind::Aborted, format!("request {id} was cancelled"))
}

pub fn failed(error: DuckError, cancel: &Cancel) -> EngineError {
	if error.interrupted || cancel.is_cancelled() { aborted(cancel.id) } else { query_failed(error) }
}

enum Job {
	Request(Box<Request>),
	Invalid(Answer),
}

pub(crate) fn handle(database: &mut Option<Database>, control: &Control, request: &Request, cancel: &Cancel) -> Result<Reply> {
	let (query, from, tables, params) = match &request.op {
		Op::Sql { query, from, tables, params, .. } | Op::Export { query, from, tables, params, .. } => (query, from, tables, params),
	};
	let params = run::Bindings::parse(params.as_ref())?;
	let limit = match &request.op {
		Op::Sql { limit, .. } => {
			let limit = limit.unwrap_or(SQL_LIMIT);
			if !(1..=SQL_LIMIT_MAX).contains(&limit) {
				return Err(EngineError::bad_request(format!("limit: between 1 and {SQL_LIMIT_MAX}")));
			}
			limit as usize
		}
		Op::Export { .. } => 0,
	};
	if database.is_none() {
		let opened = Database::open(&request.context)?;
		control.lock().interrupter = Some(opened.duck.interrupter());
		*database = Some(opened);
	}
	let Some(database) = database.as_ref() else { return Err(EngineError::new(ErrorKind::QueryFailed, "the database is not open")) };
	let outcome = sources::build(&database.duck, from.as_ref(), tables.as_deref(), query, &request.context, cancel).and_then(|()| match &request.op {
		Op::Export { path, format, .. } => run::export(database, query, params.as_ref(), path, *format, cancel),
		Op::Sql { .. } => run::run_sql(&database.duck, query, params.as_ref(), limit, cancel),
	});
	sources::drop(&database.duck);
	outcome
}

fn worker(jobs: mpsc::Receiver<Job>, control: Arc<Control>) -> ExitCode {
	let mut stdout = std::io::stdout().lock();
	let mut stderr = std::io::stderr().lock();
	let mut database: Option<Database> = None;
	let mut write = |answer: Answer, ms: u64| -> bool {
		let Ok(frame) = serde_json::to_string(&answer.response) else { return false };
		if writeln!(stdout, "{frame}").and_then(|()| stdout.flush()).is_err() {
			return false;
		}
		let _ = writeln!(stderr, "{}", metrics::log_line(answer.op, answer.id, ms));
		true
	};
	while let Ok(job) = jobs.recv() {
		metrics::reset();
		let started = Instant::now();
		let answer = match job {
			Job::Invalid(answer) => answer,
			Job::Request(request) => {
				let id = request.id;
				let cancel = Cancel { control: Arc::clone(&control), id };
				let waiting_cancelled = {
					let mut state = control.lock();
					state.queued.remove(&id);
					let cancelled = state.cancelled.contains(&id);
					if !cancelled {
						state.running = Some(id);
					}
					cancelled
				};
				let outcome = if waiting_cancelled { Err(aborted(id)) } else { handle(&mut database, &control, &request, &cancel) };
				let was_cancelled = {
					let mut state = control.lock();
					state.running = None;
					state.cancelled.remove(&id)
				};
				let outcome = if was_cancelled { Err(aborted(id)) } else { outcome };
				Answer { op: request.op.name(), id, response: Response::of(id, outcome) }
			}
		};
		let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
		if !write(answer, ms) {
			return ExitCode::FAILURE;
		}
	}
	drop(database);
	ExitCode::SUCCESS
}

pub fn serve() -> ExitCode {
	let control = Arc::new(Control::default());
	let (jobs, received) = mpsc::channel::<Job>();
	let worker = {
		let control = Arc::clone(&control);
		std::thread::spawn(move || worker(received, control))
	};
	for line in std::io::stdin().lock().lines() {
		let Ok(line) = line else { break };
		if line.trim().is_empty() {
			continue;
		}
		if Parsed::is_cancel(&line) {
			if let Ok(frame) = serde_json::from_str::<CancelFrame>(&line) {
				control.cancel(frame.id);
			}
			continue;
		}
		let job = match Parsed::of(&line) {
			Parsed::Request(request) => {
				control.lock().queued.insert(request.id);
				Job::Request(request)
			}
			Parsed::Invalid(answer) => Job::Invalid(answer),
		};
		if jobs.send(job).is_err() {
			break;
		}
	}
	drop(jobs);
	worker.join().unwrap_or(ExitCode::FAILURE)
}
