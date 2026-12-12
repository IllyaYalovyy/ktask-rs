use super::{
    BIN, Fixture, Result, Running, Terminal, fs, log_contains, open_following_logs, press,
    repair_log, support,
};
use serde_json::{Value, json};

const TESTS: &str =
    "demo::adds and demo::totals fail on empty input. I will return zero so totals are correct.";
const SCREENS: &str =
    "The Queue empty-state and footer screens differ. I will restore the layout so both views fit.";
const REVIEW: &str = "The export drops its last row. Restore the row so results include every record, including single-row reports and filtered exports that finish on a page boundary. Recheck the generated file against the source records to verify the exported count.";
const VALIDATION: &str = "Two blockers remain: missing last row and duplicate header. Keep the row and emit one header so exports can be imported.";
const CLAIM: &str = "1. I corrected issue No. 42 during the Jan. 1 rollover and expanded verification to cover empty groups, groups containing a zero and reports with multiple groups, with the total rendered consistently in the footer and exported data and with a regression test that compares the exported rows against the displayed totals so downstream consumers receive the same result.";

fn reply(summary: &str, repair: Option<&str>, blockers: &[&str], criterion_met: bool) -> String {
    json!({
        "outcome": if blockers.is_empty() { "complete" } else { "changes_requested" },
        "summary": summary, "repair_summary": repair, "question": null,
        "direction": {"call": "improving", "evidence": "The work is closer to done.", "plan": null, "question": null},
        "criteria": [{"ordinal": 1, "passed": criterion_met, "evidence": "Export fixture"}],
        "findings": blockers.iter().map(|description| json!({"severity": "critical", "description":description, "task":null})).collect::<Vec<_>>()
    }).to_string()
}

fn provider_event(f: &Fixture, name: &str, content: &str) -> Result {
    let event = json!({"type":"item.completed","item":{"type":"agent_message","text":content}});
    Ok(fs::write(
        f.scratch.path().join(name),
        format!("{event}\n"),
    )?)
}

fn configure_provider(f: &Fixture) -> Result {
    let fixtures = [
        ("tests-indented", "Repair summary:  Suite unit · passed".into()),
        ("tests-suite", "Repair summary: Suite unit · parser · passed".into()),
        ("tests-spaced-suite", "Repair summary: Suite unit ·  passed".into()),
        ("tests-spaced-count", "Repair summary: running  240 tests".into()),
        (
            "tests-suite-statuses",
            "Repair summary: Suite totals · failed. Suite smoke · passed.".into(),
        ),
        ("tests-exit-status", "Repair summary: Failed (exit 101).".into()),
        (
            "tests-headline-status",
            "Repair summary: Check build failed (exit 2). test demo::parse ... ok".into(),
        ),
        (
            "tests-framing",
            "Repair summary: Check build exited 0 but its tests failed · 11 passed, 2 failed,\n0 ignored\nSuite totals · failed\nEvidence: artifact:unit results.txt\nExit code  0".into(),
        ),
        (
            "tests-reason",
            format!("Repair summary: test demo::adds ... FAILED. {TESTS} test demo::parse ... ok"),
        ),
        ("screens-reason", format!("Repair summary: {SCREENS}")),
        (
            "retry-reason",
            "Repair summary: A fresh worker replaced the original explanation.".into(),
        ),
        (
            "review-verdict",
            reply(
                "Detailed review",
                Some(&format!(
                    "Repair summary unavailable. See the log. {REVIEW}"
                )),
                &["export.rs:10 drops the final row"],
                false,
            ),
        ),
        (
            "validation-verdict",
            reply(
                "Detailed validation",
                Some(VALIDATION),
                &[
                    "export.rs:10 drops the final row",
                    "export.rs:44 writes a second header",
                ],
                false,
            ),
        ),
        ("tests-done", reply(CLAIM, Some(TESTS), &[], true)),
        ("done", reply("I updated the export.", None, &[], true)),
    ];
    for (name, content) in fixtures {
        provider_event(f, name, &content)?;
    }
    support::write_executable(&f.scratch.path().join("bin/codex"), br#"#!/bin/sh
set -eu
model=
while [ "$#" -gt 0 ]; do
    if [ "$1" = -m ]; then shift; model="$1"; fi
    shift
done
prompt=$(cat)
packet=$(printf '%s\n' "$prompt" | sed -n 's/^Read-only index directory: //p' | head -1)
scope=$(cat "$packet/workflow.txt")
await() { until [ -f "$HOME/$1" ]; do sleep 0.05; done; }
printf '%s\n' "$model" >> "$HOME/calls"
case "$model" in
execution)
    case "$scope" in
    *'Supervisor checks failed, repair round 1/10'*)
        touch "$HOME/first-repair"
        await publish-tests
        if [ -f "$HOME/resumed" ]; then
            cat "$HOME/retry-reason"
            touch "$HOME/retry-published"
        else
            cat "$HOME/tests-indented"
            cat "$HOME/tests-suite"
            cat "$HOME/tests-spaced-suite"
            cat "$HOME/tests-spaced-count"
            cat "$HOME/tests-suite-statuses"
            cat "$HOME/tests-exit-status"
            cat "$HOME/tests-headline-status"
            cat "$HOME/tests-framing"
            cat "$HOME/tests-reason"
        fi
        await release-first
        printf 'verified totals\n' > result.txt
        cat "$HOME/tests-done";;
    *'Supervisor checks failed, repair round 2/10'*)
        grep -q 'changed-screens.txt' "$packet/artifacts.jsonl"
        cat "$HOME/screens-reason"
        await release-second
        printf 'verified layout\n' > result.txt
        cat "$HOME/done";;
    *'Normal review/fix cycle, repair round 3/10'*)
        await release-third
        printf 'verified export\n' > result.txt
        cat "$HOME/done";;
    *'Normal review/fix cycle, repair round 1/10'*)
        touch "$HOME/verdict-repair-started"
        await release-verdict-repair
        printf 'verified export\n' > result.txt
        cat "$HOME/done";;
    *'Normal review/fix cycle, repair round 2/10'*)
        touch "$HOME/redirect-repair-started"
        await release-redirect-repair
        printf 'verified footer\n' > result.txt
        cat "$HOME/done";;
    *)
        printf 'verified\n' > result.txt
        cat "$HOME/done";;
    esac;;
