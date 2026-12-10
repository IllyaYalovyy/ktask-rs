use crate::support::{self, Result, Terminal};
use std::{path::Path, process::Command};

const DEV: &str = env!("CARGO_BIN_EXE_ktask-dev");

#[test]
fn planner_subtasks_need_approval_only_by_policy() -> Result {
    let mut t = open()?;
    configure(&mut t, "\t\t\t ", "Planner approval: Review required")?;
    // Breakdown replaces pending work, so the failed current is stopped first.
    key(&mut t, "s\r", " : ○ #1 ")?;
    key(&mut t, "b\r", " : ! #241 ")?;
    key(&mut t, "v", "approved by Human")?;
    key(&mut t, "j", "› #242 ")?;
    key(&mut t, "nDiscard duplicate\r", "revision 1 rejected")?;
    current(&mut t, "1", " : ○ #241 ")?;
    click(&mut t, "r Run", " : ▶ #241 ")?;
    quit(&mut t)
}

#[test]
fn automatic_queue_stops_for_human_work_and_goes_on_past_a_question() -> Result {
    let mut t = open()?;
    // Waits: #1 succeeds after a provider wait, #2 is Human work, #3 asks a question.
    dataset(&mut t, "    ", "< Waits >")?;
    configure(&mut t, "\t\x01100", "Simulation step delay: 100 ms")?;
    key(&mut t, "aFollow-up\tGoal\tCheck\x13", "saved")?;
    current(&mut t, "1", " : ○ #1 ")?;
    key(&mut t, "r", " : ▶ #1 ")?;
    t.screen("human blocks automatic queue", |s| {
        s.contains(" : ! #2 ")
            && s.contains("│Your task")
            && s.contains("│Why: This task is assigned to you")
            && s.contains("[D Mark done]")
    })?;
    // Marking Human work done does not start the next task; Run does.
    key(&mut t, "D\r", " : ○ #3 ")?;
    key(&mut t, "r", " : ▶ #3 ")?;
    // The follow-up runs while #3 asks, and is gone from the queue when Current returns to it.
    t.screen("queue goes on past the question", |s| {
        s.contains(" : ! #3 ") && s.contains("#3 asks you:")
    })?;
    key(&mut t, "wTSV\r", "Reply recorded")?;
    t.screen("queue continues after the reply", |s| {
        s.contains("Queue complete.")
    })?;
    key(&mut t, "3", "History · 4 shown")?;
    quit(&mut t)
}

fn key(t: &mut Terminal, keys: &str, text: &str) -> Result<String> {
    t.send(keys)?;
    t.screen(text, |s| s.contains(text))
}
fn click(t: &mut Terminal, label: &str, text: &str) -> Result<String> {
    t.click_action(label)?;
    t.screen(text, |s| s.contains(text))
}
/// Waits for the Current view itself: the status header shows on every view.
fn current(t: &mut Terminal, keys: &str, header: &str) -> Result<String> {
    t.send(keys)?;
    t.screen(header, |s| {
        s.contains(header) && s.contains("╭ Task brief ")
    })
}
/// Applies demo configuration fields, checks Config shows `applied`, and returns to Current.
fn configure(t: &mut Terminal, fields: &str, applied: &str) -> Result {
    t.send(&format!("9e{fields}\r"))?;
    t.screen(applied, |s| s.contains(applied) && !s.contains("[Apply]"))?;
    current(t, "1", "#1 ")?;
    Ok(())
}
/// Whether the text field under `label` shows the cursor.
fn focused(s: &str, label: &str) -> bool {
    let mut lines = s.lines().skip_while(|line| !line.contains(label)).skip(1);
    lines.next().is_some_and(|line| line.contains('▏'))
}
fn open() -> Result<Terminal> {
    let t = Terminal::open(70, 22)?;
    t.screen("startup", |s| s.contains(" : ✗ #1 "))?;
    Ok(t)
}
fn quit(t: &mut Terminal) -> Result {
    t.send("\x03")?;
    t.finish()
}
fn dataset(t: &mut Terminal, spaces: &str, choice: &str) -> Result {
    key(t, "9e\t\t", "Changing Demo dataset")?;
    key(t, spaces, choice)?;
    key(t, "\r", "Reset mock workspace?")?;
    t.send("\r")?;
    t.screen("dataset reset", |s| {
        !s.contains("Reset mock workspace?") && !s.contains("[Apply]")
    })?;
    current(t, "1", "#1 ")?;
    Ok(())
}

