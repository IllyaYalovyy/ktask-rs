mod agent;
mod cli;
mod db;
mod engine;
mod files;
mod git;
mod lead;
mod process;
mod prompt;
mod stats;
mod text;
mod transfer;
mod tui;
mod turn;
mod workflow;

fn main() -> std::process::ExitCode {
    match cli::main() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
