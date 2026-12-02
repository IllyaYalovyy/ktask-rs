//! Publish ktask-rs's Cargo and golden-screen results as one versioned check report.
#[allow(dead_code)]
#[path = "../tests/support/gate.rs"]
mod gate;
#[allow(dead_code)]
#[path = "../tests/support/golden.rs"]
mod golden;

use serde_json::{Value, json};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
};

const SCREENS: &str = "golden-screens";
const SCREEN_REVIEW: &str = "Review instructions: The check verifies every recorded terminal screen against the approved golden set. Review only the new and changed frames in the changed-screens report, and verify that removed frames have a reason. When the suite declares no separate evidence, no frames changed.";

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

fn records<'a>(
    check: &'a str,
    suites: Vec<Suite<'a>>,
    screens: Value,
) -> impl Iterator<Item = Value> + 'a {
    let mut names: Vec<_> = suites.iter().map(|suite| suite.name).collect();
    let missing_cargo = suites.is_empty().then(|| {
        names.push("cargo-tests");
        json!({"version":1,"check":check,"name":"cargo-tests","status":"incomplete",
            "diagnostics":["Cargo produced no suite results. Inspect the check transcript."]})
    });
    names.push(SCREENS);
    let completion = json!({"version":1,"check":check,"suites":names});
    suites.into_iter().map(move |suite| {
        let mut record = json!({"version":1,"check":check,"name":suite.name,"status":"incomplete","evidence":"transcript"});
        if let Some([passed, failed, skipped]) = suite.counts {
            record["status"] = json!(if failed == 0 { "passed" } else { "failed" });
            record["passed"] = json!(passed);
            record["failed"] = json!(failed);
            record["skipped"] = json!(skipped);
        }
        record
    }).chain(missing_cargo).chain([screens, completion])
}

fn screen_record(check: &str, result: Option<Result<gate::Verification, String>>) -> (Value, bool) {
    // This gate contributes no libtest tests to the check's aggregate.
    let mut record = json!({"version":1,"check":check,"name":SCREENS,
        "passed":0,"failed":0,"skipped":0,"diagnostics":[SCREEN_REVIEW]});
    let status = match result {
        Some(Ok(verification)) => {
            let evidence = if verification.has_changes {
                format!("artifact:{}", gate::REPORT)
            } else {
                "none".into()
            };
            eprintln!("{}", verification.messages.join("\n"));
            record["evidence"] = json!(evidence);
            "passed"
        }
        Some(Err(error)) => {
            eprintln!("{error}");
            record["diagnostics"] = json!([SCREEN_REVIEW, error]);
            "failed"
        }
        None => {
            record["diagnostics"] = json!([
                SCREEN_REVIEW,
                "Screen comparison did not run. Fix the Cargo test failure and rerun the check."
            ]);
            "incomplete"
        }
    };
    record["status"] = json!(status);
    (record, status == "passed")
}

fn run() -> io::Result<bool> {
    let check = env::var("KTASK_CHECK_NAME").map_err(io::Error::other)?;
    let mut args = env::args_os().skip(1);
    let (Some(path), Some(recording), Some(status)) = (args.next(), args.next(), args.next())
    else {
        return Err(io::Error::other(
            "Expected Cargo transcript, recorded screens directory and test exit status",
        ));
    };
    let bytes = fs::read(path)?;
    let transcript = String::from_utf8_lossy(&bytes);
    let cargo_suites = suites(&transcript);
    let cargo_reported = !cargo_suites.is_empty();
    let reports =
        env::var_os("KTASK_ARTIFACT_DIR").map_or_else(|| PathBuf::from("target"), PathBuf::from);
    let base = env::var("KTASK_BASE_COMMIT").unwrap_or_else(|_| "HEAD".into());
    let (screen, verified) = screen_record(
        &check,
        (status == "0")
            .then(|| gate::check(Path::new("."), Path::new(&recording), &reports, &base)),
    );
    for record in records(&check, cargo_suites, screen) {
        println!("KTASK_CHECK_RESULT {record}");
    }
    Ok(verified && cargo_reported)
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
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
        let (screen, verified) = screen_record("full", None);
        assert!(!verified);
        let records = records("full", suites(transcript), screen).collect::<Vec<_>>();
        assert_eq!(records[0]["passed"], 3);
        assert_eq!(records[0]["skipped"], 1);
        assert_eq!(records[1]["status"], "failed");
        assert_eq!(records[2]["status"], "incomplete");
        assert_eq!(
            records[4]["suites"],
            json!([
                "unittests src/lib.rs",
                "tests/tui.rs",
                "tests/smoke.rs",
                SCREENS
            ])
        );
        assert_eq!(records[3]["status"], "incomplete");
        assert!(records[3].get("evidence").is_none());
    }

    #[test]
    fn only_a_completed_screen_comparison_reports_an_artifact_or_none() {
        for (has_changes, evidence) in [(true, "artifact:changed-screens.txt"), (false, "none")] {
            let (record, verified) = screen_record(
                "full",
                Some(Ok(gate::Verification {
                    messages: vec!["Screen comparison finished".into()],
                    has_changes,
                })),
            );
            assert!(verified);
            assert_eq!(record["status"], "passed");
            assert_eq!(record["evidence"], evidence);
            assert_eq!(record["diagnostics"][0], SCREEN_REVIEW);
        }
        let (record, verified) = screen_record("full", Some(Err("Screen differs".into())));
        assert!(!verified);
        assert_eq!(record["status"], "failed");
        assert_eq!(record["diagnostics"][1], "Screen differs");
        assert!(record.get("evidence").is_none());
    }
}
