//! The golden screen gate of `make check` and `make golden`, run from the project root.
//!
//! `verify DIR` compares the screens the tests recorded in DIR with `tests/golden` and
//! writes the changed-screens report against the approved set, the golden files committed
//! at the starting commit. It never writes a golden file. `update DIR` adopts DIR as the
//! golden set.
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
    let result = match args.as_slice() {
        ["verify", recording] => ScreenCheck::from_env()
            .verify(project, Path::new(recording))
            .map(|verification| verification.messages.join("\n")),
        ["update", recording] => gate::update(project, Path::new(recording)),
        _ => Err("usage: screens verify|update RECORDED_DIR".into()),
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
