//! Publish ktask-rs's Nextest and golden-screen results as one versioned check report.
#[allow(dead_code)]
#[path = "../tests/support/gate.rs"]
mod gate;
#[allow(dead_code)]
#[path = "../tests/support/golden.rs"]
mod golden;
#[path = "support/screen_check.rs"]
mod screen_check;

use screen_check::ScreenCheck;
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, ffi::OsString, fs, io, path::Path, process::ExitCode};

const SCREENS: &str = "golden-screens";
const SCREEN_REVIEW: &str = "Review instructions: The check verifies every recorded terminal screen against the approved golden set. Review only the new and changed frames in the changed-screens report, and verify that removed frames have a reason. When the suite declares no separate evidence, no frames changed.";

type Suites = BTreeMap<String, Suite>;

#[derive(Default)]
struct Suite {
    complete: bool,
    passed: u64,
    failed: u64,
    ignored: u64,
}

fn events(transcript: &str) -> impl Iterator<Item = Value> {
    transcript
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
}

fn suites(transcript: &str) -> Suites {
    let mut suites = Suites::new();
    for event in events(transcript) {
        if let Some((name, counts)) = suite_event(&event) {
            let suite = suites.entry(name).or_default();
            suite.complete = counts.is_some();
            if let Some([passed, failed, ignored]) = counts {
                // A target can finish in several batches. Pass and fail counts are
                // per batch, while each summary repeats the target's ignored count.
                suite.passed += passed;
                suite.failed += failed;
                suite.ignored = suite.ignored.max(ignored);
            }
        }
    }
    suites
}

fn report_slowest(transcript: &str) {
    let mut timings = events(transcript)
        .filter(|event| event["type"] == "test")
        .filter_map(|event| {
            Some((
                event["exec_time"].as_f64()?,
                event["name"].as_str()?.to_owned(),
            ))
        })
        .collect::<Vec<_>>();
    timings.sort_by(|left, right| right.0.total_cmp(&left.0).then(left.1.cmp(&right.1)));
    if !timings.is_empty() {
        eprintln!("Slowest completed tests");
        for (seconds, test) in timings.iter().take(10) {
            eprintln!("{seconds:8.2} s  {test}");
        }
    }
}

fn suite_event(event: &Value) -> Option<(String, Option<[u64; 3]>)> {
    if event["type"] != "suite" {
        return None;
    }
    let target = &event["nextest"];
    let name = format!(
        "{}/{}",
        target["kind"].as_str()?,
        target["test_binary"].as_str()?
    );
    let counts = match event["event"].as_str()? {
        // Nextest may report ignored tests first, then start the same target again.
        "started" => None,
        "ok" | "failed" => Some([
            event["passed"].as_u64()?,
            event["failed"].as_u64()?,
            event["ignored"].as_u64()?,
        ]),
        _ => return None,
    };
    Some((name, counts))
}

fn records<'a>(check: &'a str, suites: Suites, screens: Value) -> impl Iterator<Item = Value> + 'a {
    let mut names: Vec<_> = suites.keys().map(String::as_str).collect();
    let missing_cargo = suites.is_empty().then(|| {
        names.push("cargo-tests");
        json!({"version":1,"check":check,"name":"cargo-tests","status":"incomplete",
            "diagnostics":["Nextest produced no suite results. Inspect the check transcript."]})
    });
    names.push(SCREENS);
    let completion = json!({"version":1,"check":check,"suites":names});
    suites.into_iter().map(move |(name, suite)| {
        let mut record = json!({"version":1,"check":check,"name":name,"status":"incomplete","evidence":"transcript"});
        if suite.complete {
            record["status"] = json!(if suite.failed == 0 { "passed" } else { "failed" });
            record["passed"] = json!(suite.passed);
            record["failed"] = json!(suite.failed);
            record["skipped"] = json!(suite.ignored);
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
                "Screen comparison did not run. Inspect the Nextest results and rerun the check."
            ]);
            "incomplete"
        }
    };
    record["status"] = json!(status);
    (record, status == "passed")
}