review)
    case "$prompt" in
    *'Specialist review through the concurrency lens'*) cat "$HOME/concurrency-verdict";;
    *'Specialist review through the security lens'*) cat "$HOME/security-verdict";;
    *)
        if [ ! -f "$HOME/review-decided" ]; then
            touch "$HOME/review-decided"
            cat "$HOME/review-verdict"
        else cat "$HOME/done"; fi;;
    esac;;
validation)
    if [ ! -f "$HOME/validation-decided" ]; then
        touch "$HOME/validation-started"
        await release-validation
        touch "$HOME/validation-decided"
        cat "$HOME/validation-verdict"
    elif [ -f "$HOME/second-validation-verdict" ] && [ ! -f "$HOME/second-validation-decided" ]; then
        touch "$HOME/second-validation-decided"
        cat "$HOME/second-validation-verdict"
    else cat "$HOME/done"; fi;;
*) exit 90;;
esac
printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":80,"cached_input_tokens":12,"output_tokens":20}}'
"#)?;
    Ok(())
}

fn configure(f: &Fixture) -> Result {
    configure_provider(f)?;
    let check = r#"set -eu
suite() { printf 'KTASK_CHECK_RESULT {"version":1,"check":"build",%s}\n' "$1"; }
case "$(cat result.txt)" in
verified)
    suite '"name":"unit · parser","status":"passed","passed":8,"failed":0,"skipped":0'
    printf '%s\n' 'demo::adds and demo::totals on empty input' > "$KTASK_ARTIFACT_DIR/unit results.txt"
    suite '"name":"totals","status":"failed","passed":3,"failed":2,"skipped":0,"diagnostics":["demo::adds on empty input","demo::totals on empty input"],"evidence":"artifact:unit results.txt"'
    suite '"suites":["unit · parser","totals"]';;
'verified totals')
    touch "$HOME/verifying-totals"
    until [ -f "$HOME/release-check" ]; do sleep 0.05; done
    printf '%s\n' 'Queue empty-state screen differs' 'Queue footer screen differs' > "$KTASK_ARTIFACT_DIR/changed-screens.txt"
    suite '"name":"unittests","status":"passed","passed":13,"failed":0,"skipped":0'
    suite '"name":"golden-screens","status":"failed","passed":0,"failed":0,"skipped":0,"evidence":"artifact:changed-screens.txt"'
    suite '"suites":["unittests","golden-screens"]'
    exit 2;;
*)
    suite '"name":"unittests","status":"passed","passed":13,"failed":0,"skipped":0'
    suite '"suites":["unittests"]';;
esac"#;
    f.ok(&[
        "check-set",
        "build",
        "--command",
        check,
        "--report",
        "required",
    ])?;
    Ok(())
}

fn release(f: &Fixture, name: &str) -> Result {
    Ok(fs::write(f.scratch.path().join(name), "")?)
}

fn wait_for(f: &Fixture, name: &str) -> Result {
    support::eventually(name, || {
        Ok(f.scratch.path().join(name).exists().then_some(()))
    })
}

/// Waits until the turn of `role` that wrote `marker` is a stored running step, so that the
/// Workflow rail shows it until the test releases the turn.
fn turn_running(f: &Fixture, marker: &str, role: &str) -> Result {
    wait_for(f, marker)?;
    let db = f.db()?;
    support::eventually(&format!("{role} step stored"), || {
        let stored: i64 = db.connection().query_row(
            "SELECT count(*) FROM attempt_steps WHERE role=?1 AND state='running'",
            [role],
            |row| row.get(0),
        )?;
        Ok((stored == 1).then_some(()))
    })
}

