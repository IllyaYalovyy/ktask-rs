//! The golden screen gate of `make check` and `make golden`, run from the project root.
//!
//! `verify DIR EVENTS` compares the screens the tests recorded in DIR with `tests/golden`
//! and writes the changed-screens report against the approved set, the golden files
//! committed at the starting commit. It never writes a golden file. `update DIR EVENTS`
//! adopts DIR as the golden set. EVENTS is the run's Nextest JSON output, which names the
//! tests it ignored.
#[allow(dead_code)]
#[path = "../tests/support/gate.rs"]
mod gate;
#[allow(dead_code)]
#[path = "../tests/support/golden.rs"]
mod golden;
#[path = "support/screen_check.rs"]
mod screen_check;

use screen_check::ScreenCheck;
use std::{path::Path, process::ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let project = Path::new(".");
    let ignored = |events: &str| {
        std::fs::read_to_string(events)
            .map(|transcript| gate::ignored(&transcript))
            .map_err(|error| format!("{events}: {error}"))
    };
    let result = match args.as_slice() {
        ["verify", recording, events] => ignored(events).and_then(|ignored| {
            ScreenCheck::from_env()
                .verify(project, Path::new(recording), &ignored)
                .map(|verification| verification.messages.join("\n"))
        }),
        ["update", recording, events] => ignored(events)
            .and_then(|ignored| gate::update(project, Path::new(recording), &ignored)),
        _ => Err("usage: screens verify|update RECORDED_DIR NEXTEST_EVENTS".into()),
    };
    match result {
        Ok(said) => {
            println!("{said}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
