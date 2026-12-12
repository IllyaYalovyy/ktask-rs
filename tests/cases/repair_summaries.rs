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
        ("tests-reason", format!("Repair summary: {TESTS}")),
        ("screens-reason", format!("Repair summary: {SCREENS}")),
        (
            "retry-reason",
            "Repair summary: A fresh worker replaced the original explanation.".into(),
        ),
        (
            "review-verdict",
            reply(
                "Detailed review",
                Some(REVIEW),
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
    suite '"name":"smoke","status":"passed","passed":8,"failed":0,"skipped":0'
    suite '"name":"totals","status":"failed","passed":3,"failed":2,"skipped":0,"diagnostics":["demo::adds on empty input","demo::totals on empty input"]'
    suite '"suites":["smoke","totals"]'
    exit 2;;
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
            && !s.contains("smoke")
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
                &["Expired invites still work. The invitation handler never tests the expiration date before granting access."],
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