#[test]
fn model_form_all_fields_mouse_keyboard_validation_and_attempt_snapshot() -> Result {
    let mut t = open()?;
    crate::support::record(
        "MODELS",
        true,
        &click(&mut t, "c Models", "Execution model")?,
    );
    // Space cycles medium → high → xhigh → max → none.
    key(&mut t, "\x01worker-v2\t    ", "< none >")?;
    // Only the executor's model is a task's own: every field fits and the next one is the limits.
    let form = t.screen("no oversight model fields", |s| {
        s.contains("Stage time limit")
    })?;
    assert!(
        !form.contains("Review model") && !form.contains("Validation model"),
        "{form}"
    );
    t.send("\t")?;
    key(&mut t, "\x010\r", "Limits must be positive")?;
    // Both time limits are off until chosen; switching on picks 6 h and 30 min.
    t.send("\x014\t")?;
    t.screen("limit corrected", |s| {
        !s.contains("Limits must be positive")
    })?;
    key(&mut t, " ", "< 6 h >")?;
    let limits = key(&mut t, "\t ", "< 30 min >")?;
    crate::support::record("MODEL LIMITS", true, &limits);
    click(&mut t, "Apply", "new approved revision")?;
    key(&mut t, "\r\x1b[F", "Attempt inputs: revision 1")?;
    t.screen("old snapshot retained", |s| {
        s.contains("Execution: economy / medium")
            && ["Review: ", "Validation: ", "Remediation: "]
                .iter()
                .all(|role| !s.contains(role))
    })?;
    t.send("\x1b")?;
    t.screen("attempt details closed", |s| {
        !s.contains("Task details / attempts") && s.contains("╭ Workflow ")
    })?;
    let saved = key(&mut t, "c", "Execution model")?;
    assert!(saved.contains("worker-v2"), "{saved}");
    key(&mut t, "\x01discard-this", "discard-this")?;
    click(&mut t, "Cancel", "╭ Workflow ")?;
    let after_cancel = key(&mut t, "c", "Execution model")?;
    assert!(after_cancel.contains("worker-v2"), "{after_cancel}");
    key(&mut t, "\x1b", "╭ Workflow ")?;
    key(&mut t, "2E\r", "Exported to /demo/export.tsv")?;
    key(&mut t, "o\x01/demo/export.tsv\r\r", "Imported 120 tasks")?;
    key(&mut t, "c", "worker-v2")?;
    t.screen("effort roundtrip", |s| s.contains("< none >"))?;
    t.screen("limits roundtrip", |s| {
        s.contains("< 6 h >") && s.contains("< 30 min >")
    })?;
    quit(&mut t)
}