fn run(
    mut args: impl Iterator<Item = OsString>,
    check: &str,
    project: &Path,
    screens: &ScreenCheck,
    mut output: impl io::Write,
) -> io::Result<bool> {
    let (Some(path), Some(recording), Some(status)) = (args.next(), args.next(), args.next())
    else {
        return Err(io::Error::other(
            "Expected Nextest JSON transcript, recorded screens directory and test exit status",
        ));
    };
    let bytes = fs::read(path)?;
    let transcript = String::from_utf8_lossy(&bytes);
    report_slowest(&transcript);
    let suites = suites(&transcript);
    let passed = !suites.is_empty()
        && suites
            .values()
            .all(|suite| suite.complete && suite.failed == 0)
        && status == "0";
    let (screen, verified) = screen_record(
        check,
        passed.then(|| screens.verify(project, Path::new(&recording), &gate::ignored(&transcript))),
    );
    for record in records(check, suites, screen) {
        writeln!(output, "KTASK_CHECK_RESULT {record}")?;
    }
    Ok(verified && passed)
}

fn main() -> ExitCode {
    let result = env::var("KTASK_CHECK_NAME")
        .map_err(io::Error::other)
        .and_then(|check| {
            run(
                env::args_os().skip(1),
                &check,
                Path::new("."),
                &ScreenCheck::from_env(),
                io::stdout().lock(),
            )
        });
    match result {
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
    use ktask_rs_mk3::scratch::Scratch;
    use std::process::Command;

    #[test]
    fn translates_interleaved_nextest_suites_including_failure_and_interruption() {
        let transcript = r#"
{"type":"suite","event":"started","nextest":{"kind":"lib","test_binary":"ktask_rs_mk3"}}
{"type":"suite","event":"ok","passed":0,"failed":0,"ignored":1,"nextest":{"kind":"lib","test_binary":"ktask_rs_mk3"}}
{"type":"suite","event":"started","nextest":{"kind":"lib","test_binary":"ktask_rs_mk3"}}
{"type":"suite","event":"started","nextest":{"kind":"test","test_binary":"tui"}}
{"type":"suite","event":"started","nextest":{"kind":"test","test_binary":"smoke"}}
{"type":"suite","event":"failed","passed":2,"failed":1,"ignored":0,"nextest":{"kind":"test","test_binary":"tui"}}
{"type":"suite","event":"ok","passed":3,"failed":0,"ignored":1,"nextest":{"kind":"lib","test_binary":"ktask_rs_mk3"}}
{"type":"suite","event":"started","nextest":{"kind":"lib","test_binary":"ktask_rs_mk3"}}
{"type":"suite","event":"ok","passed":1,"failed":0,"ignored":1,"nextest":{"kind":"lib","test_binary":"ktask_rs_mk3"}}
"#;
        let (screen, verified) = screen_record("full", None);
        assert!(!verified);
        let records = records("full", suites(transcript), screen).collect::<Vec<_>>();
        assert_eq!(records[0]["passed"], 4);
        assert_eq!(records[0]["skipped"], 1);
        assert_eq!(records[1]["status"], "incomplete");
        assert_eq!(records[2]["status"], "failed");
        assert_eq!(
            records[4]["suites"],
            json!(["lib/ktask_rs_mk3", "test/smoke", "test/tui", SCREENS])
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

    #[test]
    fn supervised_report_tracks_screen_changes_and_cargo_failures() {
        let sandbox = Scratch::new(&env::temp_dir().join("ktask-screen-check-tests")).unwrap();
        let project = sandbox.path();
        let golden = project.join("tests/golden/ui.screens");
        let recording = project.join("recorded screens");
        let recorded = recording.join("ui.screens");
        let reports = project.join("check artifacts");
        let report = reports.join("changed-screens.txt");
        let transcript = project.join("cargo transcript");
        fs::create_dir_all(golden.parent().unwrap()).unwrap();
        fs::create_dir(&recording).unwrap();

        let git = |args: &[&str]| {
            let name = "Illya Yalovyy";
            let email = "1623643+IllyaYalovyy@users.noreply.github.com";
            let output = Command::new("git")
                .current_dir(project)
                .env("GIT_AUTHOR_NAME", name)
                .env("GIT_AUTHOR_EMAIL", email)
                .env("GIT_COMMITTER_NAME", name)
                .env("GIT_COMMITTER_EMAIL", email)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        for text in ["before", "after"] {
            fs::write(&golden, format!("@@ opened · 80x24 · keyboard\n{text}\n")).unwrap();
            git(&["add", "-f", "tests/golden/ui.screens"]);
            git(&["commit", "-qm", text]);
        }
        fs::copy(&golden, &recorded).unwrap();

        let success = r#"{"type":"suite","event":"ok","passed":1,"failed":0,"ignored":0,"nextest":{"kind":"test","test_binary":"tui"}}"#;
        let failure = r#"{"type":"suite","event":"failed","passed":0,"failed":1,"ignored":0,"nextest":{"kind":"test","test_binary":"tui"}}"#;
        let interrupted =
            r#"{"type":"suite","event":"started","nextest":{"kind":"test","test_binary":"tui"}}"#;
        let report_for = |base: &str, status: &str, cargo_output: &str| {
            fs::write(&transcript, cargo_output).unwrap();
            let args = [
                transcript.as_os_str(),
                recording.as_os_str(),
                status.as_ref(),
            ];
            let mut output = Vec::new();
            let passed = run(
                args.into_iter().map(OsString::from),
                "fixture check",
                project,
                &ScreenCheck {
                    reports: reports.clone(),
                    base: base.into(),
                },
                &mut output,
            )
            .unwrap();
            let [cargo, screens, completion]: [Value; 3] = String::from_utf8(output)
                .unwrap()
                .lines()
                .map(|line| {
                    serde_json::from_str(line.strip_prefix("KTASK_CHECK_RESULT ").unwrap()).unwrap()
                })
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            assert_eq!(
                completion,
                json!({"version":1,"check":"fixture check",
                "suites":["test/tui","golden-screens"]})
            );
            assert_eq!(cargo["name"], "test/tui");
            assert_eq!(screens["name"], "golden-screens");
            assert_eq!(screens["version"], 1);
            assert_eq!(screens["check"], "fixture check");
            assert_eq!(screens["diagnostics"][0], SCREEN_REVIEW);
            (passed, cargo, screens)
        };

        let (passed, cargo, screens) = report_for("HEAD^", "0", success);
        assert!(passed);
        assert_eq!(cargo["status"], "passed");
        assert_eq!(screens["status"], "passed");
        assert_eq!(screens["evidence"], "artifact:changed-screens.txt");
        let changed = fs::read_to_string(&report).unwrap();
        assert!(changed.contains("--- before\nbefore\n"), "{changed}");
        assert!(changed.contains("+++ after\nafter\n"), "{changed}");

        // A retry with no changes removes the earlier artifact.
        let (passed, _, screens) = report_for("HEAD", "0", success);
        assert!(passed);
        assert_eq!(screens["status"], "passed");
        assert_eq!(screens["evidence"], "none");
        assert!(!report.exists());

        let (passed, cargo, screens) = report_for("HEAD^", "100", failure);
        assert!(!passed);
        assert_eq!(cargo["status"], "failed");
        assert_eq!(screens["status"], "incomplete");
        assert!(screens.get("evidence").is_none());
        assert!(
            screens["diagnostics"][1]
                .as_str()
                .unwrap()
                .contains("comparison did not run")
        );
        assert!(!report.exists());

        let (passed, cargo, screens) = report_for("HEAD^", "130", interrupted);
        assert!(!passed);
        assert_eq!(cargo["status"], "incomplete");
        assert_eq!(screens["status"], "incomplete");

        fs::write(&recorded, "@@ opened · 80x24 · keyboard\ndifferent\n").unwrap();
        let (passed, cargo, screens) = report_for("HEAD", "0", success);
        assert!(!passed);
        assert_eq!(cargo["status"], "passed");
        assert_eq!(screens["status"], "failed");
        assert!(screens.get("evidence").is_none());
        assert!(
            screens["diagnostics"][1]
                .as_str()
                .unwrap()
                .contains("differs from its golden")
        );
    }
}
