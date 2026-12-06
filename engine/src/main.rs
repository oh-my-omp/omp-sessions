use std::process::ExitCode;

fn main() -> ExitCode {
	match std::env::args().nth(1).as_deref() {
		Some("query") => engine::query::serve(),
		_ => {
			eprintln!("usage: omp-sessions-engine query   (request frames on stdin, one JSON object per line)");
			ExitCode::from(2)
		}
	}
}
