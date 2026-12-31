mod agent;
mod attempt;
mod cli;
mod db;
mod disk;
mod engine;
mod files;
mod git;
mod health;
mod lead;
mod operator;
mod process;
mod prompt;
mod review;
mod shutdown;
mod stats;
mod telegram;
mod text;
mod transfer;
mod tui;
mod turn;
mod watch;
mod workflow;

fn main() -> std::process::ExitCode {
    match cli::main() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            if error.is::<shutdown::Refused>() {
                return shutdown::Refused::CODE.into();
            }
            std::process::ExitCode::FAILURE
        }
    }
}