#[test]
fn approval_and_rejection_use_normal_tasks_without_losing_ready_revision() -> Result {
    let mut t = open()?;
    dataset(&mut t, "     ", "< Approvals >")?;
    let new = t.screen("draft is current", |s| {
        s.contains(" : ! #1 ") && s.contains("│Draft ")
    })?;
    crate::support::record("DRAFT", false, &new);
    key(&mut t, "r", "Approve a revision first")?;
    click(&mut t, "v Approve", "approved by Human")?;
    key(&mut t, "r", " : ▶ #1 ")?;
    t.screen("failure", |s| s.contains(" : ✗ #1 "))?;
    quit(&mut t)?;

    // A newer draft over a ready revision: rejecting it keeps the ready inputs.
    let scratch = support::sandbox()?;
    let root = scratch.path();
    ktask(
        root,
        &[
            "add",
            "--title",
            "Ready inputs",
            "--goal",
            "Goal",
            "--criterion",
            "Check",
        ],
    )?;
    ktask(
        root,
        &["edit", "1", "--title", "First draft", "--approval", "draft"],
    )?;
    let mut t = Terminal::open_real(DEV, root, 70, 22)?;
    t.screen("draft over ready", |s| {
        s.contains(" : ! #1 ") && s.contains("Ready inputs")
    })?;
    crate::support::record(
        "REJECT REVISION",
        true,
        &click(&mut t, "n Reject", "╭ Reject revision 2")?,
    );
    key(&mut t, "\r", "A reason is required")?;
    t.send("Keep the ready inputs\r")?;
    t.screen("ready inputs kept", |s| {
        s.contains(" : ! #1 Ready inputs")
            && s.contains("│Run blocked")
            && !s.contains("╭ Reject revision 2")
            && !s.contains("First draft")
    })?;
    ktask(
        root,
        &[
            "edit",
            "1",
            "--title",
            "Second draft",
            "--approval",
            "draft",
        ],
    )?;
    t.screen("external draft", |s| s.contains(" : ! #1 "))?;
    t.send("v")?;
    t.screen("approved with missing setup", |s| {
        s.contains(" : ! #1 Second draft") && s.contains("│Run blocked")
    })?;
    quit(&mut t)?;
    let shown = ktask(root, &["show", "1"])?;
    let revisions: Vec<_> = shown["data"]["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["lifecycle"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(revisions, ["ready", "rejected", "ready"]);
    assert_eq!(shown["data"]["title"], "Second draft");
    Ok(())
}

#[test]
fn mark_done_preserves_failed_attempt_evidence_with_mouse_and_keyboard() -> Result {
    for mouse in [false, true] {
        let mut t = open()?;
        let form = if mouse {
            click(&mut t, "D Mark done", "Mark done #1 Recover a failed check")?
        } else {
            key(&mut t, "D", "Mark done #1 Recover a failed check")?
        };
        assert!(focused(&form, "Reason (optional)"), "{form}");
        if mouse {
            crate::support::record("MARK DONE FORM", mouse, &form);
        }
        key(&mut t, "Accepted with evidence", "Accepted with evidence")?;
        if mouse {
            click(
                &mut t,
                "Apply",
                "#1 done · Marked done: Accepted with evidence",
            )?;
        } else {
            key(
                &mut t,
                "\r",
                "#1 done · Marked done: Accepted with evidence",
            )?;
        }
        t.screen("next current", |s| s.contains(" : ! #2 "))?;
        key(&mut t, "3/#1 \r", "› #1 ")?;
        let overview = key(&mut t, "\r", "Outcome: Done (simulated)")?;
        assert!(
            overview.contains("Marked done: Accepted with evidence"),
            "{overview}"
        );
        assert!(overview.contains("Attempt 1 / 1 · Failed"), "{overview}");
        let details = if mouse {
            click(&mut t, "Output", "PASS  queue fixture 01")?
        } else {
            key(&mut t, "o", "PASS  queue fixture 01")?
        };
        assert!(details.contains("Done · AI"), "{details}");
        assert!(details.contains("Failed: final row omitted"), "{details}");
        let resolution = key(&mut t, "\x1b[F", "Accepted with evidence")?;
        if mouse {
            crate::support::record("DONE HISTORY", mouse, &details);
            crate::support::record("DONE HISTORY RESOLUTION", mouse, &resolution);
        }
        quit(&mut t)?;
    }
    Ok(())
}

#[test]
fn insertion_before_stopped_current_cleanup_failure_and_running_guard() -> Result {
    let mut t = open()?;
    // Slow execution gives time to inspect running and paused insertion boundaries.
    configure(
        &mut t,
        "\t\x012000\t\t\t ",
        "Simulation step delay: 2000 ms",
    )?;
    key(&mut t, "2iRepair first\tGoal\tCheck\t\t1\r", " : ○ #241 ")?;
    key(&mut t, "1r", "Cleanup blocked")?;
    crate::support::record(
        "CLEANUP BLOCKED",
        false,
        &t.screen("blocked start", |s| s.contains("│Pending"))?,
    );
    key(&mut t, "r", " : ▶ #241 ")?;
    key(
        &mut t,
        "2iCannot precede\tGoal\tCheck\t\t241\r",
        "Cannot insert before running",
    )?;
    key(&mut t, "\x1b", "Queue · 121 shown")?;
    t.send("1p")?;
    t.screen("paused #241", |s| {
        s.contains(" : ‖ #241 ") && support::paused(s)
    })?;
    key(&mut t, "o", "Log · following")?;
    key(&mut t, "o", "╭ Activity ")?;
    key(&mut t, "o", "Log · following")?;
    key(
        &mut t,
        "2iCan precede paused\tGoal\tCheck\t\t241\r",
        " : ○ #242 ",
    )?;
    key(&mut t, "1l", "Project events")?;
    crate::support::record(
        "HANDOFF EVENTS",
        false,
        &t.screen("preservation and cleanup", |s| {
            s.contains("checkpointed") && s.contains("cleaned")
        })?,
    );
    t.send("\x1b")?;
    t.screen("events closed", |s| !s.contains("Project events"))?;
    key(&mut t, "D", "Mark done #242")?;
    key(&mut t, "\r", " : ‖ #241 ")?;
    let returned = t.screen("replaced Current log stays closed", |s| {
        s.contains(" : ‖ #241 ")
            && support::paused(s)
            && s.contains("[o Log]")
            && !s.contains("╭ Log ·")
    })?;
    crate::support::record("RETURN TO PAUSED TASK", false, &returned);
    quit(&mut t)
}

#[test]
fn timed_wait_keeps_attempt_session_and_active_time() -> Result {
    let mut t = open()?;
    dataset(&mut t, "    ", "< Waits >")?;
    key(&mut t, "r", " : ▶ #1 ")?;
    // A provider wait stays Running: the supervisor resumes it by itself.
    crate::support::record(
        "RATE WAIT",
        false,
        &t.screen("rate wait", |s| {
            s.contains(" : ◷ #1 ") && s.contains("resumes in")
        })?,
    );
    t.screen("same attempt resumes", |s| {
        s.contains(" : ▶ #1 ") && s.contains("attempt 1") && !s.contains("resumes in")
    })?;
    t.send("p")?;
    t.screen("paused #1", |s| {
        s.contains(" : ‖ #1 ") && support::paused(s)
    })?;
    // Each simulated step adds 0.4 s of execution time; the 3 s wait must add none.
    let stats = key(&mut t, "S", "Elapsed execution")?;
    let value = |label: &str| -> Result<f64> {
        let line = stats
            .lines()
            .find(|l| l.contains(label))
            .ok_or(label.to_owned())?;
        let rest = &line[line.find(label).unwrap() + label.len()..];
        let number: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        Ok(number.parse()?)
    };
    let (steps, elapsed) = (value("Execution steps: ")?, value("Elapsed execution: ")?);
    crate::support::record("WAIT NOT CHARGED", false, &stats);
    assert!(
        (elapsed - steps * 0.4).abs() < 0.05,
        "wait time was charged:\n{stats}"
    );
    t.send("\x1b")?;
    t.screen("statistics closed", |s| !s.contains("Scope:"))?;
    t.click_action("Enter Details")?;
    t.screen("same session retained", |s| {
        s.contains("Attempt 1 / 1") && s.contains("session 1")
    })?;
    quit(&mut t)
}

#[test]
fn demo_revision_decision_shows_numbered_criteria() -> Result {
    for (cols, rows, mouse) in [
        (70, 22, false),
        (70, 22, true),
        (120, 34, false),
        (120, 34, true),
    ] {
        let mut t = Terminal::open(cols, rows)?;
        t.screen("demo startup", |s| s.contains(" : ✗ #1 "))?;
        dataset(&mut t, "     ", "< Approvals >")?;
        let screen = if mouse {
            click(&mut t, "n Reject", "1. All 240 tasks are reachable.")?
        } else {
            key(&mut t, "n", "1. All 240 tasks are reachable.")?
        };
        assert!(
            screen.contains("Proposed revision 1 · Review planned work"),
            "{screen}"
        );
        assert!(
            screen.contains("Goal: Include every task on the final queue page."),
            "{screen}"
        );
        crate::support::record("DEMO REVISION REJECTION", mouse, &screen);
        quit(&mut t)?;
    }
    Ok(())
}

#[test]
fn new_task_rejection_mouse_and_configuration_choice() -> Result {
    let mut t = open()?;
    dataset(&mut t, "     ", "< Approvals >")?;
    click(&mut t, "n Reject", "╭ Reject revision 1")?;
    key(&mut t, "Not needed", "Not needed")?;
    click(&mut t, "Reject revision 1", " : ! #2 ")?;
    key(&mut t, "9e", "Planner approval")?;
    crate::support::record(
        "CONFIG BEFORE CHOICE",
        true,
        &t.screen("first page", |s| s.contains("Cleanup simulation"))?,
    );
    click(&mut t, "Same-task retry", "< Clean after checkpoint >")?;
    crate::support::record(
        "CONFIG AFTER CHOICE",
        true,
        &t.screen("second page", |s| {
            s.contains("Keep useful work") || s.contains("Clean after checkpoint")
        })?,
    );
    click(&mut t, "Apply", "Configuration applied")?;
    quit(&mut t)
}

#[test]
fn review_all_views_at_minimum_size() -> Result {
    let mut t = open()?;
    // Current comes last: the test starts there, so clicking it first would show nothing new.
    for (tab, marker) in [
        ("2 Queue", "Queue · 120 shown"),
        ("3 History", "History · 120 shown"),
        ("9 Config", "Planner approval:"),
        ("1 Current", "╭ Workflow "),
    ] {
        let screen = click(&mut t, tab, marker)?;
        assert!(
            screen.contains("[? Help]") || screen.contains("[F8 More]"),
            "{screen}"
        );
        crate::support::record(&format!("VIEW {tab}"), true, &screen);
        if tab == "9 Config" {
            let about = click(&mut t, "h About", "A visual workspace")?;
            crate::support::record("ABOUT FROM CONFIG", true, &about);
            click(&mut t, "Close", marker)?;
        }
    }
    quit(&mut t)
}

/// The CLI on the project at `root`, as the owner; returns its JSON reply.
fn ktask(root: &Path, args: &[&str]) -> Result<serde_json::Value> {
    let output = Command::new(DEV)
        .env_clear()
        .env("HOME", root)
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("TMPDIR", root)
        .current_dir(root)
        .arg("--json")
        .args(args)
        .output()?;
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}