fn current(f: &Fixture, expected: &str) -> Result<Value> {
    support::eventually(expected, || {
        let task = f.ok(&["current"])?;
        let exists = task["attempts"][0]["repair_rounds"]
            .as_array()
            .is_some_and(|rounds| {
                rounds
                    .iter()
                    .any(|round| round["summary"] == expected && round["active"] == true)
            });
        Ok(exists.then_some(task))
    })
}

fn terminals(f: &Fixture, mut inspect: impl FnMut(&mut Terminal, bool, u16) -> Result) -> Result {
    for (cols, rows) in [(70, 22), (140, 40)] {
        for mouse in [false, true] {
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("navigation ready", |s| s.contains("2 Queue"))?;
            press(&mut terminal, mouse, "2 Queue", "2")?;
            terminal.screen("Queue open", |s| s.contains("Queue ·"))?;
            press(&mut terminal, mouse, "1 Current", "1")?;
            inspect(&mut terminal, mouse, cols)?;
            terminal.send("q\r")?;
            terminal.finish()?;
        }
    }
    Ok(())
}

fn workflow_text(screen: &str) -> Option<String> {
    let (_, body) = screen.split_once(" Workflow ")?;
    let (workflow, _) = body.split_once("\n╰")?;
    Some(
        workflow
            .replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn stage_frame(f: &Fixture, label: &str, predicate: impl Fn(&str, u16) -> bool) -> Result {
    terminals(f, |t, mouse, cols| {
        let screen = t.screen(label, |s| {
            workflow_text(s).is_some_and(|text| predicate(&text, cols))
        })?;
        support::record(label, mouse, &screen);
        Ok(())
    })
}

#[test]
fn current_explains_each_repair_and_keeps_it_after_resume() -> Result {
    const JUDGE_START: &str = "Repair round 3/10 · Validate final judge requested changes";
    let f = Fixture::new()?;
    configure(&f)?;
    f.add("Repair tests, screens and the export")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    wait_for(&f, "first-repair")?;
    stage_frame(&f, "VERIFY SUMMARY PENDING", |s, _| {
        s.contains("Verify check build failed.")
            && s.contains("Repair summary pending.")
            && s.contains("See the log.")
            && !s.contains("exit 2")
            && !s.contains("exited 0")
            && !s.contains("unit · parser")
    })?;
    release(&f, "publish-tests")?;
    let attempt = current(&f, TESTS)?["attempts"][0]["id"].clone();
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    release(&f, "resumed")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    wait_for(&f, "retry-published")?;
    let resumed = current(&f, TESTS)?;
    assert_eq!(resumed["attempts"][0]["id"], attempt);
    assert_eq!(
        resumed["attempts"][0]["repair_rounds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    stage_frame(&f, "VERIFY NAMED TESTS", |s, _| {
        s.contains("demo::adds and demo::totals fail") && s.contains("so totals are correct.")
    })?;
    release(&f, "release-first")?;
    wait_for(&f, "verifying-totals")?;
    stage_frame(&f, "WORKER CLAIM WHILE VERIFYING", |s, cols| {
        s.contains("demo::adds and demo::totals fail")
            && if cols == 70 {
                s.ends_with("Worker claim (unverified): See the log for the rest.")
            } else {
                s.ends_with(&format!("Worker claim (unverified): {CLAIM}"))
            }
    })?;
    release(&f, "release-check")?;
    let second = current(&f, SCREENS)?;
    let check = &second["attempts"][0]["steps"][4];
    assert_eq!(check["counts"]["failed"], 0);
    assert_eq!(check["check_report"]["suites"][0]["status"], "passed");
    assert_eq!(
        check["check_report"]["suites"][1]["evidence"],
        "artifact:changed-screens.txt"
    );
    assert_eq!(second["attempts"][0]["repair_rounds"][0]["active"], false);
    assert_eq!(
        second["attempts"][0]["repair_rounds"][0]["worker_claim"],
        CLAIM
    );
    stage_frame(&f, "VERIFY SCREENS ONLY", |s, _| {
        s.contains("Queue empty-state and footer screens differ.") && !s.contains("Worker claim")
    })?;
    release(&f, "release-second")?;
    turn_running(&f, "validation-started", "validation")?;
    stage_frame(&f, "REVIEW BLOCKER", |s, cols| {
        s.contains("Review · awaiting validation ·")
            && s.contains("export drops its last row.")
            && if cols == 70 {
                s.contains("See the log for the rest.") && !s.contains("Repair summary unavailable")
            } else {
                s.contains("verify the exported count.") && !s.contains("See the log for the rest.")
            }
    })?;
    let task = f.ok(&["current"])?;
    assert!(
        task["attempts"][0]["logs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row.as_str().is_some_and(|line| line.contains(REVIEW))),
        "the log retains the complete Review summary"
    );
    let logs = open_following_logs(&f, "▶ Validate")?;
    release(&f, "release-validation")?;
    let judge = current(&f, VALIDATION)?;
    for (mut t, mouse) in logs {
        let screen = t.screen("Log shows the final judge's repair round start", |s| {
            log_contains(s, JUDGE_START)
                && s.split_once(JUDGE_START).is_some_and(|(_, after)| {
                    after.contains("repair: codex/execution · new session")
                })
        })?;
        support::record("VALIDATE REPAIR START IN LOG", mouse, &screen);
        t.send("q\r")?;
        t.finish()?;
    }
    assert_eq!(
        judge["attempts"][0]["repair_rounds"][2]["stage"],
        "validate"
    );
    let output = f.process().args(["current"]).output()?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    for (round, stage, summary) in [
        (1, "Verify", TESTS),
        (2, "Verify", SCREENS),
        (3, "Validate", VALIDATION),
    ] {
        assert!(
            text.contains(&format!("Repair round {round} · {stage} · {summary}")),
            "{text}"
        );
    }
    terminals(&f, |t, mouse, _| {
        let screen = t.screen("validation names all blockers", |s| {
            s.contains("Two blockers remain: missing last row and duplicate header.")
                && s.contains("so exports can be imported.")
        })?;
        support::record("VALIDATION BLOCKERS", mouse, &screen);
        press(t, mouse, "g Path", "g")?;
        let screen = t.screen("Path includes the first round", |s| {
            s.contains("Attempt workflow") && s.contains("demo::adds")
        })?;
        support::record("REPAIRS IN PATH", mouse, &screen);
        if !screen.contains("↶ Validate → Repair round 3") {
            press(t, mouse, "Down", "\x1b[6~")?;
        }
        let screen = t.screen("Path includes the last round", |s| {
            s.contains("Attempt workflow") && s.contains("↶ Validate → Repair round 3")
        })?;
        support::record("LAST REPAIR IN PATH", mouse, &screen);
        t.send("\x1b")?;
        t.screen("Path closed", |s| !s.contains("Attempt workflow"))?;
        Ok(())
    })?;
    release(&f, "release-third")?;
    assert!(runner.0.wait()?.success());
    let task = f.ok(&["show", "1"])?;
    let rounds = task["attempts"][0]["repair_rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 3);
    assert!(rounds.iter().all(|round| round["active"] == false));
    assert_eq!(
        repair_log(&f)?,
        [
            "Repair round 1/10 · Verify check build failed",
            "Repair round 2/10 · Verify check build failed",
            JUDGE_START,
        ]
    );
    assert_eq!(
        fs::read_to_string(f.scratch.path().join("calls"))?,
        "execution\nexecution\nexecution\nexecution\nreview\nvalidation\nexecution\nreview\nvalidation\n"
    );
    terminals(&f, |t, mouse, _| {
        press(t, mouse, "3 History", "3")?;
        t.screen("repair task in History", |s| {
            s.contains("History · 1 shown / 1 total")
        })?;
        press(t, mouse, "Enter Details", "\r")?;
        let screen = t.screen("History includes the first repair", |s| {
            s.contains("Task details / attempts") && s.contains("demo::adds")
        })?;
        support::record("REPAIRS IN HISTORY", mouse, &screen);
        if !screen.contains("Two blockers remain:") {
            press(t, mouse, "Down", "\x1b[6~")?;
        }
        let screen = t.screen("History includes the last repair", |s| {
            s.contains("Task details / attempts") && s.contains("Two blockers remain:")
        })?;
        support::record("LAST REPAIR IN HISTORY", mouse, &screen);
        t.send("\x1b")?;
        t.screen("History details closed", |s| {
            !s.contains("Task details / attempts")
        })?;
        Ok(())
    })?;
    f.no_scratch()
}

#[test]
fn critical_findings_fill_missing_repair_summaries() -> Result {
    const REVIEW_FINDING: &str = "The footer is missing.";
    const JUDGE_FINDINGS: &str =
        "2 blockers. The header appears twice. The export omits the last row.";
    const LEGACY_JUDGE_WORDING: &str = "Critical: The header appears twice. Importers treat the second header as data.\nCritical: The export omits the last row. Compare it with the source data.";
    const SECOND_FINDING: &str = "Redirect: The footer is missing.";
    const PLAN_ONLY: &str = "Redirect: Use the existing exporter.";
    const LEGACY_FOOTER_WORDING: &str = "Redirect: Use the existing exporter.\nCritical: The footer is missing. The log says:\nCritical: See the log.";
    const EXPORT_FINDING: &str = "Repair summary unavailable. See the log. The export omits the last row. Compare it with the source data.";
    let f = Fixture::new()?;
    configure_provider(&f)?;
    provider_event(
        &f,
        "review-verdict",
        &reply(
            "Export review",
            None,
            &[
                "Review failed.\nRepair summary unavailable. See the log. The footer is missing. Compare it with the source data.",
            ],
            true,
        ),
    )?;
    provider_event(
        &f,
        "validation-verdict",
        &reply(
            "Export validation",
            Some("Repair summary: See the log for the rest."),
            &[
                "The header appears twice. Importers treat the second header as data.",
                EXPORT_FINDING,
            ],
            false,
        ),
    )?;
    let mut second_verdict: Value = serde_json::from_str(&reply(
        "Export follow-up validation\nCritical: The footer is missing.",
        None,
        &[
            "Validate failed.\nRepair summary unavailable. See the log. The footer is missing. The log says:\nCritical: See the log.",
        ],
        true,
    ))?;
    second_verdict["direction"] = json!({
        "call": "not_improving", "evidence": "The export duplicates the existing exporter.",
        "plan": "Use the existing exporter. Verify it emits the footer.", "question": null
    });
    provider_event(&f, "second-validation-verdict", &second_verdict.to_string())?;
    f.add("Summarize the export blockers")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    turn_running(&f, "validation-started", "validation")?;
    let shows_review = |s: &str, _| {
        s.contains(&format!("Review · awaiting validation · {REVIEW_FINDING}"))
            && !s.contains("Compare it with the source data")
    };
    stage_frame(&f, "REVIEW FINDING AWAITS VALIDATION", shows_review)?;
    let attempt = f.ok(&["current"])?["attempts"][0]["id"].clone();
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    // Recreate the saved state of an ordinary review recorded before summaries were derived.
    assert_eq!(
        f.db()?.connection().execute(
            "UPDATE attempt_steps SET repair_summary=NULL
             WHERE attempt_id=?1 AND role='review' AND state='changes_requested'",
            [attempt.as_i64().unwrap()],
        )?,
        1
    );
    fs::remove_file(f.scratch.path().join("validation-started"))?;
    runner = Running(f.process().args(["run"]).spawn()?);
    turn_running(&f, "validation-started", "validation")?;
    assert_eq!(f.ok(&["current"])?["attempts"][0]["id"], attempt);
    assert_eq!(
        fs::read_to_string(f.scratch.path().join("calls"))?,
        "execution\nreview\nvalidation\nvalidation\n"
    );
    stage_frame(&f, "SAVED REVIEW FINDING AFTER RESUME", shows_review)?;
    release(&f, "release-validation")?;
    turn_running(&f, "verdict-repair-started", "execution")?;
    assert_eq!(current(&f, JUDGE_FINDINGS)?["attempts"][0]["id"], attempt);
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    // Older Validate rounds kept the opening verdict in context but could save no summary.
    assert_eq!(
        f.db()?.connection().execute(
            "UPDATE repair_rounds SET summary=NULL WHERE stage='validate' AND event_id IN
             (SELECT id FROM events WHERE attempt_id=?1)",
            [attempt.as_i64().unwrap()],
        )?,
        1
    );
    let paused = f.ok(&["show", "1"])?;
    assert_eq!(
        paused["attempts"][0]["repair_rounds"][0]["summary"],
        JUDGE_FINDINGS
    );
    fs::remove_file(f.scratch.path().join("verdict-repair-started"))?;
    runner = Running(f.process().args(["run"]).spawn()?);
    turn_running(&f, "verdict-repair-started", "execution")?;
    let task = current(&f, JUDGE_FINDINGS)?;
    assert_eq!(task["attempts"][0]["id"], attempt);
    let stored: String = f.db()?.connection().query_row(
        "SELECT summary FROM repair_rounds WHERE stage='validate' AND event_id IN
         (SELECT id FROM events WHERE attempt_id=?1)",
        [attempt.as_i64().unwrap()],
        |row| row.get(0),
    )?;
    assert_eq!(stored, JUDGE_FINDINGS);
    assert_eq!(
        task["attempts"][0]["repair_rounds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let names_both = |s: &str| {
        s.replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains(JUDGE_FINDINGS)
    };
    terminals(&f, |t, mouse, _| {
        let screen = t.screen("Current names the judge's blockers", |s| {
            workflow_text(s).is_some_and(|text| names_both(&text))
        })?;
        support::record("JUDGE FINDINGS IN CURRENT", mouse, &screen);
        press(t, mouse, "g Path", "g")?;
        let screen = t.screen("Path names the judge's blockers", |s| {
            support::dialog_text(s, "Attempt workflow", None)
                .contains(&format!("↶ Validate → Repair round 1 · {JUDGE_FINDINGS}"))
        })?;
        support::record("JUDGE FINDINGS IN PATH", mouse, &screen);
        press(t, mouse, "Close", "\x1b")?;
        Ok(())
    })?;
    release(&f, "release-verdict-repair")?;
    turn_running(&f, "redirect-repair-started", "execution")?;
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    // The earlier runner stored the first plan sentence when the judge omitted its summary.
    assert_eq!(
        f.db()?.connection().execute(
            "UPDATE repair_rounds SET summary=?1 WHERE round=2 AND stage='validate' AND event_id IN
         (SELECT id FROM events WHERE attempt_id=?2)",
            rusqlite::params![PLAN_ONLY, attempt.as_i64().unwrap()],
        )?,
        1
    );
    let paused = f.ok(&["show", "1"])?;
    assert_eq!(
        paused["attempts"][0]["repair_rounds"][1]["summary"],
        SECOND_FINDING
    );
    fs::remove_file(f.scratch.path().join("redirect-repair-started"))?;
    runner = Running(f.process().args(["run"]).spawn()?);
    turn_running(&f, "redirect-repair-started", "execution")?;
    let stored: String = f.db()?.connection().query_row(
        "SELECT summary FROM repair_rounds WHERE round=2 AND stage='validate' AND event_id IN
         (SELECT id FROM events WHERE attempt_id=?1)",
        [attempt.as_i64().unwrap()],
        |row| row.get(0),
    )?;
    assert_eq!(stored, SECOND_FINDING);
    stage_frame(&f, "REDIRECT FINDING AFTER RESUME", |s, _| {
        s.contains(SECOND_FINDING) && !s.contains(PLAN_ONLY)
    })?;
    release(&f, "release-redirect-repair")?;
    assert!(runner.0.wait()?.success());
    history_frame(
        &f,
        "JUDGE FINDINGS IN HISTORY",
        JUDGE_FINDINGS,
        SECOND_FINDING,
    )?;
    verify_legacy_history(
        &f,
        attempt.as_i64().unwrap(),
        [PLAN_ONLY, SECOND_FINDING],
        [LEGACY_JUDGE_WORDING, LEGACY_FOOTER_WORDING],
    )?;
    f.no_scratch()
}

#[test]
fn verify_keeps_the_explanation_between_suite_statuses() -> Result {
    for explanation in [
        "Suite totals · failed. demo::adds failed (exit 101) on empty input. Return zero. Suite smoke · passed.",
        "Suite totals failed (exit 101) on empty input. Return zero. Suite smoke · passed.",
        "Suite totals failed (exit 101) on empty input; Suite smoke · passed.",
        "Check the empty-input guard. demo::adds failed (exit 101) · 0 passed, 1 failed, 0 ignored",
        "The test demo::adds failed (exit 101) on empty input, but test demo::parse ... ok.",
    ] {
        let f = Fixture::new()?;
        configure(&f)?;
        provider_event(
            &f,
            "tests-reason",
            &format!("Repair summary: {explanation}"),
        )?;
        f.add("Guard empty input")?;
        let mut runner = Running(f.process().args(["run"]).spawn()?);
        wait_for(&f, "first-repair")?;
        release(&f, "publish-tests")?;
        current(&f, explanation)?;
        f.ok(&["pause"])?;
        assert!(runner.0.wait()?.success());
        f.no_scratch()?;
    }
    Ok(())
}

#[test]
fn a_retained_redirect_verdict_recovers_the_finding_from_before_resume() -> Result {
    const FINDING: &str = "Save falsely reports ‘Disk full.’";
    const EXPECTED: &str = "Redirect: Save falsely reports ‘Disk full.’";
    const ARTIFACT_SUMMARY: &str =
        "Check full-gate failed (exit 2)\nEvidence: artifact:changed-screens.txt";
    let f = Fixture::new()?;
    configure_provider(&f)?;
    f.ok(&["check-set", "unit tests", "--command", "test -f result.txt"])?;
    f.ok(&["check-set", "full-gate", "--report", "required", "--command", r#"set -eu
printf '%s\n' 'fixture evidence' > "$KTASK_ARTIFACT_DIR/changed-screens.txt"
printf '%s\n' 'KTASK_CHECK_RESULT {"version":1,"check":"full-gate","name":"golden","status":"passed","evidence":"artifact:changed-screens.txt"}' 'KTASK_CHECK_RESULT {"version":1,"check":"full-gate","suites":["golden"]}'"#])?;
    let description = format!("{FINDING} Reproduce with the filename {}.", "a".repeat(230));
    let review = reply(
        "Save failed",
        Some(ARTIFACT_SUMMARY),
        &[&description],
        false,
    );
    provider_event(&f, "review-verdict", &review)?;
    let mut verdict: Value = serde_json::from_str(&review)?;
    verdict["repair_summary"] = json!("Check build reported unsuccessful suites");
    verdict["direction"] = json!({
        "call": "not_improving", "evidence": "Save still reports the wrong error.",
        "plan": "Run ‘Stop. Go’ in Current.", "question": null
    });
    provider_event(&f, "validation-verdict", &verdict.to_string())?;
    f.add("Report the error from Save")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    turn_running(&f, "validation-started", "validation")?;
    let review_summary: String = f.db()?.connection().query_row(
        "SELECT repair_summary FROM attempt_steps WHERE role='review' AND state='changes_requested'",
        [], |row| row.get(0),
    )?;
    assert_eq!(review_summary, FINDING);
    release(&f, "release-validation")?;
    turn_running(&f, "verdict-repair-started", "execution")?;
    let task = current(&f, EXPECTED)?;
    let attempt = task["attempts"][0]["id"].as_i64().unwrap();
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    // Restore a retained verdict as written before check headlines were filtered on write.
    let db = f.db()?;
    let context: String = db.connection().query_row(
        "SELECT context FROM attempt_progress WHERE attempt_id=?1",
        [attempt],
        |row| row.get(0),
    )?;
    let (prefix, payload) = context.rsplit_once('\n').unwrap();
    let mut raw: Value = serde_json::from_str(payload)?;
    raw["assessment"]["repair_summary"] = json!(ARTIFACT_SUMMARY);
    db.connection().execute(
        "UPDATE attempt_progress SET context=?2 WHERE attempt_id=?1",
        rusqlite::params![attempt, format!("{prefix}\n{raw}")],
    )?;
    // The old formatter ended the plan excerpt at the period inside the quoted input.
    assert_eq!(
        f.db()?.connection().execute(
            "UPDATE repair_rounds SET summary='Redirect: Run ‘Stop.' WHERE stage='validate'
             AND event_id IN (SELECT id FROM events WHERE attempt_id=?1)",
            [attempt],
        )?,
        1
    );
    let paused = f.ok(&["show", "1"])?;
    assert_eq!(
        paused["attempts"][0]["repair_rounds"][0]["summary"],
        EXPECTED
    );
    release(&f, "release-verdict-repair")?;
    f.ok(&["run"])?;
    let stored: String = f.db()?.connection().query_row(
        "SELECT summary FROM repair_rounds WHERE stage='validate'
         AND event_id IN (SELECT id FROM events WHERE attempt_id=?1)",
        [attempt],
        |row| row.get(0),
    )?;
    assert_eq!(stored, EXPECTED);
    f.no_scratch()
}

fn verify_legacy_history(
    f: &Fixture,
    attempt: i64,
    redirect: [&str; 2],
    legacy_summaries: [&str; 2],
) -> Result {
    {
        let db = f.db()?;
        // Recreate an older History entry after its repair context has been replaced.
        assert_eq!(
            db.connection().execute(
                "UPDATE repair_rounds SET summary=CASE WHEN round=2 THEN ?2 END
                 WHERE stage='validate' AND event_id IN
             (SELECT id FROM events WHERE attempt_id=?1)",
                rusqlite::params![attempt, redirect[0]],
            )?,
            2
        );
        assert_eq!(
            db.connection().execute(
                "UPDATE attempt_progress SET context='Archived repair context' WHERE attempt_id=?1",
                [attempt],
            )?,
            1
        );
    }
    let task = f.ok(&["show", "1"])?;
    assert_eq!(
        task["attempts"][0]["repair_rounds"][1]["summary"],
        redirect[1]
    );
    assert_eq!(
        f.db()?.connection().execute(
            "UPDATE attempt_progress SET evidence='Archived repair evidence' WHERE attempt_id=?1",
            [attempt],
        )?,
        1
    );
    // The archived report can start with an unavailable notice before the footer finding.
    assert_eq!(
        f.db()?.connection().execute(
            "UPDATE attempt_steps SET report=replace(report, ?2, ?3)
             WHERE attempt_id=?1 AND role='validation' AND instr(report, ?2)>0",
            rusqlite::params![
                attempt,
                "\nCritical: Validate failed.",
                "\nCritical: Repair summary unavailable. See the log.\nCritical: Validate failed."
            ],
        )?,
        1
    );
    let task = f.ok(&["show", "1"])?;
    let rounds = task["attempts"][0]["repair_rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 2);
    for (round, expected) in rounds.iter().zip(legacy_summaries) {
        assert_eq!(round["stage"], "validate");
        assert_eq!(round["active"], false);
        assert_eq!(round["summary"], expected);
    }
    history_frame(
        f,
        "LEGACY VERDICT IN HISTORY",
        legacy_summaries[0],
        legacy_summaries[1],
    )
}

fn history_frame(f: &Fixture, label: &str, first_round: &str, second_round: &str) -> Result {
    let first_round = first_round.split_whitespace().collect::<Vec<_>>().join(" ");
    let second_round = second_round
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    terminals(f, |t, mouse, _| {
        press(t, mouse, "3 History", "3")?;
        t.screen("repaired task in History", |s| {
            s.contains("History · 1 shown / 1 total")
        })?;
        press(t, mouse, "Enter Details", "\r")?;
        let screen = t.screen(label, |s| {
            let details = support::dialog_text(s, "Task details / attempts", None);
            details.contains(&format!("Repair round 1 · Validate · {first_round}"))
                && details.contains(&format!("Repair round 2 · Validate · {second_round}"))
        })?;
        support::record(label, mouse, &screen);
        press(t, mouse, "Close", "\x1b")?;
        Ok(())
    })
}

#[test]
fn a_single_lens_finding_is_shown_without_a_repair_summary() -> Result {
    let f = Fixture::new()?;
    configure_provider(&f)?;
    f.ok(&["lens", "defaults", "--set", "security"])?;
    provider_event(
        &f,
        "security-verdict",
        &reply(
            "Current input review",
            None,
            &["Typing ‘Stop. Go’ crashes Current. The input handler exits."],
            true,
        ),
    )?;
    fs::copy(
        f.scratch.path().join("done"),
        f.scratch.path().join("validation-verdict"),
    )?;
    f.add("Summarize the Current input blocker")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    turn_running(&f, "validation-started", "validation")?;
    stage_frame(&f, "SINGLE LENS FINDING AWAITS VALIDATION", |s, _| {
        s.contains("Review · awaiting validation · Typing ‘Stop. Go’ crashes Current.")
            && !s.contains("The input handler exits.")
    })?;
    release(&f, "release-validation")?;
    assert!(runner.0.wait()?.success());
    f.no_scratch()
}

#[test]
fn current_counts_blocking_lenses_and_keeps_their_names_after_resume() -> Result {
    for missing_summary in [false, true] {
        let f = Fixture::new()?;
        configure_provider(&f)?;
        f.ok(&["lens", "defaults", "--set", "concurrency", "security"])?;
        provider_event(
            &f,
            "concurrency-verdict",
            &reply(
                "Concurrent retries overwrite data",
                Some(
                    "Concurrent retries overwrite data. Keep the existing row during retries so a second request cannot replace the value from the first request.",
                ),
                &[
                    "Two requests with the same ID can finish in a different order and the second response replaces the row already saved by the first.",
                ],
                true,
            ),
        )?;
        provider_event(
            &f,
            "security-verdict",
            &reply(
                "Expired invites still work",
                (!missing_summary).then_some("Expired invites still work. Check expiration before accepting an invitation so an old token cannot reopen access to an account after it expires."),
                &[if missing_summary {
                    "Repair summary unavailable. See the log. Expired invites still work. The invitation handler skips the expiration date."
                } else {
                    "Expired invites still work. The invitation handler never tests the expiration date before granting access."
                }],
                true,
            ),
        )?;
        fs::copy(
            f.scratch.path().join("done"),
            f.scratch.path().join("validation-verdict"),
        )?;
        f.add("Present both lens blockers")?;
        let mut runner = Running(f.process().args(["run"]).spawn()?);
        wait_for(&f, "validation-started")?;
        let current_task = f.ok(&["current"])?;
        let attempt = current_task["attempts"][0]["id"].clone();
        if missing_summary {
            f.ok(&["pause"])?;
            assert!(runner.0.wait()?.success());
            fs::remove_file(f.scratch.path().join("validation-started"))?;
            runner = Running(f.process().args(["run"]).spawn()?);
            wait_for(&f, "validation-started")?;
            assert_eq!(f.ok(&["current"])?["attempts"][0]["id"], attempt);
        }
        let label = if missing_summary {
            "BLOCKING LENSES WITH ONE SUMMARY MISSING"
        } else {
            "TWO BLOCKING LENSES"
        };
        let shows_blockers = |screen: &str| {
            workflow_text(screen).is_some_and(|text| {
                text.contains("Review found 2 blockers · awaiting validation")
                    && text.contains("Concurrent retries overwrite data.")
                    && text.contains("Expired invites still work.")
                    && !text.contains("Repair summary unavailable")
            })
        };
        terminals(&f, |t, mouse, _| {
            let closed = t.screen(label, shows_blockers)?;
            support::record(label, mouse, &closed);
            press(t, mouse, "o Log", "o")?;
            let open = t.screen("log open while validation waits", |s| s.contains("╭ Log ·"))?;
            assert!(shows_blockers(&open), "{open}");
            support::record(&format!("{label} WITH LOG OPEN"), mouse, &open);
            Ok(())
        })?;
        release(&f, "release-validation")?;
        assert!(runner.0.wait()?.success());
        let mut calls = "execution\nreview\nreview\nvalidation\n".to_owned();
        if missing_summary {
            calls.push_str("validation\n");
        }
        assert_eq!(fs::read_to_string(f.scratch.path().join("calls"))?, calls);
        f.no_scratch()?;
    }
    Ok(())
}
