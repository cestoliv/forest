use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    let cli = forest::cli::Cli::parse();
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let code = match rt.block_on(forest::run(cli)) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    };
    // The TUI already waited for the work that matters. A worker that still reads, or that
    // is blocked on a dialog answer, must not hold the exit.
    rt.shutdown_background();
    code
}
