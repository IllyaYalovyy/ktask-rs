//! ktask-rs owns the translation from this project's Cargo/libtest output to check results.
//! The check script captures Cargo's output with colors disabled and keeps it as a transcript.
use serde_json::{Value, json};
use std::{env, fs, io, process::ExitCode};

#[derive(Debug)]
struct Suite<'a> {
    name: &'a str,
    counts: Option<[i64; 3]>,
}

fn suites(transcript: &str) -> Vec<Suite<'_>> {
    let mut suites: Vec<Suite<'_>> = Vec::new();
    for line in transcript.lines() {
        if let Some((name, _)) = line
            .strip_prefix("     Running ")
            .and_then(|line| line.rsplit_once(" ("))
        {
            suites.push(Suite { name, counts: None });
        } else if let Some(summary) = summary(line)
            && let Some(suite) = suites.last_mut()
        {
            // Libtest emits its final summary after any captured test output.
            suite.counts = Some(summary);
        }
    }
    suites
}

fn summary(line: &str) -> Option<[i64; 3]> {
    let (status, counts) = line.strip_prefix("test result: ")?.split_once(". ")?;
    let (passed, counts) = counts.split_once(" passed; ")?;
    let (failed, counts) = counts.split_once(" failed; ")?;
    let (skipped, _) = counts.split_once(" ignored;")?;
    let failed = failed.parse().ok()?;
    if !matches!((status, failed), ("ok", 0) | ("FAILED", 1..)) {
        return None;
    }
    Some([passed.parse().ok()?, failed, skipped.parse().ok()?])
}

fn records(check: &str, transcript: &str) -> impl Iterator<Item = Value> {
    let suites = suites(transcript);
    let names: Vec<_> = suites.iter().map(|suite| suite.name).collect();
    let completion = (!names.is_empty()).then(|| json!({"version":1,"check":check,"suites":names}));
    suites.into_iter().map(move |suite| {
        let mut record = json!({"version":1,"check":check,"name":suite.name,"status":"incomplete","evidence":"transcript"});
        if let Some([passed, failed, skipped]) = suite.counts {
            record["status"] = json!(if failed == 0 { "passed" } else { "failed" });
            record["passed"] = json!(passed);
            record["failed"] = json!(failed);
            record["skipped"] = json!(skipped);
        }
        record
    }).chain(completion)
}

fn run() -> io::Result<()> {
    let check = env::var("KTASK_CHECK_NAME").map_err(io::Error::other)?;
    let path = env::args_os()
        .nth(1)
        .ok_or_else(|| io::Error::other("Expected a Cargo transcript path"))?;
    let bytes = fs::read(path)?;
    let transcript = String::from_utf8_lossy(&bytes);
    let mut records = records(&check, &transcript).peekable();
    if records.peek().is_none() {
        return Err(io::Error::other("Cargo produced no suite results"));
    }
    for record in records {
        println!("KTASK_CHECK_RESULT {record}");
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Cargo check report: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_cargo_suites_including_a_failure_and_an_incomplete_harness() {
        let transcript = "
     Running unittests src/lib.rs (target/debug/deps/a)
test result: FAILED. 0 passed; 9 failed; 0 ignored; 0 measured; 0 filtered out
test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
     Running tests/tui.rs (target/debug/deps/b)
test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
     Running tests/smoke.rs (target/debug/deps/c)
";
        let records = records("full", transcript).collect::<Vec<_>>();
        assert_eq!(records[0]["passed"], 3);
        assert_eq!(records[0]["skipped"], 1);
        assert_eq!(records[1]["status"], "failed");
        assert_eq!(records[2]["status"], "incomplete");
        assert_eq!(
            records[3]["suites"],
            json!(["unittests src/lib.rs", "tests/tui.rs", "tests/smoke.rs"])
        );
    }
}
