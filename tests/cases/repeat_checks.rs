use super::{BIN, Fixture, Result, Running, Terminal, fs, press, support};
use serde_json::Value;

#[test]
fn repeat_checks_execute_each_suite_even_after_an_unchanged_repair() -> Result {
    let f = Fixture::new()?;
    f.keep_evidence_packets()?;
    f.provider("reuse-unchanged")?;
    f.ok(&["init", "--check-before-task", "on"])?;
    f.ok(&[
        "check-set",
        "build",
        "--command",
        "echo build >> \"$HOME/order\"; echo build transcript",
    ])?;
    f.ok(&[
        "check-set",
        "second",
        "--command",
        "echo second >> \"$HOME/order\"; echo second transcript",
    ])?;
    f.ok(&[
        "add",
        "--title",
        "Repeat the suite",
        "--goal",
        "Keep the verified implementation",
        "--criterion",
        "Three independent suite passes",
        "--check-runs",
        "3",
    ])?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    // One baseline pair and two fresh series, even though the repair leaves the tree alone.
    assert_eq!(
        fs::read_to_string(f.scratch.path().join("order"))?,
        "build\nsecond\n".repeat(7)
    );
    let steps: Vec<Value> = f
        .packet_text("validation", "steps.jsonl")?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?;
    let repeats: Vec<_> = steps
        .iter()
        .filter(|step| !step["repeat_check_run"].is_null())
        .collect();
    assert_eq!(repeats.len(), 12);
    let base = &repeats[0]["source_tree"];
    let archive = f.scratch.path().join("state/ktask-dev");
    for (index, step) in repeats.iter().enumerate() {
        assert_eq!(step["repeat_check_run"], ((index / 2) % 3) + 1);
        assert_eq!(step["source_tree"], *base);
        assert_eq!(step["exit_code"], 0);
        assert_eq!(step["state"], "succeeded");
        assert!(step["reused_from_step"].is_null());
        let path = step["transcript_artifact"].as_str().unwrap();
        let name = step["check"].as_str().unwrap();
        assert_eq!(
            fs::read_to_string(archive.join(path))?,
            format!("{name} transcript\n")
        );
    }
    assert_ne!(
        repeats[0]["repeat_check_after_step"],
        repeats[6]["repeat_check_after_step"]
    );
    let workflow = f.packet_text("validation", "workflow.txt")?;
    assert!(workflow.contains("Fresh full-suite run 3 of 3"));
    assert!(workflow.contains(repeats[6]["transcript_artifact"].as_str().unwrap()));
    f.no_scratch()
}

#[test]
fn worktree_change_reports_share_the_same_details() -> Result {
    for (runs, check, when) in [
        ("1", "source stability", "during supervisor checks"),
        (
            "1",
            "second",
            "after an earlier check, before the next check launched",
        ),
        ("2", "build", "during repeat verification"),
    ] {
        let f = Fixture::new()?;
        f.ok(&[
            "check-set",
            "build",
            "--command",
            r#"set -e
if [ ! -f "$HOME/expected-tree" ]; then
    export GIT_INDEX_FILE="$TMPDIR/verification-index"
    git add -A
    git write-tree > "$HOME/expected-tree"
    printf 'changed during verification\n' > README.md
fi"#,
        ])?;
        if check == "second" {
            f.ok(&["check-set", "second", "--command", "true"])?;
        }
        f.add("Reject a check that changes the worktree")?;
        f.ok(&["edit", "1", "--check-runs", runs])?;
        f.ok(&["run"])?;
        f.state("succeeded")?;

        let task = f.ok(&["show", "1"])?;
        let rounds = task["attempts"][0]["repair_rounds"].as_array().unwrap();
        assert_eq!(rounds.len(), 1, "{task}");
        assert_eq!(rounds[0]["check"], check);
        let expected = fs::read_to_string(f.scratch.path().join("expected-tree"))?;
        let observed = f.git(&["rev-parse", "HEAD^{tree}"])?;
        assert_ne!(expected.trim(), observed.trim());
        let report = format!(
            "Worktree changed {when}. Check {check} cannot verify a stable source state. Expected tree {}; observed tree {}; differing paths: M README.md. Make verification read-only with respect to project source.",
            expected.trim(),
            observed.trim(),
        );
        let prompt = fs::read_to_string(f.scratch.path().join("prompt-repair-worker"))?;
        assert!(prompt.lines().any(|line| line == report), "{prompt}");
        f.no_scratch()?;
    }
    Ok(())
}

#[test]
fn repeat_checks_resume_on_the_same_tree_and_restart_on_a_changed_tree() -> Result {
    for edit_tree in [false, true] {
        let f = Fixture::new()?;
        let order = f.scratch.path().join("order");
        f.ok(&[
            "check-set",
            "build",
            "--command",
            r#"
echo build >> "$HOME/order"
if [ "$(grep -c '^build$' "$HOME/order")" = 2 ]; then
    touch "$HOME/second-run-started"
    while [ ! -f "$HOME/release-check" ]; do sleep 0.05; done
fi
echo build transcript
"#,
        ])?;
        f.ok(&[
            "check-set",
            "second",
            "--command",
            "echo second >> \"$HOME/order\"; echo second transcript",
        ])?;
        f.add("Resume repeat checks")?;
        f.ok(&["edit", "1", "--check-runs", "2"])?;
        let mut runner = Running(f.process().args(["run"]).spawn()?);
        support::eventually("the second suite run began", || {
            Ok(f.scratch
                .path()
                .join("second-run-started")
                .is_file()
                .then_some(()))
        })?;
        f.ok(&["pause"])?;
        assert!(runner.0.wait()?.success());
        f.state("paused")?;
        f.shutdown()?;
        if edit_tree {
            fs::write(f.root.join("README.md"), "Edited during pause\n")?;
        }
        fs::write(f.scratch.path().join("release-check"), "")?;
        f.ok(&["resume"])?;
        f.state("succeeded")?;
        let expected = if edit_tree {
            "build\nsecond\nbuild\nbuild\nsecond\nbuild\nsecond\n"
        } else {
            "build\nsecond\nbuild\nbuild\nsecond\n"
        };
        assert_eq!(fs::read_to_string(order)?, expected);
        let db = f.db()?;
        let (attempts, interrupted) = db.connection().query_row(
            "SELECT (SELECT count(*) FROM attempts),
                    (SELECT count(*) FROM attempt_steps WHERE role='check' AND state='interrupted')",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        assert_eq!((attempts, interrupted), (1, 1));
        f.no_scratch()?;
    }
    Ok(())
}

#[test]
fn repeat_checks_restart_the_streak_after_a_failed_execution() -> Result {
    restart_failed_streak(false)?;
    restart_failed_streak(true)
}

fn restart_failed_streak(remediator_accepts: bool) -> Result {
    let f = Fixture::new()?;
    if remediator_accepts {
        fs::write(f.scratch.path().join("worker-not-caused"), "")?;
        fs::write(f.scratch.path().join("remediator-accepts"), "")?;
    }
    f.ok(&[
        "check-set",
        "build",
        "--command",
        r#"
echo run >> "$HOME/order"
n=$(wc -l < "$HOME/order")
if [ "$n" = 2 ] || { [ "$n" = 4 ] && [ -f "$HOME/remediator-turns" ]; }; then
    echo 'transient check failure'
    exit 7
fi
echo 'passed'
"#,
    ])?;
    f.add("Require consecutive passes")?;
    f.ok(&["edit", "1", "--check-runs", "3"])?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    let db = f.db()?;
    let checks: Vec<(i64, i64, String)> = db
        .connection()
        .prepare(
            "SELECT repeat_check_run,exit_code,source_tree FROM attempt_steps
         WHERE role='check' AND reused_from_step_id IS NULL ORDER BY id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let results: Vec<_> = checks.iter().map(|(run, exit, _)| (*run, *exit)).collect();
    let expected: &[(i64, i64)] = if remediator_accepts {
        &[(1, 0), (2, 7), (1, 0), (2, 7), (1, 0), (2, 0), (3, 0)]
    } else {
        &[(1, 0), (2, 7), (1, 0), (2, 0), (3, 0)]
    };
    assert_eq!(results, expected);
    assert!(checks.iter().all(|(_, _, tree)| tree == &checks[0].2));
    let remediations = db.connection().query_row(
        "SELECT count(*) FROM attempt_steps WHERE role='remediation'",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    assert_eq!(remediations, if remediator_accepts { 2 } else { 0 });
    if remediator_accepts {
        let escalation: String = db.connection().query_row(
            "SELECT content FROM attempt_output WHERE stream='system'
             AND content LIKE '% · the remediator takes over' ORDER BY sequence DESC LIMIT 1",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            escalation,
            "The accepted work did not pass the repeat checks · the remediator takes over"
        );
    }
    f.no_scratch()
}

#[test]
fn repeat_checks_round_trip_task_definitions() -> Result {
    let f = Fixture::new()?;
    f.add("An ordinary task")?;
    let path = f.scratch.path().join("tasks.tsv");
    let path_str = path.to_str().unwrap();
    f.ok(&["export", path_str])?;
    assert!(fs::read_to_string(&path)?.starts_with("ktask-tasks-v4\n"));
    f.ok(&["import", path_str])?;
    assert_eq!(f.ok(&["show", "2"])?["definition"]["check_runs"], 1);
    f.ok(&["edit", "1", "--check-runs", "3"])?;
    f.ok(&["export", path_str, "--overwrite"])?;
    assert!(fs::read_to_string(&path)?.starts_with("ktask-tasks-v5\n"));
    f.ok(&["import", path_str])?;
    assert_eq!(f.ok(&["show", "3"])?["definition"]["check_runs"], 3);
    assert_eq!(f.ok(&["show", "4"])?["definition"]["check_runs"], 1);
    let zero = f
        .process()
        .args(["edit", "4", "--check-runs", "0"])
        .output()?;
    assert_eq!(zero.status.code(), Some(2));
    let unchecked = f
        .process()
        .args(["edit", "4", "--kind", "human", "--check-runs", "2"])
        .output()?;
    assert!(!unchecked.status.success());
    assert!(
        String::from_utf8_lossy(&unchecked.stderr)
            .contains("Repeat checks require a work category with project checks enabled")
    );
    assert_eq!(f.ok(&["show", "4"])?["definition"]["check_runs"], 1);
    Ok(())
}

#[test]
fn repeat_checks_settings_in_real_terminal() -> Result {
    for (cols, rows) in [(120, 35), (70, 22)] {
        for mouse in [false, true] {
            let f = Fixture::new()?;
            f.add("Repeat verification")?;
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("ready", |s| s.contains("r Run"))?;
            press(&mut terminal, mouse, "c Models", "c")?;
            terminal.screen("models and limits", |s| {
                s.contains("Task models and limits")
            })?;
            if mouse {
                for _ in 0..12 {
                    if terminal.current_screen().contains("Full-suite check runs") {
                        break;
                    }
                    terminal.click("Fields +")?;
                }
                terminal.screen("repeat check count visible", |s| {
                    s.contains("Full-suite check runs")
                })?;
                terminal.click_after("Full-suite check runs", "1")?;
            } else {
                terminal.send(&"\t".repeat(6))?;
            }
            terminal.send("\x013")?;
            let changed = terminal.screen("new repeat check count", |s| {
                s.lines()
                    .skip_while(|line| !line.contains("Full-suite check runs"))
                    .nth(1)
                    .is_some_and(|line| line.contains("3▏"))
            })?;
            support::record("REPEAT CHECK COUNT", mouse, &changed);
            press(&mut terminal, mouse, "Apply", "\x13")?;
            terminal.screen("repeat check count saved", |s| {
                !s.contains("Task models and limits")
            })?;
            assert_eq!(f.ok(&["show", "1"])?["definition"]["check_runs"], 3);
            f.ok(&["edit", "1", "--check-runs", "1", "--approval", "draft"])?;
            terminal.screen("draft ready to inspect", |s| {
                s.contains("Pending revision 3")
            })?;
            press(&mut terminal, mouse, "n Reject", "n")?;
            let approval =
                terminal.screen("revision preview", |s| s.contains("Reject revision 3"))?;
            let changed_count = |s: &str| s.contains("Full-suite check runs: 3 → 1");
            if !changed_count(&approval) {
                if mouse {
                    terminal.click("Down")?;
                } else {
                    terminal.send("\x1b[6~")?;
                }
            }
            let approval = terminal.screen("proposed run count change", changed_count)?;
            support::record("PROPOSED CHECK COUNT", mouse, &approval);
            press(&mut terminal, mouse, "Cancel", "\x1b")?;
            terminal.screen("preview closed", |s| !s.contains("Reject revision 3"))?;
            press(&mut terminal, mouse, "v Approve", "v")?;
            terminal.screen("approved", |s| s.contains("#1 revision 3 approved"))?;
            assert_eq!(f.ok(&["show", "1"])?["definition"]["check_runs"], 1);
            terminal.send("q")?;
            terminal.finish()?;
        }
    }
    Ok(())
}
