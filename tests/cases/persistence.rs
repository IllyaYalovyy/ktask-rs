use crate::support::{self, Result, Terminal, copy, copy_key, drag, location, mouse_copy};
use ktask_rs_mk3::{
    application::{
        Actor, ActorKind, Definition, EvidenceCursor, EvidenceSearch, Kind, ModelConfig, Service,
        VersionedTask, prompt::TemplateHash, transfer,
    },
    storage::{Database, Error},
};
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn a_question_lets_a_large_queue_go_on_and_the_reply_makes_the_task_ready() -> Result {
    use ktask_rs_mk3::application::dependency::Requirement;
    let fixture = super::runner::Fixture::new()?;
    let root = fixture.scratch.path();
    let mut service = Service::find(fixture.db()?, &fixture.root)?.ok_or("fixture project")?;
    let tasks: Vec<_> = (1..=220)
        .map(|n| {
            let mut task = definition(&format!("Dependency fixture {n}"));
            task.executor = Some(ModelConfig {
                provider: "codex".into(),
                model: "execution".into(),
                effort: None,
            });
            task
        })
        .collect();
    let ids = service.create(&tasks, None, true)?;
    for id in &ids[..110] {
        service.mark_done(
            VersionedTask {
                id: *id,
                version: 1,
            },
            "fixture history",
        )?;
    }
    let requirement = Requirement {
        kind: "executable".into(),
        item: "fixture-rg".into(),
        version: Some("14.1.1".into()),
        version_bound: Default::default(),
        version_reason: Some("The baseline requires rg 14.1.1 search behavior".into()),
        scope: "project".into(),
        stage: "baseline".into(),
        reproduction: "rg: command not found".into(),
    };
    service.declare_requirement(
        VersionedTask {
            id: ids[110],
            version: 1,
        },
        &requirement,
    )?;
    drop(service);
    fixture.planner()?;
    fixture.ok(&["stop-after", "112"])?;
    fixture.ok(&["run"])?;
    fixture.question(111)?;
    assert_eq!(fixture.ok(&["show", "112"])?["state"], "done");
    let asked = fixture.scratch.snapshot()?;
    for mouse in [false, true] {
        asked.restore()?;
        let go = |t: &mut Terminal, label: &str, key: &str| -> Result {
            if mouse {
                t.click(label)?;
            } else {
                t.send(key)?;
            }
            Ok(())
        };
        let mut t = terminal_at(root, 100, 28)?;
        let current = t.screen("the queue is past the question", |s| {
            s.contains(" : ! #113 ") && s.contains("#111 asks you:") && s.contains("[w Reply]")
        })?;
        crate::support::record("QUESTION CURRENT", mouse, &current);
        go(&mut t, "2 Queue", "2")?;
        let queue = t.screen("the asking task keeps its place", |s| {
            s.contains("Queue · 109 shown") && row_shows(s, "Dependency fixture 111", "Draft")
        })?;
        crate::support::record("QUESTION QUEUE", mouse, &queue);
        go(&mut t, "3 History", "3")?;
        let history = t.screen("question history", |s| {
            s.contains("History ·") && s.contains("Dependency fixture 112")
        })?;
        crate::support::record("QUESTION HISTORY", mouse, &history);
        go(&mut t, "1 Current", "1")?;
        t.screen("back on Current", |s| s.contains("[w Reply]"))?;
        if mouse {
            t.click_action("w Reply")?;
        } else {
            t.send("w")?;
        }
        t.screen("reply form", |s| s.contains("[Send]"))?;
        t.send("Installed")?;
        go(&mut t, "[Send]", "\x13")?;
        t.screen("replied", |s| {
            s.contains("· owner ·") && s.contains("Installed")
        })?;
        t.send("\x1b")?;
        // The stopped queue stays stopped; the revised task is simply ready to run.
        let ready = t.screen("the task is ready again", |s| {
            !s.contains("· Discussion")
                && s.contains(" : ○ #111 ")
                && !s.contains("asks you")
                && s.contains("[r Run]")
        })?;
        crate::support::record("QUESTION ANSWERED", mouse, &ready);
        t.send("q")?;
        t.finish()?;
    }
    Ok(())
}

#[path = "retention_remediation.rs"]
mod retention_remediation;

fn definition(title: &str) -> Definition {
    Definition {
        title: title.into(),
        goal: "Persist a real task".into(),
        criteria: vec!["Survives restart".into()],
        kind: Kind::Ai,
        category: None,
        lenses: None,
        executor: None,
        attempt_limit: Some(3),
        timeout_ms: Some(600_000),
        stage_timeout_ms: None,
        check_runs: 1,
    }
}
/// The project lives beside, not around, the instance's state and the fixtures' records, as
/// a real checkout does. Read-only judges cannot write into it.
fn project(root: &Path) -> PathBuf {
    let project = root.join("project");
    fs::create_dir_all(&project).expect("project directory");
    project
}
fn service(root: &Path) -> Result<Service> {
    Ok(Service::open(
        Database::open_in(&root.join("state/ktask-dev"))?,
        &project(root),
        None,
    )?)
}
/// Each word of a rendered row with the terminal column it starts at.
fn words_at(row: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut start = None;
    for (column, (at, ch)) in row.char_indices().enumerate() {
        match (ch.is_whitespace(), start) {
            (false, None) => start = Some((column, at)),
            (true, Some((first, from))) => {
                words.push((first, &row[from..at]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some((first, from)) = start {
        words.push((first, &row[from..]));
    }
    words
}
fn target(service: &mut Service, id: i64) -> Result<VersionedTask> {
    let snapshot = service.snapshot()?;
    let task = snapshot
        .queue
        .iter()
        .chain(&snapshot.history)
        .find(|t| t.id == id)
        .unwrap();
    Ok(VersionedTask {
        id,
        version: task.version,
    })
}
fn terminal(root: &Path) -> Result<Terminal> {
    terminal_at(root, 70, 22)
}
fn terminal_at(root: &Path, cols: u16, rows: u16) -> Result<Terminal> {
    Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        cols,
        rows,
    )
}
/// A task with a configured executor.
fn runnable(title: &str) -> Definition {
    let mut task = definition(title);
    task.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "fixture-model".into(),
        effort: None,
    });
    task
}

#[test]
fn real_pty_copies_succeeded_with_mouse_and_cancelled_with_keyboard_to_queue() -> Result {
    for (mouse, cancelled) in [(true, false), (false, true)] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        let mut writer = service(root)?;
        let mut first = definition(if cancelled {
            "Cancelled before run"
        } else {
            "Succeeded before copy"
        });
        first.kind = Kind::Human;
        let ids = writer.create(&[first, definition("Later pending")], None, !cancelled)?;
        let (id, later) = (ids[0], ids[1]);
        let old = target(&mut writer, id)?;
        if cancelled {
            writer.decide(old, false, "Initial cancellation")?;
        } else {
            writer.mark_done(old, "Checked by hand")?;
        }
        let old_history = writer.task(id)?.unwrap();
        assert_eq!(old_history.lifecycle_events.len(), 1);
        drop(writer);
        let mut t = Terminal::open_project(
            env!("CARGO_BIN_EXE_ktask-dev"),
            root,
            &project(root),
            120,
            34,
        )?;
        t.screen("current before copy", |s| s.contains("3 History"))?;
        if mouse {
            t.click("3 History")?;
            t.screen("succeeded in history", |s| {
                on_history(s) && row_shows(s, "Succeeded before copy", "Done")
            })?;
            t.click_action("C Copy to queue")?;
            t.screen("mouse copy dialog", |s| {
                s.contains("Copy to queue #1 Succeeded before copy")
                    && s.contains("Before task ID (blank = end of Queue)")
            })?;
            t.click("Before task ID")?;
            type_field(&mut t, &later.to_string())?;
            t.click("Apply")?;
        } else {
            t.send("3")?;
            t.screen("cancelled in history", |s| {
                on_history(s) && row_shows(s, "Cancelled before run", "Cancelled")
            })?;
            t.send("C")?;
            t.screen("keyboard copy dialog", |s| {
                s.contains("Copy to queue #1 Cancelled before run")
                    && s.contains("Before task ID (blank = end of Queue)")
            })?;
            t.send("\r")?;
        }
        let screen = t.screen("copied into the queue", |s| {
            on_queue(s)
                && s.contains("Copied to the queue as #3")
                && s.contains(" / 2 total · execution order")
        })?;
        crate::support::record("COPIED PTY", mouse, &screen);
        // The Queue table is the first cell of its rows; the details pane shares the lines.
        let row = |text: &str| {
            screen
                .lines()
                .position(|line| line.split('│').nth(1).is_some_and(|row| row.contains(text)))
        };
        let copied = row(&old_history.definition().definition.title);
        assert_eq!(copied < row("Later pending"), mouse, "{screen}");
        t.send("3")?;
        let history = t.screen("original stays in history", |s| {
            let rows = s.lines().filter_map(|line| line.split('│').nth(1));
            on_history(s)
                && s.contains("› #1   ")
                && rows.filter(|row| row.contains('#')).count() == 1
        })?;
        crate::support::record("COPIED ORIGINAL", mouse, &history);
        quit(&mut t)?;
        let mut reader = service(root)?;
        let snapshot = reader.snapshot()?;
        let order = snapshot.queue.iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(order, if mouse { [3, later] } else { [later, 3] });
        let copy = reader.task(3)?.unwrap();
        assert_eq!(copy.status, "ready");
        assert!(copy.attempts.is_empty());
        assert_eq!(
            copy.definition().definition,
            old_history.definition().definition
        );
        let original = reader.task(id)?.unwrap();
        assert_eq!(original.status, old_history.status);
        assert_eq!(original.version, old_history.version);
        assert_eq!(original.lifecycle_events.len(), 1);
        let db = Database::open_in(&root.join("state/ktask-dev"))?;
        let link: (i64, i64, String) = db.connection().query_row(
            "SELECT task_id,related_task_id,kind FROM task_links",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(link, (3, id, "derived_from".to_owned()));
    }
    Ok(())
}

#[test]
fn copy_keeps_spent_attempt_in_history_and_waits_after_running_current() -> Result {
    use ktask_rs_mk3::storage::execution::StartAttempt;
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut service = service(root)?;
    let mut spent = definition("Spent budget");
    spent.attempt_limit = Some(1);
    spent.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "worker".into(),
        effort: Some("medium".into()),
    });
    let spent_id = service.create(&[spent], None, true)?[0];
    let mut running_definition = definition("Running current");
    running_definition.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "worker".into(),
        effort: Some("medium".into()),
    });
    let running_id = service.create(&[running_definition], None, true)?[0];
    let mut db = Database::open_in(&root.join("state/ktask-dev"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64;
    let attempt = db.start_attempt(StartAttempt {
        task_id: spent_id,
        expected_version: 1,
        execution_token: "spent-fixture",
        now_ms: now,
    })?;
    db.connection().execute("UPDATE attempts SET state='failed', finished_at_ms=started_at_ms, outcome='Original failure', failure_category='check' WHERE id=?1", [attempt])?;
    db.connection().execute("INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content) VALUES (?1,1,'system',?2,'Original evidence')", rusqlite::params![attempt,now])?;
    let spent_target = target(&mut service, spent_id)?;
    service.mark_done(spent_target, "Accepted as is")?;
    let _running = db.start_attempt(StartAttempt {
        task_id: running_id,
        expected_version: 1,
        execution_token: "running-fixture",
        now_ms: now,
    })?;
    let usage_before = service.project_usage()?.label();
    let stale = service.copy_to_queue(spent_target, None).unwrap_err();
    assert!(matches!(stale, Error::Conflict(message)
        if message == "Task changed elsewhere; refresh the task"));
    assert_eq!(service.snapshot()?.queue.len(), 1);
    let closed_target = target(&mut service, spent_id)?;
    let copy = service.copy_to_queue(closed_target, None)?;
    let snapshot = service.snapshot()?;
    assert_eq!(snapshot.queue[0].id, running_id);
    assert_eq!(snapshot.queue[1].id, copy);
    assert_eq!(snapshot.queue[1].status, "ready");
    assert_eq!(snapshot.queue[1].attempts_used, 0);
    assert!(snapshot.queue[1].attempts.is_empty());
    assert_eq!(
        snapshot.queue[1].definition().definition.attempt_limit,
        Some(1)
    );
    assert_eq!(service.project_usage()?.label(), usage_before);
    assert_eq!(snapshot.history.len(), 1);
    assert_eq!(snapshot.history[0].id, spent_id);
    assert_eq!(snapshot.history[0].status, "succeeded_override");
    assert_eq!(snapshot.history[0].attempts_used, 1);
    assert_eq!(snapshot.history[0].attempts[0].state, "failed");
    assert_eq!(snapshot.history[0].lifecycle_events.len(), 1);
    Ok(())
}

#[test]
fn a_run_takes_review_validation_and_remediation_from_the_current_defaults() -> Result {
    let scratch = support::sandbox()?;
    let mut writer = service(scratch.path())?;
    let id = writer.create(&[runnable("Inherits oversight")], None, true)?[0];
    let current = |role: &str| ModelConfig {
        provider: "codex".into(),
        model: format!("current-{role}"),
        effort: None,
    };
    for role in ["review", "validation", "remediation"] {
        writer.set_default(role, &current(role), false)?;
    }
    let start = target(&mut writer, id)?;
    let run = writer.begin_run(start, "inherit-token", "base", true)?;
    // The executor is the task's own; the other roles follow the defaults changed after it.
    assert_eq!(run.definition.executor, runnable("x").executor);
    assert_eq!(Some(&run.models[0]), run.definition.executor.as_ref());
    for (index, role) in ["review", "validation", "remediation"].iter().enumerate() {
        assert_eq!(run.models[index + 1], current(role));
    }

    Ok(())
}

#[test]
fn task_details_show_each_revision_once_with_accurate_position() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let id = writer.create(&[definition("Original revision")], None, true)?[0];
    let mut ready = definition("Current ready revision");
    ready.goal = "Approved goal".into();
    let original = target(&mut writer, id)?;
    writer.revise(original, &ready, true)?;
    let mut draft = ready.clone();
    draft.title = "Unapproved newer draft".into();
    draft.goal = "Proposed goal".into();
    let current = target(&mut writer, id)?;
    writer.revise(current, &draft, false)?;
    assert_eq!(writer.task(id)?.unwrap().definition().number, 2);

    let mut terminal = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        140,
        48,
    )?;
    terminal.screen("ready revision is current", |screen| {
        screen.contains(" : ! #1 ") && screen.contains("Current ready revision")
    })?;
    terminal.send("\r")?;
    let details = terminal.screen("revision position in task details", |screen| {
        screen.contains("Task details / attempts")
            && screen.contains("Current ready revision")
            && screen.contains("Earlier Revision 1")
            && screen.contains("Newer draft revision 3 (needs approval)")
            && screen.contains("Unapproved newer draft")
    })?;
    crate::support::record("REVISION POSITION DETAILS", false, &details);
    assert_eq!(details.matches("Earlier Revision 1").count(), 1);
    assert_eq!(details.matches("Newer draft revision 3").count(), 1);
    assert!(!details.contains("Earlier Revision 3"));
    terminal.send("\x1b")?;
    quit(&mut terminal)?;
    Ok(())
}

fn inspect_current_draft_actions(
    t: &mut Terminal,
    cols: u16,
    rows: u16,
    mouse: bool,
    current: &str,
) -> Result {
    let bar = current.lines().nth(usize::from(rows - 3)).unwrap();
    assert!(bar.starts_with("[v Approve] [n Reject]"), "{current}");
    if cols == 120 {
        assert!(
            bar.contains("[e Edit]") && bar.contains("[d Discussion]"),
            "{current}"
        );
    }
    support::record("Current draft actions", mouse, current);
    if bar.contains("[d Discussion]") {
        action_line_command(t, mouse, current, rows, "d Discussion", "d")?;
    } else {
        action_line_command(t, mouse, current, rows, "F8 More", "\x1b[19~")?;
        let menu = t.screen("Current draft overflow", |s| s.contains("╭ More actions "))?;
        assert!(
            support::dialog_text(&menu, "More actions", None).contains("Discussion"),
            "{menu}"
        );
        control(t, mouse, "d Discussion")?;
    }
    t.screen("Current discussion opens", |s| {
        s.contains("Task #1 · Discussion")
    })?;
    t.send("\x1b")?;
    t.screen("Current discussion closes", |s| {
        !s.contains("Task #1 · Discussion")
    })?;
    Ok(())
}

#[test]
fn revision_decisions_preview_the_selected_draft_from_current_queue_and_readiness() -> Result {
    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            for entry in ["Current", "Queue", "Readiness"] {
                let scratch = support::sandbox()?;
                let root = scratch.path();
                let mut writer = service(root)?;
                if entry == "Queue" {
                    writer.create(&[definition("Other current task")], None, true)?;
                }
                let mut ready = definition("Ready title");
                ready.goal = "Use the ready goal".into();
                ready.criteria = vec!["Confirm the ready behavior".into()];
                ready.executor = Some(ModelConfig {
                    provider: "codex".into(),
                    model: "ready-model".into(),
                    effort: Some("low".into()),
                });
                let id = writer.create(&[ready], None, true)?[0];
                let mut draft = writer.task(id)?.unwrap().definition().definition.clone();
                draft.title = "Draft title".into();
                draft.goal = "Use the proposed goal".into();
                draft.criteria = vec![
                    "Confirm the proposed behavior".into(),
                    "Keep the result".into(),
                ];
                let execution = draft.executor.as_mut().unwrap();
                execution.model = "draft-model".into();
                execution.effort = Some("high".into());
                draft.attempt_limit = Some(5);
                draft.timeout_ms = Some(1_200_000);
                draft.stage_timeout_ms = Some(120_000);
                let old = target(&mut writer, id)?;
                writer.revise(old, &draft, false)?;

                let mut t = terminal_at(root, cols, rows)?;
                let current = t.screen("current loaded", on_current)?;
                if entry == "Current" {
                    inspect_current_draft_actions(&mut t, cols, rows, mouse, &current)?;
                }
                if entry == "Queue" {
                    tab(&mut t, mouse, "2 Queue")?;
                    t.screen("queue loaded", on_queue)?;
                    if mouse {
                        t.click("#2   Draft")?;
                    } else {
                        t.send("j")?;
                    }
                    t.screen("selected later draft", |s| s.contains("› #2   Draft"))?;
                }
                if entry == "Readiness" {
                    control(&mut t, mouse, "u Readiness")?;
                    t.screen("readiness shows pending revision", |s| {
                        s.contains("╭ Execution readiness")
                            && s.contains("Revision 2 needs approval")
                    })?;
                }
                let label = "Reject revision 2";
                let button = "[Reject revision 2]";
                control(&mut t, mouse, "n Reject")?;
                let text = t.screen("draft and ready definitions", |s| {
                    s.contains(&format!("╭ {label} · task #{id}"))
                        && s.contains(button)
                        && s.contains("Proposed revision 2 · Draft title")
                        && s.contains("Use the proposed goal")
                        && s.contains("1. Confirm the proposed behavior")
                        && s.contains("2. Keep the result")
                        && s.contains("Effective ready revision 1 · Ready title")
                        && s.contains("Use the ready goal")
                        && s.contains("1. Confirm the ready behavior")
                })?;
                assert_eq!(writer.task(id)?.unwrap().definition().number, 1);
                assert_eq!(text.contains("↓ More below"), cols == 70, "{text}");
                crate::support::record(&format!("{entry} Reject definition"), mouse, &text);
                let has_changes = |s: &str| {
                    s.contains("Execution: codex/ready-model / low → codex/draft-model / high")
                        && s.contains("Attempt limit: 3 → 5")
                        && s.contains("Task limit: 10 min → 20 min")
                        && s.contains("Stage limit: Off → 2 min")
                        && ["Review: ", "Validation: ", "Remediation: "]
                            .iter()
                            .all(|role| !s.contains(role))
                };
                if !has_changes(&text) {
                    if mouse {
                        t.click("Down")?;
                    } else {
                        t.send("\x1b[6~")?;
                    }
                    let settings = t
                        .screen("changed execution settings at end of preview", |s| {
                            has_changes(s) && !s.contains("↓ More below")
                        })?;
                    crate::support::record(&format!("{entry} Reject settings"), mouse, &settings);
                }
                if mouse {
                    t.click(button)?;
                } else {
                    t.send("\r")?;
                }
                t.screen("blank rejection refused", |s| {
                    s.contains("A reason is required")
                })?;
                assert_eq!(writer.task(id)?.unwrap().definition().number, 1);
                let confirm = type_field(&mut t, "Keep ready")?;
                assert!(
                    confirm.contains("Rejecting keeps the ready revision."),
                    "{confirm}"
                );
                crate::support::record(
                    &format!("{entry} Ready revision rejection confirmation"),
                    mouse,
                    &confirm,
                );
                if mouse {
                    t.click(button)?;
                } else {
                    t.send("\r")?;
                }
                t.screen("decision saved", |s| {
                    !s.contains(button) && s.contains("Saved")
                })?;
                let decided = writer.task(id)?.unwrap();
                assert_eq!(decided.definition().number, 1);
                assert_eq!(decided.revisions[1].lifecycle, "rejected");
                assert_eq!(decided.revisions[1].definition, draft);
                if entry == "Queue" {
                    assert_eq!(writer.task(1)?.unwrap().definition().number, 1);
                }
                quit(&mut t)?;
            }
        }
    }
    Ok(())
}

#[test]
fn approval_is_immediate_from_current_queue_readiness_and_more_actions() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    drop(service(root)?);
    let empty = scratch.snapshot()?;
    let mut fixtures = std::collections::BTreeMap::new();
    for queue in [false, true] {
        for ready in [false, true] {
            empty.restore()?;
            let mut writer = service(root)?;
            if queue {
                writer.create(&[definition("Other current task")], None, true)?;
            }
            let draft = definition("Draft to approve");
            let id = if ready {
                let id = writer.create(&[definition("Effective ready task")], None, true)?[0];
                let old = target(&mut writer, id)?;
                writer.revise(old, &draft, false)?;
                id
            } else {
                writer.create(&[draft], None, false)?[0]
            };
            drop(writer);
            fixtures.insert((queue, ready), (id, scratch.snapshot()?));
        }
    }
    drop(empty);
    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            for (entry, ready) in [
                ("Current", false),
                ("Current", true),
                ("Queue", false),
                ("Queue", true),
                ("Readiness", false),
                ("Readiness", true),
                ("More actions", false),
                ("More actions", true),
            ] {
                let (id, fixture) = &fixtures[&(entry == "Queue", ready)];
                let id = *id;
                fixture.restore()?;
                let mut writer = service(root)?;
                let revision = if ready { 2 } else { 1 };
                let mut t = terminal_at(root, cols, rows)?;
                t.screen("current loaded", on_current)?;
                let shown = match entry {
                    "Queue" => {
                        tab(&mut t, mouse, "2 Queue")?;
                        t.screen("queue loaded", on_queue)?;
                        if mouse {
                            t.click("#2   Draft")?;
                        } else {
                            t.send("j")?;
                        }
                        t.screen("selected later draft", |s| {
                            s.lines().any(|line| {
                                line.contains("› #2   Draft") && line.contains("Draft to approve")
                            })
                        })?
                    }
                    "Readiness" => {
                        control(&mut t, mouse, "u Readiness")?;
                        t.screen("readiness shows pending revision", |s| {
                            s.contains("╭ Execution readiness")
                                && s.contains(&format!("Revision {revision} needs approval"))
                        })?
                    }
                    "More actions" => {
                        if mouse {
                            t.click("F8 More")?;
                        } else {
                            t.send("\x1b[19~")?;
                        }
                        t.screen("approval offered in More actions", |s| {
                            support::dialog_text(s, "More actions", None)
                                .lines()
                                .any(|line| line.contains("Approve"))
                                && s.contains("Draft to approve")
                        })?
                    }
                    _ => t.screen("current shows its draft", |s| {
                        s.contains(&format!("Pending revision {revision}"))
                            && s.contains("Draft to approve")
                    })?,
                };
                support::record(
                    &format!("{entry} before approving revision {revision}"),
                    mouse,
                    &shown,
                );

                control(&mut t, mouse, "v Approve")?;
                let approved = t.screen("approved with one action", |s| {
                    s.contains(&format!("#{id} revision {revision} approved"))
                        && !s.contains("╭ Approve revision")
                        && !s.contains("╭ Execution readiness")
                        && !s.contains("╭ More actions")
                        && !s.contains("[v Approve]")
                })?;
                support::record(
                    &format!("{entry} approved revision {revision}"),
                    mouse,
                    &approved,
                );
                let task = writer.task(id)?.unwrap();
                assert_eq!(task.definition().number, revision);
                assert_eq!(task.definition().lifecycle, "ready");
                assert!(task.attempts.is_empty());
                if entry == "Queue" {
                    assert_eq!(
                        writer.task(1)?.unwrap().definition().definition.title,
                        "Other current task"
                    );
                }
                quit(&mut t)?;
            }
        }
    }
    Ok(())
}

#[test]
fn approval_refuses_stale_readiness_and_succeeds_after_refresh() -> Result {
    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            let mut writer = service(root)?;
            let id = writer.create(&[definition("Inspected draft")], None, false)?[0];
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("current draft", on_current)?;
            control(&mut t, mouse, "u Readiness")?;
            t.screen("stale draft snapshot to approve", |s| {
                s.contains("╭ Execution readiness") && s.contains("Revision 1 needs approval")
            })?;

            let old = target(&mut writer, id)?;
            writer.revise(old, &definition("Replacement draft"), false)?;
            control(&mut t, mouse, "v Approve")?;
            let refused = t.screen("stale approval refused", |s| {
                s.contains("Approval refused: Task changed. Review the draft and approve again")
                    && s.contains("Pending revision 2")
            })?;
            support::record("STALE APPROVAL REFUSED", mouse, &refused);
            let task = writer.task(id)?.unwrap();
            assert_eq!(task.version, old.version + 1);
            assert!(task.revisions.iter().all(|r| r.lifecycle == "draft"));

            control(&mut t, mouse, "v Approve")?;
            let approved = t.screen("current draft approved", |s| {
                s.contains("#1 revision 2 approved") && !s.contains("╭ Approve revision")
            })?;
            support::record("APPROVAL AFTER REFRESH", mouse, &approved);
            let task = writer.task(id)?.unwrap();
            assert_eq!(task.version, old.version + 2);
            assert_eq!(task.definition().number, 2);
            assert_eq!(task.revisions[0].lifecycle, "draft");
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn approval_mouse_release_does_not_adopt_a_changed_task() -> Result {
    for (cols, rows) in [(70, 22), (120, 34)] {
        for queue in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            let mut writer = service(root)?;
            let id = writer.create(&[definition("Inspected draft")], None, false)?[0];
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("current draft", on_current)?;
            if queue {
                tab(&mut t, true, "2 Queue")?;
                t.screen("queue loaded", on_queue)?;
            }
            let shown = t.screen("approve offered", |s| s.contains("[v Approve]"))?;
            let (col, row) = location(&shown, "[v Approve]")?;
            t.send(&format!("\x1b[<0;{};{}M", col + 1, row + 1))?;
            // The press changes nothing shown; the UI has handled it once it answers this wait.
            t.still("mouse press handled", |s| s.contains("[v Approve]"))?;

            let old = target(&mut writer, id)?;
            writer.revise(old, &definition("Replacement draft"), false)?;
            t.screen("current draft refreshed during click", |s| {
                s.contains("Replacement draft")
            })?;
            t.send(&format!("\x1b[<0;{};{}m", col + 1, row + 1))?;
            let refused = t.screen("changed task refused on release", |s| {
                s.contains("Approval refused: Task changed. Review the draft and approve again")
            })?;
            let step = if queue {
                "QUEUE APPROVAL CLICK REFUSED AFTER REDRAW"
            } else {
                "APPROVAL CLICK REFUSED AFTER REDRAW"
            };
            support::record(step, true, &refused);
            let task = writer.task(id)?.unwrap();
            assert_eq!(task.version, old.version + 1);
            assert!(task.revisions.iter().all(|r| r.lifecycle == "draft"));
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn revision_decisions_refuse_a_new_draft_until_the_preview_is_reopened() -> Result {
    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            let mut writer = service(root)?;
            let id = writer.create(&[definition("Ready title")], None, true)?[0];
            let old = target(&mut writer, id)?;
            writer.revise(old, &definition("Inspected draft"), false)?;

            let mut t = terminal_at(root, cols, rows)?;
            t.screen("current ready title", on_current)?;
            control(&mut t, mouse, "n Reject")?;
            t.screen("original preview", |s| {
                s.contains("[Reject revision 2]")
                    && s.contains("Proposed revision 2 · Inspected draft")
            })?;
            let inspected = target(&mut writer, id)?;
            writer.revise(inspected, &definition("Replacement draft"), false)?;
            type_field(&mut t, "Keep ready")?;
            if mouse {
                t.click("Reject revision 2")?;
            } else {
                t.send("\r")?;
            }
            let conflict = t.screen("stale decision refused", |s| {
                support::dialog_text(s, "Reject revision 2", None)
                    .contains("Task changed elsewhere; cancel and reopen this form")
                    && s.contains("Proposed revision 2 · Inspected draft")
                    && s.contains("[Reject revision 2]")
            })?;
            support::record("STALE REJECTION REFUSED", mouse, &conflict);
            let after_conflict = writer.task(id)?.unwrap();
            assert_eq!(after_conflict.version, inspected.version + 1);
            assert_eq!(after_conflict.definition().number, 1);
            assert_eq!(after_conflict.revisions[1].lifecycle, "draft");
            assert_eq!(after_conflict.revisions[2].lifecycle, "draft");

            if mouse {
                t.click("Cancel")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("stale preview closed and current refreshed", |s| {
                !s.contains("[Reject revision 2]") && s.contains("Pending revision 3")
            })?;
            control(&mut t, mouse, "n Reject")?;
            let reopened = t.screen("replacement preview", |s| {
                s.contains("[Reject revision 3]")
                    && s.contains("Proposed revision 3 · Replacement draft")
                    && s.contains(
                        "Reason · Keeps the ready revision. Revision 2 then needs approval.",
                    )
            })?;
            support::record("REOPENED REJECTION", mouse, &reopened);
            type_field(&mut t, "Reviewed the replacement")?;
            if mouse {
                t.click("Reject revision 3")?;
            } else {
                t.send("\r")?;
            }
            t.screen("replacement decision saved", |s| {
                !s.contains("[Reject revision 3]")
                    && s.contains("Saved")
                    && s.contains("Why: Pending revision 2")
            })?;
            let decided = writer.task(id)?.unwrap();
            assert_eq!(decided.definition().number, 1);
            assert_eq!(decided.revisions[1].lifecycle, "draft");
            assert_eq!(decided.revisions[2].lifecycle, "rejected");
            assert_eq!(decided.version, after_conflict.version + 1);
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn current_activity_shows_multiple_readable_events_at_small_and_large_sizes() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let mut task = definition("Activity visibility");
    task.attempt_limit = Some(1);
    task.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "activity-fixture-0".into(),
        effort: None,
    });
    let task_id = writer.create(&[task], None, true)?[0];
    drop(writer);
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let project_id: i64 =
        db.connection()
            .query_row("SELECT project_id FROM tasks WHERE id=?1", [task_id], |r| {
                r.get(0)
            })?;
    for number in 1..=8 {
        db.connection().execute(
            "INSERT INTO events(project_id,task_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,'test.activity','info',?4)",
            rusqlite::params![project_id, task_id, number, format!("Event {number}")],
        )?;
    }
    db.connection().execute(
        "INSERT INTO events(project_id,task_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,9,'test.activity','info','Latest event detailed context continues here')",
        rusqlite::params![project_id, task_id],
    )?;
    drop(db);

    for (cols, rows) in [(70, 22), (100, 30)] {
        let mut t = Terminal::open_project(
            env!("CARGO_BIN_EXE_ktask-dev"),
            root,
            &project(root),
            cols,
            rows,
        )?;
        let current = t.screen("multiple activity events", |screen| {
            screen.contains("Latest event detailed")
                && screen.contains("continues here")
                && screen.contains("Event 8")
        })?;
        if rows == 30 {
            assert!(current.contains("Event 7"), "{current}");
            assert!(current.contains("Event 6"), "{current}");
        }
        crate::support::record("CURRENT ACTIVITY", false, &current);
        t.send("l")?;
        t.screen("keyboard opens all events", |screen| {
            screen.contains("Project events") && screen.contains("Event 1")
        })?;
        t.send("\x1b")?;
        t.screen("current after keyboard events", |screen| {
            !screen.contains("Project events") && screen.contains("╭ Activity ")
        })?;
        t.click("l Events")?;
        t.screen("mouse opens all events", |screen| {
            screen.contains("Project events") && screen.contains("Event 1")
        })?;
        quit(&mut t)?;
    }

    let mut writer = service(root)?;
    let current = target(&mut writer, task_id)?;
    let run = writer.begin_run(current, "activity-stop", "fixture-base", false)?;
    writer.finish_run(&run, "failed", Some("check"), "Recorded failure", None)?;
    drop(writer);
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let latest: i64 = db.connection().query_row(
        "SELECT MAX(occurred_at_ms) FROM events WHERE task_id=?1",
        [task_id],
        |row| row.get(0),
    )?;
    db.connection().execute(
        "INSERT INTO events(project_id,task_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,'test.activity','info','Stop event visible')",
        rusqlite::params![project_id, task_id, latest + 1],
    )?;
    drop(db);

    let mut t = terminal(root)?;
    let stopped = t.screen("stopped current keeps activity visible", |screen| {
        screen.contains("│Failed")
            && screen.contains("╭ Activity ")
            && screen.contains("Stop event visible")
    })?;
    crate::support::record("STOPPED CURRENT ACTIVITY", false, &stopped);
    t.send("l")?;
    t.screen("stopped keyboard opens all events", |screen| {
        screen.contains("Project events") && screen.contains("Event 1")
    })?;
    t.send("\x1b")?;
    t.screen("stopped current after keyboard events", |screen| {
        !screen.contains("Project events")
            && screen.contains("╭ Activity ")
            && screen.contains("Stop event visible")
    })?;
    t.click("l Events")?;
    t.screen("stopped mouse opens all events", |screen| {
        screen.contains("Project events") && screen.contains("Event 1")
    })?;
    quit(&mut t)?;
    Ok(())
}

#[test]
fn current_activity_shows_the_stage_and_failure_of_a_versioned_request() -> Result {
    use ktask_rs_mk3::application::dependency::{Requirement, VersionBound};

    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let task = writer.create(&[definition("Dependency event visibility")], None, true)?[0];
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let legacy = "executable old-tool ≥2 · Old version reason required for check: missing";
    db.connection().execute(
        "INSERT INTO events(project_id,task_id,occurred_at_ms,kind,level,message)
         SELECT project_id,id,0,'dependency.requested','warning',?2 FROM tasks WHERE id=?1",
        rusqlite::params![task, legacy],
    )?;
    drop(db);

    let reason = concat!(
        "checks/search.sh pins the fixture search tool because version 14.1.1 is the release ",
        "that added a JSON output contract. The baseline parser uses the match offsets and ",
        "checks the schema fields emitted by that release, including the path_field"
    );
    assert_eq!(reason.chars().count(), 240);
    let mut requirement = Requirement {
        kind: "executable".into(),
        item: "fixture-rg".into(),
        version: Some("14.1.1".into()),
        version_bound: VersionBound::Minimum,
        version_reason: Some(reason.into()),
        scope: "task".into(),
        stage: "baseline".into(),
        reproduction: "rg: command not found".into(),
    };
    let current = target(&mut writer, task)?;
    writer.declare_requirement(current, &requirement)?;

    let shell_failure = format!("shell missing{}", "\nDiagnostic detail".repeat(9));
    requirement.item = "/bin/sh".into();
    requirement.version = None;
    requirement.version_reason = None;
    requirement.reproduction.clone_from(&shell_failure);
    let current = target(&mut writer, task)?;
    writer.declare_requirement(current, &requirement)?;
    drop(writer);

    let mut reopened = service(root)?;
    let stored = reopened.task(task)?.unwrap();
    let messages: Vec<_> = stored
        .dependency_history
        .iter()
        .map(|event| event.message.as_str())
        .collect();
    assert_eq!(
        messages,
        [
            legacy,
            "executable fixture-rg ≥14.1.1 required for baseline: rg: command not found",
            &format!("executable /bin/sh required for baseline: {shell_failure}"),
        ]
    );
    let open_activity = |t: &mut Terminal, mouse: bool| -> Result<(String, String)> {
        t.screen("Current opens", |s| s.contains("╭ Activity "))?;
        tab(t, mouse, "2 Queue")?;
        t.screen("Queue opens", on_queue)?;
        tab(t, mouse, "1 Current")?;
        let activity = t.screen("Current opens again", |s| s.contains("╭ Activity "))?;
        let (_, body) = activity.split_once("╭ Activity ").unwrap();
        let left_column = body
            .lines()
            .filter_map(|line| Some(line.strip_prefix('│')?.split_once('│')?.0.trim()))
            .collect::<Vec<_>>()
            .join(" ");
        Ok((activity, left_column))
    };

    for (cols, rows) in [(70, 22), (100, 30)] {
        for mouse in [false, true] {
            let mut t = terminal_at(root, cols, rows)?;
            let (activity, left_column) = open_activity(&mut t, mouse)?;
            let shell = left_column
                .split_once("• executable fixture-rg")
                .map_or("", |(before, _)| before);
            assert!(shell.contains("• executable /bin/sh"), "{activity}");
            assert!(!shell.contains("Diagnostic detail"), "{activity}");
            assert!(
                left_column.contains(
                    "• executable fixture-rg ≥14.1.1 required for baseline: rg: command not found"
                ),
                "{activity}"
            );
            support::record("Dependency request in Activity", mouse, &activity);

            control(&mut t, mouse, "u Readiness")?;
            let readiness = t.screen("Readiness opens", |s| s.contains("Execution readiness"))?;
            assert!(
                readiness.contains("Version ≥14.1.1 · checks/search.sh"),
                "{readiness}"
            );
            assert!(readiness.contains("path_field"), "{readiness}");
            support::record("Version reason in Readiness", mouse, &readiness);
            if mouse {
                t.click("Close")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("Readiness closed", |s| !s.contains("Execution readiness"))?;

            if mouse {
                t.click_action("Enter Details")?;
            } else {
                t.send("\r")?;
            }
            let details = t.screen("Task details open", |s| {
                s.contains("Task details / attempts")
            })?;
            assert!(details.contains("Prerequisites"), "{details}");
            assert!(
                details.contains("fixture-rg ≥14.1.1 · checks/search.sh"),
                "{details}"
            );
            assert!(details.contains("path_field"), "{details}");
            support::record("Version reason in task details", mouse, &details);
            quit(&mut t)?;
        }
    }

    requirement.version = Some("1".into());
    requirement.version_reason = Some("Required by setup".into());
    requirement.stage = "execution".into();
    requirement.reproduction = format!("\r\n  \n{shell_failure}");
    let current = target(&mut reopened, task)?;
    reopened.declare_requirement(current, &requirement)?;
    let stored = reopened.task(task)?.unwrap();
    assert_eq!(
        stored.dependency_history.last().unwrap().message,
        format!(
            "executable /bin/sh ≥1 required for execution: {}",
            requirement.reproduction
        )
    );
    drop(reopened);
    for (cols, rows) in [(70, 22), (100, 30)] {
        for mouse in [false, true] {
            let mut t = terminal_at(root, cols, rows)?;
            let (activity, left_column) = open_activity(&mut t, mouse)?;
            assert!(
                left_column
                    .contains("• executable /bin/sh ≥1 required for execution: shell missing…"),
                "{activity}"
            );
            assert!(!left_column.contains("Diagnostic detail"), "{activity}");
            assert!(
                left_column.contains(
                    "• executable fixture-rg ≥14.1.1 required for baseline: rg: command not found"
                ),
                "{activity}"
            );
            support::record(
                "Two versioned dependency requests in Activity",
                mouse,
                &activity,
            );
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn history_rows_show_attempts_total_time_and_usage_by_keyboard_and_mouse() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (known_id, known_attempt) = failed_task(root)?;
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    db.connection().execute(
        "UPDATE attempts SET active_ms=2500 WHERE id=?1",
        [known_attempt],
    )?;
    assert_eq!(db.connection().execute(
        "UPDATE model_calls SET cost_microusd=3000 WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1)",
        [known_attempt],
    )?, 2);
    drop(db);
    let mut writer = service(root)?;
    let current = target(&mut writer, known_id)?;
    writer.mark_done(current, "Recorded")?;
    drop(writer);

    let (unknown_id, unknown_attempt) = failed_task(root)?;
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    db.connection().execute(
        "UPDATE attempts SET active_ms=2500 WHERE id=?1",
        [unknown_attempt],
    )?;
    db.connection().execute(
        "UPDATE model_calls SET input_tokens=1000,cache_read_tokens=500,cache_write_tokens=0,output_tokens=50 WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1)",
        [unknown_attempt],
    )?;
    // One call died before usage arrived: the row shows what was reported plus the gap.
    db.connection().execute(
        "UPDATE model_calls SET input_tokens=NULL,output_tokens=NULL WHERE rowid=(SELECT min(rowid) FROM model_calls WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1))",
        [unknown_attempt],
    )?;
    db.connection().execute(
        "INSERT INTO attempts(project_id,task_id,revision,number,state,execution_token,started_at_ms,finished_at_ms,active_ms,outcome,failure_category) SELECT project_id,task_id,revision,2,'failed',?2,100,3700,3600,'Failed','check' FROM attempts WHERE id=?1",
        rusqlite::params![unknown_attempt, format!("history-extra-attempt-{unknown_id}")],
    )?;
    drop(db);
    let mut writer = service(root)?;
    let current = target(&mut writer, unknown_id)?;
    writer.mark_done(current, "Recorded")?;
    let cancelled_id = writer.create(&[definition("Never ran")], None, true)?[0];
    let cancelled = target(&mut writer, cancelled_id)?;
    writer.cancel(cancelled, "")?;
    drop(writer);

    for (cols, mouse) in [(70, false), (70, true), (100, false), (100, true)] {
        let mut t = Terminal::open_project(
            env!("CARGO_BIN_EXE_ktask-dev"),
            root,
            &project(root),
            cols,
            24,
        )?;
        t.screen("startup", |s| s.contains("3 History"))?;
        if mouse {
            t.click("3 History")?;
        } else {
            t.send("3")?;
        }
        let screen = t.screen("history statistics", |s| {
            s.contains("Attempts Time Usage") && s.contains("$0.01") && s.contains("1k tkn +1 ?")
        })?;
        crate::support::record("HISTORY STATISTICS", mouse, &screen);
        let known = screen
            .lines()
            .find(|line| line.contains(&format!("#{known_id}")))
            .unwrap();
        let unknown = screen
            .lines()
            .find(|line| line.contains(&format!("#{unknown_id}")))
            .unwrap();
        // Newest finish first, and every row says when it finished ("Nov 01 14:05").
        assert!(
            screen.find(&format!("#{unknown_id}")) < screen.find(&format!("#{known_id}")),
            "{screen}"
        );
        let cancelled = screen
            .lines()
            .find(|line| line.contains(&format!("#{cancelled_id}")))
            .unwrap();
        let known = known.split('│').nth(1).unwrap();
        let unknown = unknown.split('│').nth(1).unwrap();
        let cancelled = cancelled.split('│').nth(1).unwrap();
        // Every column starts (text) or ends (numbers) at the same place in every row.
        let mut columns = Vec::new();
        for row in [known, unknown, cancelled] {
            let row = row.replace('›', " ");
            let words = words_at(&row);
            let clock = words
                .iter()
                .position(|(_, w)| {
                    w.len() >= 4
                        && w.as_bytes()[w.len() - 3] == b':'
                        && w.bytes().filter(u8::is_ascii_digit).count() == w.len() - 1
                })
                .unwrap_or_else(|| panic!("no finish time in {row}"));
            assert!(
                clock >= 2
                    && words[clock - 2].1.len() == 3
                    && words[clock - 1].1.parse::<u8>().is_ok(),
                "{row}"
            );
            let end = |(at, word): (usize, &str)| at + word.chars().count();
            columns.push([
                words[2].0,
                words[clock - 2].0,
                end(words[clock + 1]),
                end(words[clock + 2]),
            ]);
        }
        assert!(
            columns.windows(2).all(|pair| pair[0] == pair[1]),
            "{columns:?}\n{screen}"
        );
        assert!(
            cancelled
                .split_whitespace()
                .collect::<Vec<_>>()
                .ends_with(&["0", "0s", "-"]),
            "{cancelled}"
        );
        assert!(
            known
                .split_whitespace()
                .collect::<Vec<_>>()
                .ends_with(&["1", "2s", "$0.01"]),
            "{known}"
        );
        assert!(
            unknown
                .split_whitespace()
                .collect::<Vec<_>>()
                .ends_with(&["2", "6s", "1k", "tkn", "+1", "?"]),
            "{unknown}"
        );
        quit(&mut t)?;
    }
    Ok(())
}

#[test]
fn codex_only_usage_reaches_current_history_stats_and_cli() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (id, attempt) = failed_task(root)?;
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    assert_eq!(db.connection().execute(
        "UPDATE model_calls SET input_tokens=1000,cache_read_tokens=500,cache_write_tokens=0,output_tokens=50 WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1)",
        [attempt],
    )?, 2);
    drop(db);

    for mouse in [false, true] {
        let mut t = terminal_at(root, 100, 45)?;
        let current = t.screen("Codex current usage", |s| {
            s.contains("╭ Workflow ") && s.contains("#1 ")
        })?;
        assert!(!current.contains("2k new tokens"), "{current}");
        crate::support::record("CODEX CURRENT", mouse, &current);
        if mouse {
            t.click("Enter Details")?;
        } else {
            t.send("\r")?;
        }
        let details = t.screen("Codex task details", |s| {
            s.contains("Task details / attempts")
                && s.contains("Usage: 2 calls")
                && s.contains("2k new tokens")
        })?;
        crate::support::record("CODEX DETAILS", mouse, &details);
        if mouse {
            t.click("Close")?;
        } else {
            t.send("\x1b")?;
        }
        t.screen("Codex details closed", |s| {
            !s.contains("Task details / attempts")
        })?;
        if mouse {
            t.click_action("S Stats")?;
        } else {
            t.send("S")?;
        }
        let stats = t.screen("Codex project stats", |s| {
            s.contains("Project usage: 2 calls")
                && s.contains("2k new tokens")
                && !s.contains("not reported by the provider")
        })?;
        crate::support::record("CODEX STATS", mouse, &stats);
        quit(&mut t)?;
    }

    let mut writer = service(root)?;
    let current = target(&mut writer, id)?;
    writer.mark_done(current, "Recorded")?;
    drop(writer);
    for mouse in [false, true] {
        let mut t = terminal_at(root, 100, 45)?;
        t.screen("Codex history startup", |s| s.contains("3 History"))?;
        if mouse {
            t.click("3 History")?;
        } else {
            t.send("3")?;
        }
        let history = t.screen("Codex history usage", |s| {
            s.contains("Attempts Time Usage") && s.contains("2k tkn")
        })?;
        crate::support::record("CODEX HISTORY", mouse, &history);
        quit(&mut t)?;
    }

    let cli = |args: &[&str]| -> Result<std::process::Output> {
        Ok(std::process::Command::new(env!("CARGO_BIN_EXE_ktask-dev"))
            .env_clear()
            .env("HOME", root)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_RUNTIME_DIR", root.join("runtime"))
            .env("TMPDIR", root)
            .current_dir(project(root))
            .args(args)
            .output()?)
    };
    let plain_show = cli(&["show", &id.to_string()])?;
    assert!(plain_show.status.success());
    let plain_show = String::from_utf8(plain_show.stdout)?;
    assert!(plain_show.contains("2k new tokens"), "{plain_show}");
    assert!(!plain_show.contains("not reported by the provider"));
    println!("CODEX PLAIN SHOW\n{plain_show}");
    let plain_stats = cli(&["stats"])?;
    assert!(plain_stats.status.success());
    let plain_stats = String::from_utf8(plain_stats.stdout)?;
    assert!(plain_stats.contains("2k new tokens"), "{plain_stats}");
    assert!(!plain_stats.contains("Recorded cost"));
    println!("CODEX PLAIN STATS\n{plain_stats}");
    let json_show: serde_json::Value =
        serde_json::from_slice(&cli(&["--json", "show", &id.to_string()])?.stdout)?;
    let usage = &json_show["data"]["attempts"][0]["usage"];
    assert_eq!(usage["input"], 2000);
    assert_eq!(usage["cache_read"], 1000);
    assert_eq!(usage["output"], 100);
    assert!(usage["cost_microusd"].is_null());
    let json_stats: serde_json::Value = serde_json::from_slice(&cli(&["--json", "stats"])?.stdout)?;
    assert_eq!(json_stats["data"]["usage"]["input"], 2000);
    assert!(json_stats["data"]["recorded_cost_microusd"].is_null());
    println!("CODEX JSON SHOW\n{json_show}\nCODEX JSON STATS\n{json_stats}");
    Ok(())
}

#[test]
fn recorded_usage_is_visible_in_current_details_history_and_statistics() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (id, attempt) = failed_task(root)?;
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let connection = db.connection();
    connection.execute("UPDATE model_calls SET input_tokens=10,cache_read_tokens=5,cache_write_tokens=0,output_tokens=3,cost_microusd=100 WHERE role='review' AND step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1)", [attempt])?;
    connection.execute("UPDATE model_calls SET input_tokens=NULL,cache_read_tokens=10,cache_write_tokens=NULL,output_tokens=4,cost_microusd=NULL WHERE role='validation' AND step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1)", [attempt])?;
    drop(db);
    let mut service = service(root)?;
    let mut newer = service.task(id)?.unwrap().definition().definition.clone();
    newer.attempt_limit = Some(7);
    let revision_target = target(&mut service, id)?;
    service.revise(revision_target, &newer, true)?;
    drop(service);
    let mut t = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        100,
        45,
    )?;
    // Validation reported no input, cache write or cost: what the review reported still shows.
    let current = t.screen("current recorded usage", |s| {
        s.contains("╭ Workflow ") && s.contains("#1 ")
    })?;
    crate::support::record("USAGE CURRENT", false, &current);
    let details = key(&mut t, "\r", "Task details / attempts")?;
    crate::support::record("USAGE DETAILS", false, &details);
    assert!(details.contains("Attempt inputs: revision 1"));
    assert!(details.contains("Usage: 2 calls"));
    assert!(details.contains("$0.000100 + 1 call(s) without cost"));
    // Attempt details keep the provider and model recorded for each step.
    assert!(details.contains("review: codex/fixture-model"), "{details}");
    assert!(
        details.contains("validation: codex/fixture-model"),
        "{details}"
    );
    t.click("Close")?;
    t.screen("details closed", |s| !s.contains("Task details / attempts"))?;
    t.click_action("S Stats")?;
    let stats = t.screen("project usage", |s| {
        s.contains("Project usage: 2 calls")
            && s.contains("(+1 call(s) unreported)")
            && s.contains("cost $0.000100 + 1 call(s) without cost")
    })?;
    crate::support::record("USAGE STATS", true, &stats);
    t.click("Esc Back")?;
    t.screen("stats closed", |s| !s.contains("Scope:"))?;
    quit(&mut t)?;
    let mut service = self::service(root)?;
    let resolution_target = target(&mut service, id)?;
    service.mark_done(resolution_target, "Reviewed")?;
    drop(service);
    for (cols, mouse) in [(70, false), (70, true), (100, false), (100, true)] {
        let mut t = Terminal::open_project(
            env!("CARGO_BIN_EXE_ktask-dev"),
            root,
            &project(root),
            cols,
            45,
        )?;
        t.screen("mixed-cost history startup", |s| s.contains("3 History"))?;
        if mouse {
            t.click("3 History")?;
        } else {
            t.send("3")?;
        }
        let history = t.screen("mixed-cost History row", on_history)?;
        crate::support::record("USAGE HISTORY", mouse, &history);
        let row = history
            .lines()
            .filter_map(|line| line.split('│').nth(1))
            .find(|cell| cell.contains(&format!("#{id}")))
            .expect("task row in History list");
        assert!(row.contains("Failed"), "{row}");
        assert!(row.contains("$0.00 +1 no$"), "{row}");
        assert!(
            row.split_whitespace()
                .collect::<Vec<_>>()
                .ends_with(&["1", "0s", "$0.00", "+1", "no$"]),
            "{row}"
        );
        t.send("\r")?;
        let detail = t.screen("history attempt usage", |s| s.contains("Usage: 2 calls"))?;
        crate::support::record("USAGE HISTORY DETAILS", mouse, &detail);
        quit(&mut t)?;
    }
    Ok(())
}

fn scroll_usage(t: &mut Terminal, mouse: bool, needle: &str) -> Result<String> {
    scroll_until(
        t,
        &format!("usage {needle:?} scrolled into view"),
        |t| {
            if mouse {
                t.wheel(true, 10, 8)
            } else {
                t.send("\x1b[6~")
            }
        },
        |s| s.contains(needle),
    )
}

#[test]
fn exact_large_tokens_expand_by_keyboard_and_mouse_at_both_sizes() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (id, attempt) = failed_task(root)?;
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    db.connection().execute(
        "UPDATE model_calls SET input_tokens=123456789012,cache_read_tokens=98765432109,cache_write_tokens=87654321098,output_tokens=76543210987,cost_microusd=100 WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1)",
        [attempt],
    )?;
    drop(db);
    let task = service(root)?.task(id)?.unwrap();
    let usage = &task.attempts[0].usage;
    assert_eq!(usage.input, Some(246913578024));
    assert_eq!(usage.cache_read, Some(197530864218));
    assert_eq!(usage.cache_write, Some(175308642196));
    assert_eq!(usage.output, Some(153086421974));
    let json = serde_json::to_value(&task.attempts[0])?;
    assert_eq!(json["usage"]["input"], 246913578024_i64);
    assert_eq!(json["usage"]["cache_read"], 197530864218_i64);
    assert_eq!(json["usage"]["cache_write"], 175308642196_i64);
    assert_eq!(json["usage"]["output"], 153086421974_i64);
    for (cols, rows) in [(70, 22), (100, 45)] {
        for mouse in [false, true] {
            let mut t = Terminal::open_project(
                env!("CARGO_BIN_EXE_ktask-dev"),
                root,
                &project(root),
                cols,
                rows,
            )?;
            let current = t.screen("workflow with usage in Details", |s| {
                s.contains("╭ Workflow ") && s.contains("#1 ")
            })?;
            assert!(
                !current.contains("246G") && !current.contains("246,913,578,024"),
                "{current}"
            );
            crate::support::record("LARGE USAGE CURRENT", mouse, &current);
            if mouse {
                t.click("Enter Details")?;
            } else {
                t.send("\r")?;
            }
            let details = t.screen("attempt details", |s| s.contains("Task details / attempts"))?;
            crate::support::record("LARGE USAGE DETAILS FIRST", mouse, &details);
            for needle in [
                "246,913,578,024",
                "197,530,864,218",
                "175,308,642,196",
                "153,086,421,974",
            ] {
                let exact = scroll_usage(&mut t, mouse, needle)?;
                crate::support::record(
                    &format!("LARGE USAGE DETAILS EXACT {needle}"),
                    mouse,
                    &exact,
                );
            }
            if mouse {
                t.click("Close")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("usage details closed", |s| {
                !s.contains("Task details / attempts") && s.contains("[F8 More]")
            })?;
            if mouse {
                t.click_action("S Stats")?;
            } else {
                t.send("S")?;
            }
            // Stats lists each figure of the usage on a line of its own: no scrolling.
            let stats = t.screen("usage statistics opened", |s| {
                [
                    "246,913,578,024",
                    "197,530,864,218",
                    "175,308,642,196",
                    "153,086,421,974",
                ]
                .iter()
                .all(|needle| s.contains(needle))
            })?;
            crate::support::record("LARGE USAGE STATS", mouse, &stats);
            if mouse {
                t.click("Esc Back")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("usage statistics closed", |s| {
                !s.contains("Scope:") && s.contains("[F8 More]")
            })?;
            quit(&mut t)?;
        }
    }
    let mut writer = service(root)?;
    let target = target(&mut writer, id)?;
    writer.mark_done(target, "Reviewed")?;
    drop(writer);
    for (cols, rows) in [(70, 22), (100, 45)] {
        for mouse in [false, true] {
            let mut t = Terminal::open_project(
                env!("CARGO_BIN_EXE_ktask-dev"),
                root,
                &project(root),
                cols,
                rows,
            )?;
            t.screen("completed current before history", |s| {
                s.contains("Queue complete.") && s.contains("3 History")
            })?;
            if mouse {
                t.click("3 History")?;
            } else {
                t.send("3")?;
            }
            let history = t.screen("history row", |s| {
                on_history(s) && s.contains("Failed current")
            })?;
            crate::support::record("LARGE USAGE HISTORY", mouse, &history);
            if mouse {
                t.click_action("Enter Details")?;
            } else {
                t.send("\r")?;
            }
            let details = t.screen("history details", |s| s.contains("Task details / attempts"))?;
            crate::support::record("LARGE USAGE HISTORY DETAILS FIRST", mouse, &details);
            for needle in [
                "246,913,578,024",
                "197,530,864,218",
                "175,308,642,196",
                "153,086,421,974",
            ] {
                let exact = scroll_usage(&mut t, mouse, needle)?;
                crate::support::record(
                    &format!("LARGE USAGE HISTORY DETAILS EXACT {needle}"),
                    mouse,
                    &exact,
                );
            }
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn recorded_wait_intervals_sum_once_after_resume_and_interruption() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let id = writer.create(&[definition("Waiting total")], None, true)?[0];
    let project = writer.project_id;
    drop(writer);
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let connection = db.connection();
    connection.execute("INSERT INTO attempts(project_id,task_id,revision,number,state,execution_token,started_at_ms,finished_at_ms,active_ms,outcome,failure_category) VALUES (?1,?2,1,1,'interrupted','intervals',100,500,200,'Interrupted','interrupted')", rusqlite::params![project,id])?;
    let attempt = connection.last_insert_rowid();
    for (at, kind) in [
        (150, "attempt.waiting"),
        (190, "attempt.resumed"),
        (220, "attempt.paused"),
        (290, "attempt.resumed"),
        (400, "attempt.waiting"),
        (430, "attempt.interrupted"),
    ] {
        connection.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,?5,'info','timing')", rusqlite::params![project,id,attempt,at,kind])?;
    }
    drop(db);
    let mut reader = service(root)?;
    let timing = reader.project_timing()?;
    assert_eq!(
        (
            timing.attempts,
            timing.failed,
            timing.active_ms,
            timing.waiting_ms
        ),
        (1, 1, 200, 140)
    );
    let snapshot = reader.snapshot()?;
    assert_eq!(snapshot.queue[0].attempts[0].waiting_ms, 140);
    assert_eq!(reader.project_timing()?.waiting_ms, 140);
    Ok(())
}

#[test]
fn recovered_open_intervals_and_json_timing_remain_fixed() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (mut writer, run) = running_fixture(root, "Recover open timing")?;
    let model = ModelConfig {
        provider: "codex".into(),
        model: "fixture-model".into(),
        effort: None,
    };
    writer.start_ai_step(
        &run,
        "execution",
        &model,
        "fixture",
        false,
        &TemplateHash::of("fixture"),
    )?;
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64
        - 200;
    db.connection().execute(
        "UPDATE model_calls SET started_at_ms=?1 WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?2)",
        rusqlite::params![start, run.attempt],
    )?;
    db.connection().execute(
        "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'attempt.waiting','info','waiting')",
        rusqlite::params![writer.project_id, run.task, run.attempt, start],
    )?;
    drop(db);
    let live = writer.task(run.task)?.unwrap().attempts.pop().unwrap();
    let live_json = serde_json::to_value(&live)?;
    assert!(live_json["waiting_ms"].as_i64().unwrap() >= 200);
    assert!(
        live_json["role_usage"][0]["provider_elapsed_ms"]
            .as_i64()
            .unwrap()
            >= 200
    );
    // The runner died: its attempt settles to Paused, and Stop ends it.
    assert!(writer.settle_orphan()?);
    assert!(!writer.settle_orphan()?);
    let paused = target(&mut writer, run.task)?;
    writer.stop_task(paused, "Recovered after the runner died")?;
    let completed = writer.task(run.task)?.unwrap().attempts.pop().unwrap();
    let completed_json = serde_json::to_value(&completed)?;
    let waiting = completed.waiting_ms;
    let provider = completed.role_usage[0].provider_elapsed_ms;
    assert_eq!(provider, 0, "the interrupted call has no known end time");
    assert_eq!(completed_json["waiting_ms"], waiting);
    assert_eq!(
        completed_json["role_usage"][0]["provider_elapsed_ms"],
        provider
    );
    // The attempt is finished: waiting ends at its stored finish time, not at "now".
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let finished: i64 = db.connection().query_row(
        "SELECT finished_at_ms FROM attempts WHERE id=?1",
        [run.attempt],
        |row| row.get(0),
    )?;
    assert_eq!(waiting, finished - start);
    let later = writer.task(run.task)?.unwrap().attempts.pop().unwrap();
    assert_eq!(later.waiting_ms, waiting);
    assert_eq!(later.role_usage[0].provider_elapsed_ms, provider);
    assert_eq!(writer.project_timing()?.waiting_ms, waiting);
    Ok(())
}

#[test]
fn running_step_and_token_expansion_stay_visible_at_minimum_size() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (mut writer, run) = running_fixture(root, "Running usage")?;
    let model = ModelConfig {
        provider: "codex".into(),
        model: "fixture-model".into(),
        effort: None,
    };
    writer.start_ai_step(
        &run,
        "execution",
        &model,
        "fixture",
        false,
        &TemplateHash::of("fixture"),
    )?;
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    db.connection().execute(
        "UPDATE model_calls SET input_tokens=123456789012,cache_read_tokens=98765432109,cache_write_tokens=87654321098,output_tokens=76543210987 WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1)",
        [run.attempt],
    )?;
    drop(db);
    for mouse in [false, true] {
        let mut t = terminal(root)?;
        let screen = t.screen("minimum running step and exact token path", |s| {
            s.contains(" : ‖ #1 ")
                && s.contains("‖ Implement")
                && !s.contains("in 123G, cache 186G, out 76G")
                && s.contains("Run")
        })?;
        crate::support::record("RUNNING USAGE MINIMUM", mouse, &screen);
        if mouse {
            t.click("Enter Details")?;
        } else {
            t.send("\r")?;
        }
        let details = t.screen("running details", |s| s.contains("Task details / attempts"))?;
        crate::support::record("RUNNING USAGE DETAILS MINIMUM", mouse, &details);
        let exact = scroll_usage(&mut t, mouse, "123,456,789,012")?;
        crate::support::record("RUNNING USAGE EXACT MINIMUM", mouse, &exact);
        quit(&mut t)?;
    }
    Ok(())
}

#[test]
fn persistent_report_and_log_support_mouse_text_copy() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    failed_task(root)?;
    let mut t = terminal(root)?;
    let current = t.screen("real failed workflow", |s| {
        s.contains("#1 ") && s.contains("╭ Workflow ")
    })?;
    crate::support::record("PERSISTENT REPORT BEFORE SELECTION", false, &current);
    let goal = location(&current, "Goal:")?;
    let selected = drag_select(
        &mut t,
        goal,
        (goal.0 + 11, goal.1 + 1),
        "persistent goal selected",
    )?;
    crate::support::record("PERSISTENT GOAL SELECTED", true, &selected);
    assert!(copy(&mut t)?.starts_with("Goal: Persist"));
    assert!(t.output_bytes().windows(7).any(|w| w == b"\x1b]52;c;"));
    clear_selection(&mut t, "#1 ")?;
    let report = key(&mut t, "o", "Review · failed")?;
    let report_at = location(&report, "Review · failed")?;
    drag_select(
        &mut t,
        report_at,
        (report_at.0 + 14, report_at.1),
        "report selected",
    )?;
    assert!(copy(&mut t)?.starts_with("Review · failed"));
    clear_selection(&mut t, "#1 ")?;
    let log = key(&mut t, "o", "Log ·")?;
    assert!(log.contains("Check failed: transcript evidence"));
    crate::support::record("PERSISTENT RAW LOG", true, &log);
    let evidence_at = location(&log, "Check failed: transcript evidence")?;
    drag_select(
        &mut t,
        evidence_at,
        (evidence_at.0 + 19, evidence_at.1),
        "raw evidence selected",
    )?;
    let log_copy = copy(&mut t)?;
    assert!(log_copy.starts_with("Check failed: transc"), "{log_copy:?}");
    clear_selection(&mut t, "#1 ")?;
    key(&mut t, "\r", "Task details / attempts")?;
    let details = scroll_until(
        &mut t,
        "details scrolled to the evidence",
        |t| t.send("\x1b[6~"),
        |s| s.contains("Check failed: transcript evidence"),
    )?;
    crate::support::record("PERSISTENT EVIDENCE DIALOG", true, &details);
    let dialog_at = location(&details, "Check failed: transcript evidence")?;
    drag_select(
        &mut t,
        dialog_at,
        (dialog_at.0 + 19, dialog_at.1),
        "dialog evidence selected",
    )?;
    assert!(copy(&mut t)?.starts_with("Check failed: transc"));
    clear_selection(&mut t, "Task details / attempts")?;
    quit(&mut t)
}

#[test]
fn attempt_browser_pages_old_output_and_links_results_and_transcripts() -> Result {
    let scratch = support::sandbox()?;
    scratch.hold_observer()?;
    let root = scratch.path();
    let (id, first) = failed_task(root)?;
    let mut writer = service(root)?;
    let retry_target = target(&mut writer, id)?;
    let second = writer.begin_run(retry_target, "retry-token", "retry-base", false)?;
    writer.output(&second, "stdout", "SECOND ATTEMPT ONLY")?;
    writer.finish_run(&second, "failed", Some("check"), "Second failure", None)?;
    drop(writer);
    let artifact = root.join("state/ktask-dev/evidence/first-check.txt");
    fs::create_dir_all(artifact.parent().unwrap())?;
    let prefix = "FIRST ATTEMPT CHECK TRANSCRIPT\n";
    let transcript = format!(
        "{}{}éCHECK_END\n{}",
        prefix,
        "x".repeat(8191 - prefix.len()),
        numbered_transcript("FIRST", 1_048_576)
    );
    fs::write(&artifact, &transcript)?;
    let other_transcript = format!(
        "SECOND CHECK TRANSCRIPT\n{}SECOND_DEEP_POSITION\n{}",
        "y".repeat(8192 * 3),
        numbered_transcript("SECOND", 8192 * 2)
    );
    fs::write(
        artifact.with_file_name("second-check.txt"),
        &other_transcript,
    )?;
    let mut db = Database::open_in(&root.join("state/ktask-dev"))?;
    let tx = db.connection_mut().transaction()?;
    tx.execute("WITH RECURSIVE n(x) AS (SELECT 2 UNION ALL SELECT x+1 FROM n WHERE x<2205) INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content) SELECT ?1,x,'stdout',1,CASE WHEN x=30 THEN 'EARLY_MARKER_COPY request/check?' ELSE printf('line %d',x) END FROM n", [first])?;
    tx.execute(
        "UPDATE attempt_output SET content=?3 WHERE attempt_id=?1 AND sequence=?2",
        rusqlite::params![
            first,
            29,
            format!("begin\n{}LATE/QUERY MATCH", "many lines\n".repeat(40))
        ],
    )?;
    tx.execute(
        "UPDATE attempt_output SET content=?3 WHERE attempt_id=?1 AND sequence=?2",
        rusqlite::params![
            first,
            28,
            format!("HUGE_START{}HUGE_END", "q".repeat(1_048_576))
        ],
    )?;
    tx.execute(
        "UPDATE attempt_output SET content=?3 WHERE attempt_id=?1 AND sequence=?2",
        rusqlite::params![first, 27, format!("{}BOUNDARY_TARGET", "x".repeat(510))],
    )?;
    for (sequence, stream, content) in [
        (20, "stdout", "INTERLEAVED_"),
        (21, "stderr", "unrelated warning"),
        (22, "stdout", "MATCH"),
        (23, "stdout", "SAME_ROW_"),
        (24, "stdout", "JOIN_TARGET"),
        (25, "stderr", "CROSS_STREAM_"),
        (26, "stdout", "FALSE_MATCH"),
    ] {
        tx.execute(
            "UPDATE attempt_output SET stream=?3,content=?4 WHERE attempt_id=?1 AND sequence=?2",
            rusqlite::params![first, sequence, stream, content],
        )?;
    }
    tx.execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'first check','text/plain','evidence/first-check.txt',?2,1)", rusqlite::params![first, transcript.len() as i64])?;
    tx.execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'second check','text/plain','evidence/second-check.txt',?2,1)", rusqlite::params![first,other_transcript.len() as i64])?;
    tx.execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms,pruned_at_ms) VALUES (?1,'old pruned check','text/plain','evidence/pruned.txt',10,1,2)", [first])?;
    tx.execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'missing check','text/plain','evidence/missing.txt',10,1)", [first])?;
    tx.commit()?;
    drop(db);
    let before_browsing = evidence_contents(root)?;
    let mut t = terminal(root)?;
    t.screen("current attempt ready", |s| s.contains("#1 "))?;
    crate::support::record(
        "CURRENT BROWSER START",
        false,
        &key(&mut t, "\r", "Task details / attempts")?,
    );
    let latest = t.screen("latest attempt", |s| s.contains("SECOND ATTEMPT ONLY"))?;
    assert!(latest.contains("Attempt 2 / 2"));
    let first_screen = key(&mut t, "[", "Attempt 1 / 2")?;
    crate::support::record("EARLIER ATTEMPT", false, &first_screen);
    assert!(!first_screen.contains("SECOND ATTEMPT ONLY"));
    t.click("Next")?;
    t.screen("mouse next attempt", |s| s.contains("Attempt 2 / 2"))?;
    t.click("Prev")?;
    t.screen("mouse previous attempt", |s| s.contains("Attempt 1 / 2"))?;
    t.send(">")?;
    let older = t.screen("keyboard output paging", |s| {
        s.contains("Output page 2 / 28")
    })?;
    crate::support::record("KEYBOARD OLDER PAGE", true, &older);
    t.click("Newer")?;
    t.screen("mouse output paging", |s| s.contains("Output page 1 / 28"))?;
    let found = find_evidence(
        &mut t,
        "",
        "EARLY_MARKER_COPY",
        "EARLY_MARKER_COPY request/check?",
    )?;
    crate::support::record("OLD OUTPUT SEARCH RESULT", true, &found);
    assert!(found.contains("Output page 28 / 28"));
    assert!(found.contains("Match:"));
    let marker = location(&found, "EARLY_MARKER_COPY")?;
    let mouse_selected = drag_select(
        &mut t,
        marker,
        (marker.0 + 11, marker.1),
        "old evidence selected",
    )?;
    crate::support::record("MOUSE EVIDENCE SELECTION", true, &mouse_selected);
    let mouse_payload = mouse_copy(&mut t)?;
    println!("MOUSE EVIDENCE COPY {mouse_payload:?}");
    assert!(
        mouse_payload.starts_with("EARLY_MARKER"),
        "{mouse_payload:?}"
    );
    clear_selection(&mut t, "Task details / attempts")?;
    let selected = keyboard_select(&mut t, &found, "EARLY_MARKER_COPY", 12)?;
    crate::support::record("KEYBOARD EVIDENCE SELECTION", true, &selected);
    assert!(copy_key(&mut t, "\r")?.starts_with("EARLY_MARKER"));
    clear_selection(&mut t, "Task details / attempts")?;
    let mouse_search = find_evidence(&mut t, "Find output", "request/check?", "request/check?")?;
    crate::support::record("MOUSE FOCUSED SEARCH", true, &mouse_search);
    let multiline = find_evidence(&mut t, "Find output", "LATE/QUERY", "LATE/QUERY MATCH")?;
    crate::support::record("MULTILINE SEARCH MATCH", true, &multiline);
    let joined = find_evidence(
        &mut t,
        "Find output",
        "SAME_ROW_JOIN_TARGET",
        "SAME_ROW_JOIN_TARGET",
    )?;
    crate::support::record("SEARCH ACROSS SAME STREAM RECORDS", true, &joined);
    let interleaved = find_evidence(
        &mut t,
        "Find output",
        "INTERLEAVED_MATCH",
        "INTERLEAVED_MATCH",
    )?;
    crate::support::record(
        "SEARCH ACROSS INTERLEAVED SAME STREAM RECORDS",
        true,
        &interleaved,
    );
    let unrelated = find_evidence(
        &mut t,
        "Find output",
        "CROSS_STREAM_FALSE_MATCH",
        "No matching evidence recorded",
    )?;
    crate::support::record("SEARCH KEEPS STREAMS SEPARATE", true, &unrelated);
    let boundary = find_evidence(&mut t, "Find output", "BOUNDARY_TARGET", "BOUNDARY_TARGET")?;
    assert!(boundary.contains("Match:"));
    assert!(boundary.contains("Output page 28 / 28"));
    crate::support::record("BOUNDARY SEARCH MATCH", true, &boundary);
    let large = find_evidence(&mut t, "Find output", "HUGE_END", "HUGE_END")?;
    assert!(large.contains("chunk 2049 / 2049"));
    crate::support::record("HUGE OUTPUT MATCH", true, &large);
    t.click("Chunk -")?;
    t.screen("mouse previous output chunk", |s| {
        s.contains("chunk 2048 / 2049") && !s.contains("qqqqqqqqqqHUGE_END")
    })?;
    t.send("}")?;
    t.screen("keyboard next output chunk", |s| {
        s.contains("qqqqqqqqqqHUGE_END")
    })?;
    t.click("Results")?;
    let results = t.screen("first attempt results", |s| {
        s.contains("review structured finding")
    })?;
    crate::support::record("STRUCTURED RESULTS", true, &results);
    assert!(results.contains("Role steps, findings"));
    let judge = find_evidence(
        &mut t,
        "Find results",
        "validation structured finding",
        "validation structured finding",
    )?;
    crate::support::record("RESULTS ONLY SEARCH", true, &judge);
    assert!(judge.contains("validation structured finding"));
    t.send("\x1b[D")?;
    t.screen("keyboard previous section", |s| s.contains("HUGE_END"))?;
    t.send("\x1b[C")?;
    t.screen("keyboard next section", |s| {
        s.contains("Role steps, findings")
    })?;
    t.click("Output")?;
    let restored = t.screen("old output position restored", |s| s.contains("HUGE_END"))?;
    crate::support::record("RESTORED OUTPUT POSITION", true, &restored);
    t.click("Results")?;
    t.screen("results position restored", |s| {
        s.contains("Role steps, findings")
    })?;
    t.click("Transcripts")?;
    let check = t.screen("first attempt transcript", |s| {
        s.contains("FIRST ATTEMPT CHECK TRANSCRIPT")
    })?;
    crate::support::record("SUPERVISOR CHECK", true, &check);
    t.click("Older")?;
    let unicode = t.screen("unicode across transcript chunk", |s| {
        s.contains("éCHECK_END")
    })?;
    crate::support::record("UNICODE CHECK CHUNK", true, &unicode);
    assert!(unicode.contains("Chunk 2 / "));
    let transcript_match = find_evidence(&mut t, "", "éCHECK_END", "éCHECK_END")?;
    crate::support::record(
        "TRANSCRIPT ONLY SEARCH ACROSS UTF8 CHUNK",
        true,
        &transcript_match,
    );
    assert!(transcript_match.contains("éCHECK_END"));
    t.send(">")?;
    t.screen("keyboard transcript paging", |s| s.contains("Chunk 2 / "))?;
    t.click("Older")?;
    let first_deep = t.screen("first artifact deep position", |s| s.contains("Chunk 3 / "))?;
    crate::support::record("FIRST TRANSCRIPT DEEP POSITION", true, &first_deep);
    let first_scrolled = scroll_transcript(&mut t, &first_deep, 6, false)?;
    crate::support::record(
        "FIRST TRANSCRIPT KEYBOARD SCROLL SIX ROWS",
        true,
        &first_scrolled,
    );
    let first_body = transcript_body(&first_scrolled)?;
    t.send(".")?;
    t.screen("second transcript", |s| {
        s.contains("SECOND CHECK TRANSCRIPT")
    })?;
    t.send(">>>")?;
    let second_deep = t.screen("second artifact deep position", |s| {
        s.contains("Chunk 4 / ")
    })?;
    crate::support::record("SECOND TRANSCRIPT DEEP POSITION", true, &second_deep);
    let second_scrolled = scroll_transcript(&mut t, &second_deep, 8, true)?;
    crate::support::record(
        "SECOND TRANSCRIPT MOUSE SCROLL EIGHT ROWS",
        true,
        &second_scrolled,
    );
    let second_body = transcript_body(&second_scrolled)?;
    assert_ne!(first_body, second_body);
    let first_restored = restore_transcript(&mut t, &first_body, |t| t.send(","))?;
    crate::support::record("FIRST TRANSCRIPT POSITION RESTORED", true, &first_restored);
    let second_restored = restore_transcript(&mut t, &second_body, |t| t.click("Transcript +"))?;
    crate::support::record(
        "SECOND TRANSCRIPT POSITION RESTORED",
        true,
        &second_restored,
    );
    key(&mut t, "]", "Attempt 2 / 2")?;
    let attempt_restored = restore_transcript(&mut t, &second_body, |t| t.send("["))?;
    crate::support::record(
        "TRANSCRIPT SCROLL AND ARTIFACT RESTORED AFTER ATTEMPT CHANGE",
        true,
        &attempt_restored,
    );
    switch_away_and_back(&mut t)?;
    let reopened = restore_transcript(&mut t, &second_body, |t| t.send("\r"))?;
    crate::support::record(
        "CURRENT TRANSCRIPT SCROLL AND ARTIFACT RESTORED AFTER REOPEN",
        true,
        &reopened,
    );
    restore_transcript(&mut t, &first_body, |t| t.send(","))?;
    let chunk_top = transcript_body(&first_deep)?;
    restore_transcript(&mut t, &chunk_top, |t| t.send("\x1b[H"))?;
    t.click("Newer")?;
    t.click("Newer")?;
    t.screen("first transcript chunk restored", |s| {
        s.contains("Chunk 1 / ")
    })?;
    restore_transcript(&mut t, &second_body, |t| t.send("."))?;
    t.send(",")?;
    t.screen("keyboard previous artifact", |s| {
        s.contains("FIRST ATTEMPT CHECK TRANSCRIPT")
    })?;
    restore_transcript(&mut t, &second_body, |t| t.click("Transcript +"))?;
    t.click("Transcript +")?;
    let pruned = t.screen("pruned transcript marker", |s| s.contains("PRUNED:"))?;
    crate::support::record("PRUNED EVIDENCE", true, &pruned);
    t.click("Transcript +")?;
    let missing = t.screen("missing transcript marker", |s| s.contains("MISSING:"))?;
    crate::support::record("MISSING EVIDENCE", true, &missing);
    switch_away_and_back(&mut t)?;
    let restored_attempt = key(&mut t, "\r", "Attempt 1 / 2")?;
    crate::support::record(
        "CURRENT EARLIER ATTEMPT RESTORED AFTER SCREEN SWITCH",
        true,
        &restored_attempt,
    );
    assert!(restored_attempt.contains("MISSING:"));
    quit(&mut t)?;
    assert_eq!(evidence_contents(root)?, before_browsing);
    let mut writer = service(root)?;
    let resolve_target = target(&mut writer, id)?;
    writer.mark_done(resolve_target, "Reviewed")?;
    drop(writer);
    let before_history = evidence_contents(root)?;
    let mut history = terminal(root)?;
    open_history(&mut history, "3")?;
    let details = key(&mut history, "\r", "Task details / attempts")?;
    crate::support::record("HISTORY BROWSER", false, &details);
    assert!(details.contains("Attempt 2 / 2"));
    key(&mut history, "[", "Attempt 1 / 2")?;
    let earlier = key(&mut history, "o", "Output page")?;
    assert!(earlier.contains("Output page"));
    history.click("Transcripts")?;
    history.screen("first attempt transcript direct", |s| {
        s.contains("FIRST ATTEMPT CHECK TRANSCRIPT")
    })?;
    key(&mut history, ".", "SECOND CHECK TRANSCRIPT")?;
    let history_deep = key(&mut history, ">>>", "Chunk 4 / ")?;
    assert!(history_deep.contains("</> page") && history_deep.contains(",/. transcript"));
    let history_scrolled = scroll_transcript(&mut history, &history_deep, 8, true)?;
    crate::support::record(
        "HISTORY TRANSCRIPT MOUSE SCROLL EIGHT ROWS",
        true,
        &history_scrolled,
    );
    let history_body = transcript_body(&history_scrolled)?;
    close_details(&mut history, on_history)?;
    history.send("2")?;
    history.screen("Queue", on_queue)?;
    history.send("3")?;
    history.screen("History", on_history)?;
    let restored_history = restore_transcript(&mut history, &history_body, |t| {
        key(t, "\r", "Outcome: Marked done")?;
        t.send("t")
    })?;
    crate::support::record(
        "HISTORY EARLIER ATTEMPT ARTIFACT AND SCROLL RESTORED AFTER SCREEN SWITCH",
        true,
        &restored_history,
    );
    quit(&mut history)?;
    assert_eq!(evidence_contents(root)?, before_history);
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let count: i64 = db.connection().query_row(
        "SELECT count(*) FROM attempt_output WHERE attempt_id=?1",
        [first],
        |r| r.get(0),
    )?;
    assert_eq!(count, 2205);
    Ok(())
}

#[test]
fn history_opens_each_attempt_review_and_failure_without_log_scrolling() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (id, _) = failed_task(root)?;
    let mut writer = service(root)?;
    let retry = target(&mut writer, id)?;
    let run = writer.begin_run(retry, "review-navigation", "fixture-base", false)?;
    let model = ModelConfig {
        provider: "codex".into(),
        model: "fixture-judge".into(),
        effort: None,
    };
    for finding in [
        format!("First review finding\n{}", "review detail\n".repeat(60)),
        "Second review finding".to_owned(),
    ] {
        let step = writer.start_ai_step(
            &run,
            "review",
            &model,
            "fixture",
            false,
            &TemplateHash::of("fixture"),
        )?;
        writer.finish_step(&step, false, &finding)?;
    }
    writer.finish_run(
        &run,
        "failed",
        Some("review"),
        "Retry failed after review",
        None,
    )?;
    let resolution = target(&mut writer, id)?;
    writer.mark_done(resolution, "Reviewed")?;
    drop(writer);

    let mut t = terminal(root)?;
    let history = open_history(&mut t, "3")?;
    crate::support::record("HISTORY NAVIGATION START", false, &history);
    t.click_action("V Reviews")?;
    let direct = t.screen("review from History toolbar", |s| {
        s.contains("First review finding")
    })?;
    crate::support::record("HISTORY DIRECT REVIEW", true, &direct);
    close_details(&mut t, on_history)?;
    t.click_action("F Failures")?;
    t.screen("failure from History toolbar", |s| {
        s.contains("Failure category: review")
    })?;
    close_details(&mut t, on_history)?;
    key(&mut t, "V", "First review finding")?;
    close_details(&mut t, on_history)?;
    key(&mut t, "F", "Failure category: review")?;
    close_details(&mut t, on_history)?;
    key(&mut t, "\r", "Task details / attempts")?;
    t.click("Summary")?;
    let summary = t.screen("attempt step summary directly", |s| {
        s.contains("Recorded steps")
    })?;
    crate::support::record("HISTORY ATTEMPT SUMMARY", true, &summary);
    assert!(summary.contains("Attempt 2 / 2"));
    t.click("Reviews")?;
    let first = t.screen("first review directly", |s| {
        s.contains("First review finding")
    })?;
    crate::support::record("HISTORY FIRST REVIEW", true, &first);
    assert!(first.contains("Reviews · 1 / 2"));
    assert!(first.contains("n/p step") && first.contains("Esc close"));
    assert!(!first.contains("Second review finding"));
    t.send("\x1b[F")?;
    t.screen("first review scrolled", |s| {
        s.contains("Other steps") && !s.contains("First review finding")
    })?;
    t.click("Next step")?;
    let second = t.screen("second review directly", |s| {
        s.contains("Second review finding")
    })?;
    crate::support::record("HISTORY SECOND REVIEW", true, &second);
    assert!(second.contains("Reviews · 2 / 2"));
    // Only the first, long review has detail lines; scrolled, its heading is out of view.
    let first_scrolled = |s: &str| {
        s.contains("review detail")
            && s.contains("Other steps")
            && !s.contains("First review finding")
    };
    t.click("Prev step")?;
    t.screen("first review position restored", first_scrolled)?;
    let again = key(&mut t, "n", "Second review finding")?;
    assert!(again.contains("Reviews · 2 / 2"));
    t.send("p")?;
    t.screen("keyboard previous review position restored", first_scrolled)?;
    key(&mut t, "s", "Recorded steps")?;
    t.send("v")?;
    t.screen("review position restored after summary", first_scrolled)?;
    let failures = key(&mut t, "f", "Failures and requested fixes")?;
    crate::support::record("HISTORY FAILURE REASON", true, &failures);
    assert!(failures.contains("Failure category: review"));
    assert!(failures.contains("Reason: Retry failed after review"));
    assert!(failures.contains("Failures and requested fixes · 1 / 2"));
    key(&mut t, "[", "Attempt 1 / 2")?;
    let earlier = key(&mut t, "v", "review structured finding")?;
    crate::support::record("HISTORY EARLIER REVIEW", true, &earlier);
    assert!(earlier.contains("Reviews · 1 / 1"));
    quit(&mut t)
}

fn verify_utf8_chunk_ownership(root: &Path, attempt: i64) -> Result {
    let boundary_only = format!("{}é", "b".repeat(511));
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    db.connection().execute(
        "INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content) VALUES (?1,2,'stdout',1,?2)",
        rusqlite::params![attempt, boundary_only],
    )?;
    drop(db);
    let reader = service(root)?;
    let watermark = reader.output_watermark(attempt)?;
    assert_eq!(reader.output_chunk_count_at(attempt, 0, watermark)?, 1);
    let boundary_page = reader.browse_output_at(attempt, 0, 0, None, watermark)?;
    assert!(boundary_page.contains(&boundary_only));
    assert_eq!(boundary_page.matches('é').count(), 1);
    assert!(!boundary_page.contains("[continues in next chunk]"));
    match reader.search_output(attempt, watermark, "é", EvidenceCursor::default())? {
        EvidenceSearch::Found(found, _) => assert_eq!(found.chunk, 0),
        _ => panic!("final UTF8 codepoint was not found in its owning chunk"),
    }
    drop(reader);
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    for (sequence, text) in [(3, "c".repeat(514)), (4, format!("{}🦀", "d".repeat(511)))] {
        db.connection().execute(
            "INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content) VALUES (?1,?2,'stdout',1,?3)",
            rusqlite::params![attempt, sequence, text],
        )?;
    }
    drop(db);
    let reader = service(root)?;
    let watermark = reader.output_watermark(attempt)?;
    assert_eq!(reader.output_chunk_count_at(attempt, 0, watermark)?, 2);
    let mixed_final = reader.browse_output_at(attempt, 0, 1, None, watermark)?;
    assert!(mixed_final.contains("#3 [stdout] [continued] cc"));
    assert!(!mixed_final.contains("#4 [stdout]"));
    Ok(())
}

fn seed_nul_output(root: &Path, attempt: i64) -> Result<String> {
    let mut content = "BEFORE_NUL\0\0".to_owned();
    content.push_str(&"p".repeat(511 - content.len()));
    content.push_str("éàAFTER_NUL_COPY\0\0");
    content.push_str(&"q".repeat(8191 - content.len()));
    content.push_str("界éSCAN_END\0\0TAIL_AFTER_NUL");
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    for (sequence, stream, text) in [
        (197, "stdout", "LEFT\0\0é界CROSS_"),
        (198, "stderr", "unrelated\0\0warning"),
        (199, "stdout", "RECORD_AFTER"),
        (200, "stdout", content.as_str()),
    ] {
        db.connection().execute(
            "INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content) VALUES (?1,?2,?3,1,?4)",
            rusqlite::params![attempt, sequence, stream, text],
        )?;
    }
    Ok(content)
}

fn verify_nul_chunk_continuity(reader: &Service, attempt: i64, content: &str) -> Result {
    let watermark = reader.output_watermark(attempt)?;
    let chunks = reader.output_chunk_count_at(attempt, 0, watermark)?;
    assert_eq!(chunks, content.len().div_ceil(512));
    let mut reconstructed = String::new();
    for chunk in 0..chunks {
        let page = reader.browse_output_at(attempt, 0, chunk, None, watermark)?;
        assert!(!page.contains('\u{fffd}'), "invalid UTF8 in chunk {chunk}");
        let prefix = if chunk == 0 {
            "\n#200 [stdout] "
        } else {
            "\n#200 [stdout] [continued] "
        };
        let record = page.split_once(prefix).ok_or("missing NUL output row")?.1;
        let record = record.split("\n#").next().unwrap();
        let record = record
            .strip_suffix("\n[continues in next chunk]")
            .unwrap_or(record);
        if chunk == 0 {
            assert!(record.ends_with('é'));
        }
        if chunk == 1 {
            assert!(record.starts_with("àAFTER_NUL_COPY␀␀"));
        }
        reconstructed.push_str(record);
    }
    assert_eq!(reconstructed, content.replace('\0', "␀"));
    Ok(())
}

fn verify_nul_search(reader: &Service, attempt: i64) -> Result {
    let watermark = reader.output_watermark(attempt)?;
    for needle in [
        "AFTER_NUL_COPY",
        "éàAFTER_NUL_COPY",
        "界éSCAN_END",
        "é界CROSS_RECORD_AFTER",
    ] {
        let mut cursor = EvidenceCursor::default();
        let found = loop {
            match reader.search_output(attempt, watermark, needle, cursor)? {
                EvidenceSearch::Found(found, _) => break found,
                EvidenceSearch::Continue(next) => cursor = next,
                EvidenceSearch::Exhausted => panic!("missing NUL suffix {needle:?}"),
            }
        };
        assert!(found.excerpt.contains(needle), "{found:?}");
        assert!(!found.excerpt.contains('\0'));
        assert!(!found.excerpt.contains('\u{fffd}'));
        if needle == "AFTER_NUL_COPY" {
            assert_eq!(found.chunk, 1);
        }
        if needle == "éàAFTER_NUL_COPY" {
            assert_eq!(found.chunk, 0);
        }
        if needle == "界éSCAN_END" {
            assert_eq!(found.chunk, 15);
        }
    }
    Ok(())
}

#[test]
fn attempt_browser_preserves_nul_suffixes_and_utf8_across_byte_chunks() -> Result {
    let scratch = support::sandbox()?;
    scratch.hold_observer()?;
    let root = scratch.path();
    let (id, attempt) = failed_task(root)?;
    verify_utf8_chunk_ownership(root, attempt)?;
    let content = seed_nul_output(root, attempt)?;
    let reader = service(root)?;
    verify_nul_chunk_continuity(&reader, attempt, &content)?;
    verify_nul_search(&reader, attempt)?;
    drop(reader);
    let before_current = evidence_contents(root)?;
    let mut current = terminal(root)?;
    current.screen("NUL current task ready", |s| s.contains("#1 "))?;
    key(&mut current, "\r", "Task details / attempts")?;
    exercise_nul_browser(&mut current, "CURRENT")?;
    quit(&mut current)?;
    assert_eq!(evidence_contents(root)?, before_current);
    let mut writer = service(root)?;
    let resolve_target = target(&mut writer, id)?;
    writer.mark_done(resolve_target, "Reviewed NUL evidence")?;
    drop(writer);
    let before_history = evidence_contents(root)?;
    let mut history = terminal(root)?;
    history.screen("NUL history startup ready", |s| {
        s.contains("No current task") && s.contains("Queue complete.")
    })?;
    open_history(&mut history, "3")?;
    key(&mut history, "\r", "Task details / attempts")?;
    history.send("o")?;
    exercise_nul_browser(&mut history, "HISTORY")?;
    quit(&mut history)?;
    assert_eq!(evidence_contents(root)?, before_history);
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let retained: String = db.connection().query_row(
        "SELECT content FROM attempt_output WHERE attempt_id=?1 AND sequence=200",
        [attempt],
        |row| row.get(0),
    )?;
    assert_eq!(retained.as_bytes(), content.as_bytes());
    Ok(())
}

fn exercise_nul_browser(t: &mut Terminal, view: &str) -> Result {
    let first = t.screen("NUL evidence visible before suffix", |s| {
        evidence_visible(s, "BEFORE_NUL␀␀") && s.contains("chunk 1 / 17")
    })?;
    crate::support::record(
        &format!("{view} NUL OUTPUT FIRST BYTE CHUNK"),
        false,
        &first,
    );
    assert!(!evidence_visible(&first, "AFTER_NUL_COPY"));
    if view == "HISTORY" {
        assert!(first.contains("{/} chunk") && first.contains("Esc close"));
    }
    let keyboard_page = key(t, "}", "àAFTER_NUL_COPY")?;
    crate::support::record(
        &format!("{view} KEYBOARD BROWSE AFTER NUL"),
        false,
        &keyboard_page,
    );
    let selected = keyboard_select(t, &keyboard_page, "AFTER_NUL_COPY", 14)?;
    crate::support::record(
        &format!("{view} KEYBOARD SELECT AFTER NUL"),
        false,
        &selected,
    );
    let copied = copy_key(t, "\r")?;
    println!("{view} KEYBOARD BROWSE COPY {copied:?}");
    assert_eq!(copied, "AFTER_NUL_COPY");
    clear_selection(t, "Task details / attempts")?;
    t.click("Chunk -")?;
    t.screen("mouse returns to first NUL byte chunk", |s| {
        evidence_visible(s, "BEFORE_NUL␀␀") && s.contains("chunk 1 / 17")
    })?;
    t.click("Chunk +")?;
    let mouse_page = t.screen("mouse browses beyond NUL", |s| {
        evidence_visible(s, "àAFTER_NUL_COPY") && s.contains("chunk 2 / 17")
    })?;
    crate::support::record(&format!("{view} MOUSE BROWSE AFTER NUL"), true, &mouse_page);
    copy_nul_suffix_with_mouse(t, &mouse_page, view, "BROWSE")?;
    let before_keyboard_search = key(t, "{", "chunk 1 / 17")?;
    assert!(!evidence_visible(&before_keyboard_search, "AFTER_NUL_COPY"));
    let keyboard_match = find_evidence(t, "", "AFTER_NUL_COPY", "AFTER_NUL_COPY")?;
    crate::support::record(
        &format!("{view} KEYBOARD SEARCH AFTER NUL"),
        true,
        &keyboard_match,
    );
    assert!(keyboard_match.contains("chunk 2 / 17"));
    assert!(evidence_visible(&keyboard_match, "AFTER_NUL_COPY"));
    let selected = keyboard_select(t, &keyboard_match, "AFTER_NUL_COPY", 14)?;
    crate::support::record(
        &format!("{view} KEYBOARD SEARCH SELECTION"),
        true,
        &selected,
    );
    let copied = copy_key(t, "\r")?;
    println!("{view} KEYBOARD SEARCH COPY {copied:?}");
    assert_eq!(copied, "AFTER_NUL_COPY");
    clear_selection(t, "Task details / attempts")?;
    t.click("Chunk -")?;
    t.screen("mouse search starts without the suffix visible", |s| {
        s.contains("chunk 1 / 17") && !evidence_visible(s, "AFTER_NUL_COPY")
    })?;
    let mouse_match = find_evidence(t, "Find output", "AFTER_NUL_COPY", "AFTER_NUL_COPY")?;
    crate::support::record(
        &format!("{view} MOUSE SEARCH AFTER NUL"),
        true,
        &mouse_match,
    );
    assert!(mouse_match.contains("chunk 2 / 17"));
    assert!(evidence_visible(&mouse_match, "AFTER_NUL_COPY"));
    copy_nul_suffix_with_mouse(t, &mouse_match, view, "SEARCH")?;
    let chunk_boundary = find_evidence(t, "Find output", "éàAFTER_NUL_COPY", "éàAFTER_NUL_COPY")?;
    assert!(chunk_boundary.contains("chunk 1 / 17"));
    crate::support::record(
        &format!("{view} UTF8 MATCH LANDS IN CHUNK OWNING FIRST BYTE"),
        true,
        &chunk_boundary,
    );
    let scan_boundary = find_evidence(t, "Find output", "界éSCAN_END", "界éSCAN_END")?;
    crate::support::record(
        &format!("{view} UTF8 SEARCH ACROSS BYTE READ BOUNDARY"),
        true,
        &scan_boundary,
    );
    let joined = find_evidence(
        t,
        "Find output",
        "é界CROSS_RECORD_AFTER",
        "é界CROSS_RECORD_AFTER",
    )?;
    crate::support::record(
        &format!("{view} NUL AND UTF8 SEARCH ACROSS INTERLEAVED RECORDS"),
        true,
        &joined,
    );
    Ok(())
}

fn copy_nul_suffix_with_mouse(t: &mut Terminal, screen: &str, view: &str, path: &str) -> Result {
    let start = screen
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.contains('▏'))
        .find_map(|(row, line)| {
            line.find("AFTER_NUL_COPY")
                .map(|offset| (line[..offset].chars().count(), row))
        })
        .ok_or("NUL suffix only appeared in search field")?;
    let selected = drag_select(
        t,
        start,
        (start.0 + 13, start.1),
        "mouse selects NUL suffix",
    )?;
    crate::support::record(&format!("{view} MOUSE {path} SELECTION"), true, &selected);
    let copied = mouse_copy(t)?;
    println!("{view} MOUSE {path} COPY {copied:?}");
    assert_eq!(copied, "AFTER_NUL_COPY");
    clear_selection(t, "Task details / attempts")?;
    Ok(())
}

#[test]
fn attempt_browser_keeps_output_pages_stable_until_keyboard_or_mouse_refresh() -> Result {
    let scratch = support::sandbox()?;
    scratch.hold_observer()?;
    let root = scratch.path();
    let (writer, run) = running_fixture(root, "Stable historical pages")?;
    for sequence in 1..=161 {
        writer.output(&run, "stdout", &format!("ORIGINAL OUTPUT {sequence:03}"))?;
    }
    let mut t = terminal(root)?;
    t.screen("stable pages current task ready", |s| s.contains("#1 "))?;
    key(&mut t, "\r", "Output page 1 / 3")?;
    let old_page = key(&mut t, ">", "Output page 2 / 3")?;
    assert!(old_page.contains("#81 [stdout] ORIGINAL OUTPUT 081"));
    crate::support::record("BROWSER PAGE BEFORE 80 APPENDS", false, &old_page);
    for sequence in 162..=241 {
        writer.output(&run, "stdout", &format!("APPENDED OUTPUT {sequence:03}"))?;
    }
    let after_append = evidence_contents(root)?;
    // Redraw the page after the appends: scroll one row, then back to its top.
    let page_top = details_top(&old_page);
    t.send("j")?;
    t.screen("page scrolled one row", |s| details_top(s) != page_top)?;
    t.send("\x1b[H")?;
    let stable_page = t.screen("page top after appends", |s| {
        details_top(s) == page_top && s.contains("#81 [stdout] ORIGINAL OUTPUT 081")
    })?;
    crate::support::record("BROWSER PAGE AFTER 80 APPENDS", false, &stable_page);
    assert!(stable_page.contains("Output page 2 / 3"));
    assert!(!stable_page.contains("APPENDED OUTPUT"));
    let older = key(&mut t, ">", "Output page 3 / 3")?;
    assert!(older.contains("#1 [stdout] ORIGINAL OUTPUT 001"));
    let newer = key(&mut t, "<", "Output page 2 / 3")?;
    assert!(newer.contains("#81 [stdout] ORIGINAL OUTPUT 081"));
    let refreshed = key(&mut t, "r", "#241 [stdout] APPENDED OUTPUT 241")?;
    crate::support::record("KEYBOARD REFRESH ADOPTS NEW OUTPUT", false, &refreshed);
    assert!(refreshed.contains("Output page 1 / 4"));
    assert_eq!(evidence_contents(root)?, after_append);
    for sequence in 242..=321 {
        writer.output(&run, "stdout", &format!("MOUSE APPENDED {sequence:03}"))?;
    }
    let after_second_append = evidence_contents(root)?;
    t.click("Refresh")?;
    let mouse_refreshed = t.screen("mouse refresh adopts newest records", |s| {
        s.contains("#321 [stdout] MOUSE APPENDED 321")
    })?;
    crate::support::record("MOUSE REFRESH ADOPTS NEW OUTPUT", true, &mouse_refreshed);
    assert!(mouse_refreshed.contains("Output page 1 / 5"));
    quit(&mut t)?;
    assert_eq!(evidence_contents(root)?, after_second_append);
    Ok(())
}

#[test]
fn attempt_browser_shows_pinned_inputs_after_defaults_and_new_revisions_change() -> Result {
    let scratch = support::sandbox()?;
    scratch.hold_observer()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let mut original = definition("Historical intent");
    original.goal = "Original pinned goal".into();
    original.criteria = vec!["Original pinned criterion".into()];
    original.attempt_limit = Some(7);
    original.timeout_ms = Some(123_000);
    original.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "old-role-0".into(),
        effort: Some("high".into()),
    });
    let id = writer.create(std::slice::from_ref(&original), None, false)?[0];
    writer.set_actor(Actor {
        kind: ActorKind::Ai,
        name: "Evidence AI".into(),
    })?;
    let approval = target(&mut writer, id)?;
    writer.decide(approval, true, "Explicit AI approval")?;
    let expected = target(&mut writer, id)?;
    let run = writer.begin_run(expected, "history-input-token", "history-input-base", false)?;
    let step = writer.start_ai_step(
        &run,
        "execution",
        original.executor.as_ref().unwrap(),
        "pinned-inputs",
        false,
        &TemplateHash::of("fixture"),
    )?;
    let session = step.session.unwrap();
    writer.record_session(&step, "original-provider-session")?;
    writer.finish_step(&step, true, "Historical execution result")?;
    writer.finish_run(
        &run,
        "failed",
        Some("check"),
        "Historical failed outcome",
        None,
    )?;
    let previous_defaults = writer.project_overrides()?;
    let changed_defaults = std::array::from_fn(|index| {
        Some(ModelConfig {
            provider: "codex".into(),
            model: format!("new-default-{index}"),
            effort: Some("xhigh".into()),
        })
    });
    writer.save_project_overrides(&previous_defaults, &changed_defaults)?;
    let mut revised = definition("New ready intent");
    revised.goal = "New ready goal".into();
    revised.executor.clone_from(&changed_defaults[1]);
    revised.attempt_limit = Some(9);
    revised.timeout_ms = Some(999_000);
    let expected = target(&mut writer, id)?;
    writer.revise(expected, &revised, true)?;
    revised.title = "New draft intent".into();
    revised.goal = "New draft goal".into();
    let expected = target(&mut writer, id)?;
    writer.revise(expected, &revised, false)?;
    drop(writer);
    let before = evidence_contents(root)?;
    let mut t = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        110,
        38,
    )?;
    t.screen("current ready revision", |s| s.contains("New ready intent"))?;
    key(&mut t, "\r", "Task details / attempts")?;
    let mut observed = String::new();
    let expected = [
        "Attempt inputs: revision 1",
        &format!("session {session}"),
        "Approval: ready · ai: Evidence AI",
        "Original pinned goal",
        "Original pinned criterion",
        "execution: codex/old-role-0 / high",
        "Attempt limit: 7",
        "Task limit: 2 min 3 s",
        "New ready intent",
        "New draft intent",
    ];
    let mut page = 0;
    let result = scroll_until(
        &mut t,
        "historical inputs page",
        |t| t.send("\x1b[6~"),
        |screen| {
            crate::support::record(&format!("HISTORICAL INPUTS PAGE {page}"), false, screen);
            page += 1;
            observed.push_str(screen);
            expected.iter().all(|text| observed.contains(text))
        },
    );
    for text in expected {
        assert!(
            observed.contains(text),
            "historical inputs missing {text:?}:\n{observed}"
        );
    }
    // Review, validation and remediation are never a task's own setting.
    for role in ["old-role-1", "old-role-2", "old-role-3"] {
        assert!(!observed.contains(role), "{role} in {observed}");
    }
    result?;
    quit(&mut t)?;
    assert_eq!(evidence_contents(root)?, before);
    Ok(())
}

fn running_fixture(
    root: &Path,
    title: &str,
) -> Result<(Service, ktask_rs_mk3::application::execution::Run)> {
    let mut writer = service(root)?;
    let id = writer.create(&[runnable(title)], None, true)?[0];
    let expected = target(&mut writer, id)?;
    let run = writer.begin_run(expected, "test-token", "test-base", false)?;
    Ok((writer, run))
}

#[test]
fn output_usage_survives_restart_and_individual_appends_near_row_limit() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (writer, run) = running_fixture(root, "Count persisted output")?;
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    db.connection().execute(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<98000)
         INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content)
         SELECT ?1,x,'stdout',1,'seed' FROM n",
        [run.attempt],
    )?;
    drop(writer);
    let writer = service(root)?;
    writer.output(&run, "stdout", "é\0")?;
    writer.output(&run, "stdout", "")?;
    for _ in 0..1000 {
        writer.output(&run, "stderr", "row")?;
    }
    let saved: (i64, i64) = db.connection().query_row(
        "SELECT bytes,rows FROM attempt_output_usage WHERE attempt_id=?1",
        [run.attempt],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let actual: (i64, i64) = db.connection().query_row(
        "SELECT coalesce(sum(length(CAST(content AS BLOB))),0),count(*) FROM attempt_output WHERE attempt_id=?1", [run.attempt],
        |row| Ok((row.get(0)?, row.get(1)?)))?;
    assert_eq!(saved, actual);
    assert_eq!(saved, (98_000 * 4 + 3 + 1000 * 3, 99_002));
    db.connection().execute(
        "UPDATE attempt_output SET content=?2 WHERE attempt_id=?1 AND sequence=1",
        rusqlite::params![run.attempt, "é\0"],
    )?;
    db.connection().execute(
        "DELETE FROM attempt_output WHERE attempt_id=?1 AND sequence=2",
        [run.attempt],
    )?;
    drop(writer);
    let writer = service(root)?;
    writer.output(&run, "stdout", "after restart")?;
    let usage: (i64, i64) = db.connection().query_row(
        "SELECT bytes,rows FROM attempt_output_usage WHERE attempt_id=?1",
        [run.attempt],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(usage, (saved.0 - 5 + 13, saved.1));
    Ok(())
}

#[test]
fn live_sqlite_log_selection_survives_new_output_and_mouse_copy() -> Result {
    for (cols, rows, release_over_copy) in [
        (70, 22, false),
        (120, 30, false),
        (70, 22, true),
        (120, 30, true),
    ] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        let (mut writer, run) = running_fixture(root, "Live log selection")?;
        for i in 0..18 {
            writer.output(&run, "stdout", &format!("Persistent line {i:02}"))?;
        }
        writer.output(&run, "stdout", "ANCHOR fixed text for mouse copy")?;
        let mut t = Terminal::open_project(
            env!("CARGO_BIN_EXE_ktask-dev"),
            root,
            &project(root),
            cols,
            rows,
        )?;
        t.screen("SQLite workflow ready", |s| s.contains("╭ Workflow "))?;
        t.send("o")?;
        let before = t.screen("SQLite log ready", |s| s.contains("ANCHOR fixed text"))?;
        assert!(!before.contains("[Copy]"));
        crate::support::record(
            &format!("LIVE SQLITE BEFORE release_over_copy={release_over_copy}"),
            false,
            &before,
        );
        let anchor = location(&before, "ANCHOR fixed text")?;
        let end = (anchor.0 + 11, anchor.1);
        assert!(!highlighted(&t), "selected before the drag");
        if release_over_copy {
            t.send(&format!(
                "\x1b[<0;{};{}M\x1b[<32;{};{}M",
                end.0 + 1,
                end.1 + 1,
                anchor.0 + 1,
                anchor.1 + 1,
            ))?;
            let dragging = t.still("selection spans the output", |_| {
                t.selected_at(anchor.0, anchor.1)
            })?;
            let (col, row) = location(&dragging, "F6 copy")?;
            t.send(&format!("\x1b[<0;{};{}m", col + 1, row + 1))?;
        } else {
            drag(&mut t, anchor, end)?;
        }
        // See `highlighted`: the highlight is not screen text.
        let selected = t.still("SQLite log selected", |_| t.selected_at(anchor.0, anchor.1))?;
        crate::support::record(
            &format!("LIVE SQLITE SELECTED release_over_copy={release_over_copy}"),
            true,
            &selected,
        );
        assert!(
            !t.output_bytes().windows(7).any(|w| w == b"\x1b]52;c;"),
            "Releasing a log drag over Copy must not activate the button"
        );
        let expected = mouse_copy(&mut t)?;
        assert_eq!(expected, "ANCHOR fixed", "{cols}x{rows}");
        // Waiting for the copy's result leaves no input pending: the next wait follows stored
        // output, which a scrolled log may not show, so it counts redraws instead.
        t.screen("copy reported", |s| s.contains("Sent 12 characters"))?;
        let redraws = t.redraw_count();
        for i in 0..8 {
            writer.output(&run, "stdout", &format!("NEW SQLITE OUTPUT {i:02}"))?;
        }
        let updated = t.screen("SQLite output arrived while selected", |s| {
            t.redraw_count() > redraws
                && s.contains("Log · scrolled")
                && t.selected_at(anchor.0, anchor.1)
        })?;
        assert_eq!(location(&updated, "ANCHOR fixed text")?, anchor);
        assert!(t.selected_at(anchor.0, anchor.1));
        assert!(
            writer.snapshot()?.queue[0].attempts[0]
                .logs
                .iter()
                .any(|line| line.contains("NEW SQLITE OUTPUT 07"))
        );
        crate::support::record(
            &format!("LIVE SQLITE UPDATED release_over_copy={release_over_copy}"),
            true,
            &updated,
        );
        assert_eq!(
            mouse_copy(&mut t)?,
            expected,
            "copy changed after log update"
        );
        t.click_action("End Follow")?;
        let latest = t.screen("new SQLite output shown in terminal", |s| {
            s.contains("NEW SQLITE OUTPUT 07") && s.contains("Log · following")
        })?;
        crate::support::record(
            &format!("LIVE SQLITE FOLLOWED release_over_copy={release_over_copy}"),
            true,
            &latest,
        );
        t.send("\x03")?;
        t.finish()?;
    }
    Ok(())
}

#[test]
fn current_log_stays_on_its_rows_when_repair_text_arrives() -> Result {
    use ktask_rs_mk3::application::progress::{Phase, Progress};

    const ANCHOR: &str = "ANCHOR retained log text";
    const BEFORE: &str = "Output before the anchor";
    const AFTER: &str = "Output after the anchor";
    const REVIEW: &str = "The export drops its footer. Restore the footer before writing the file.";
    const CLAIM: &str = "I restored the footer. I also corrected the totals shown for empty groups and confirmed that the export contains every group from the source data, including groups with no recorded values and groups with a zero total.";
    const SUMMARY: &str = "The export drops its final row. Keep the final row and emit one header. The export must still contain the footer and the correct totals for every group, including groups with zero recorded values. Compare the generated report against the source.";

    for (cols, rows) in [(70, 22), (140, 40)] {
        for mouse in [false, true] {
            for stage in ["verify", "review", "validate"] {
                let scratch = support::sandbox()?;
                let root = scratch.path();
                let (mut writer, run) = running_fixture(root, "Read the repair log")?;
                let db = Database::open_in(&root.join("state/ktask-dev"))?;
                let mut progress = Progress {
                    round: 0,
                    phase: match stage {
                        "verify" => Phase::Check,
                        "review" => Phase::Review,
                        _ => Phase::Validate,
                    },
                    context: String::new(),
                    evidence: String::new(),
                    verified_tree: String::new(),
                    why: String::new(),
                };
                writer.save_progress(&run, &progress)?;
                let review = (stage == "review")
                    .then(|| {
                        writer.start_ai_step(
                            &run,
                            "review",
                            &ModelConfig {
                                provider: "codex".into(),
                                model: "fixture-reviewer".into(),
                                effort: None,
                            },
                            "fixture",
                            false,
                            &TemplateHash::of("fixture"),
                        )
                    })
                    .transpose()?;
                for line in [BEFORE, ANCHOR, AFTER] {
                    writer.output(&run, "stdout", line)?;
                }

                let mut t = terminal_at(root, cols, rows)?;
                t.screen("gate visible before its verdict", |s| s.contains("[o Log]"))?;
                let opened = if mouse {
                    t.click("o Log")?;
                    let open = t.screen("log opened by mouse", |s| s.contains(ANCHOR))?;
                    let (x, y) = location(&open, ANCHOR)?;
                    drag(&mut t, (x, y), (x + ANCHOR.len() - 1, y))?;
                    t.still("marked log text selected", |s| {
                        s.contains("Log · scrolled") && t.selected_at(x, y)
                    })?
                } else {
                    t.send("o")?;
                    t.screen("log opened by keyboard", |s| s.contains(ANCHOR))?
                };
                let anchor = location(&opened, ANCHOR)?;
                let assert_log = |t: &Terminal, screen: &str| -> Result {
                    for line in [BEFORE, ANCHOR, AFTER] {
                        assert_eq!(
                            location(screen, line)?,
                            location(&opened, line)?,
                            "{screen}"
                        );
                    }
                    if mouse {
                        assert!(t.selected_at(anchor.0, anchor.1), "{screen}");
                        assert!(
                            t.selected_at(anchor.0 + ANCHOR.len() - 1, anchor.1),
                            "{screen}"
                        );
                    }
                    Ok(())
                };
                support::record(&format!("{stage} before summary"), mouse, &opened);

                if let Some(review) = review {
                    // Review advice is visible during validation. Only the judge starts
                    // a repair round for findings that survive validation.
                    db.connection().execute(
                        "UPDATE attempt_steps SET state='changes_requested',
                         finished_at_ms=started_at_ms,repair_summary=?2 WHERE id=?1",
                        rusqlite::params![review.id, REVIEW],
                    )?;
                    progress.phase = Phase::Validate;
                    writer.save_progress(&run, &progress)?;
                    let advice = t.screen("review advice arrived", |s| {
                        s.contains("The export drops its footer.")
                            && s.contains("footer before writing the file.")
                    })?;
                    assert_log(&t, &advice)?;
                    support::record("review advice during validation", mouse, &advice);
                }
                progress.phase = Phase::Fix;
                progress.round = 1;
                writer.save_progress(&run, &progress)?;
                db.connection().execute(
                    "INSERT INTO repair_rounds(event_id,round,stage,check_name,summary)
                     SELECT id,1,?2,?3,?4 FROM events
                     WHERE attempt_id=?1 AND kind='workflow.progress' AND workflow_key='fix'
                     ORDER BY id DESC LIMIT 1",
                    rusqlite::params![
                        run.attempt,
                        if stage == "verify" {
                            "verify"
                        } else {
                            "validate"
                        },
                        (stage == "verify").then_some("export"),
                        (stage != "verify").then_some(SUMMARY),
                    ],
                )?;
                if stage == "verify" {
                    let pending = t.screen("Verify is waiting for the summary", |s| {
                        s.contains("Repair summary pending.")
                    })?;
                    assert_log(&t, &pending)?;
                    db.connection()
                        .execute("UPDATE repair_rounds SET summary=?1", [SUMMARY])?;
                }
                let summary = t.screen("repair summary arrived", |s| {
                    s.contains("The export drops its final row.")
                        && s.contains("Keep the final row")
                })?;
                assert_eq!(summary.contains("See the log."), cols == 70, "{summary}");
                assert_log(&t, &summary)?;
                support::record(&format!("{stage} with summary"), mouse, &summary);

                writer.output(&run, "stdout", "New output during the repair")?;
                db.connection()
                    .execute("UPDATE repair_rounds SET worker_claim=?1", [CLAIM])?;
                let claim = t.screen("worker claim arrived", |s| {
                    s.contains("Worker claim (unverified): I restored the footer.")
                })?;
                assert_log(&t, &claim)?;
                support::record(&format!("{stage} with claim"), mouse, &claim);
                if mouse {
                    assert_eq!(mouse_copy(&mut t)?, ANCHOR);
                }
                if stage == "verify" {
                    if mouse {
                        t.click("Esc Close")?;
                    } else {
                        t.send("\x1b")?;
                    }
                    let closed = t.screen("closed log shows expanded repair and claim", |s| {
                        !s.contains("╭ Log ·")
                            && s.contains("Compare the generated report")
                            && s.contains("a zero total.")
                    })?;
                    support::record("verify with log closed", mouse, &closed);
                }
                t.send("q")?;
                t.finish()?;
            }
        }
    }
    Ok(())
}
/// Sends `keys` and waits for `text`, which only their result may show: not typed text,
/// a tab label or the global status line.
fn key(t: &mut Terminal, keys: &str, text: &str) -> Result<String> {
    t.send(keys)?;
    t.screen(text, |s| s.contains(text))
}
/// Sends `keys` that close the form or prompt showing `form`, and waits for `text` without
/// it: typed text is visible before the form is applied.
fn submit(t: &mut Terminal, keys: &str, form: &str, text: &str) -> Result<String> {
    t.send(keys)?;
    t.screen(text, |s| !s.contains(form) && s.contains(text))
}
/// Saves a new task whose keys visit both panels of its form: it is saved when neither
/// is open. The title is on screen, in the form, long before that.
fn submit_new_task(t: &mut Terminal, keys: &str, title: &str) -> Result<String> {
    t.send(keys)?;
    t.screen(title, |s| {
        !s.contains("╭ Task settings") && !s.contains("╭ Add task") && s.contains(title)
    })
}
/// Types into the focused field and waits for its value before the cursor.
fn type_field(t: &mut Terminal, text: &str) -> Result<String> {
    key(t, text, &format!("{text}▏"))
}
fn quit(t: &mut Terminal) -> Result {
    t.send("\x03")?;
    t.finish()
}

// The identity and navigation are shared, so waits use text specific to the view.
fn on_current(s: &str) -> bool {
    s.contains("╭ Task brief ") || s.contains("╭ Ready")
}
fn on_queue(s: &str) -> bool {
    s.contains(" total · execution order")
}
fn on_history(s: &str) -> bool {
    s.contains(" total · closed tasks")
}
/// A Queue or History row names the task's state beside its title.
fn row_shows(s: &str, title: &str, state: &str) -> bool {
    s.lines()
        .any(|line| line.contains(title) && line.contains(&format!(" {state} ")))
}
fn close_details(t: &mut Terminal, view: fn(&str) -> bool) -> Result<String> {
    t.send("\x1b")?;
    t.screen("details closed", |s| {
        !s.contains("Task details / attempts") && view(s)
    })
}
/// Closes the current task's details, then visits Queue and returns to Current.
fn switch_away_and_back(t: &mut Terminal) -> Result {
    close_details(t, on_current)?;
    t.send("2")?;
    t.screen("Queue", on_queue)?;
    t.send("1")?;
    t.screen("Current", |s| on_current(s) && s.contains("#1 "))?;
    Ok(())
}
/// Sends `keys` to a fresh terminal once it has drawn, and waits for History.
fn open_history(t: &mut Terminal, keys: &str) -> Result<String> {
    t.screen("startup", |s| s.contains("3 History"))?;
    t.send(keys)?;
    t.screen("History", on_history)
}

// A selection highlight is cell styling that screen text cannot show, and `screen` would
// test the live highlight against the earlier text. These helpers check the highlight's
// state before the input instead, then wait for its change with `still`.
fn highlighted(t: &Terminal) -> bool {
    // A row's byte length bounds its columns, wide characters included.
    t.current_screen()
        .lines()
        .enumerate()
        .any(|(row, line)| (0..line.len()).any(|col| t.selected_at(col, row)))
}
fn drag_select(
    t: &mut Terminal,
    from: (usize, usize),
    to: (usize, usize),
    description: &str,
) -> Result<String> {
    assert!(
        !t.selected_at(from.0, from.1),
        "{description}: selected before the drag"
    );
    drag(t, from, to)?;
    t.still(description, |_| t.selected_at(from.0, from.1))
}
/// Proves earlier input was handled when its result may look like the screen before:
/// handled in order after it, F2 highlights the keyboard selection cursor and Esc clears it.
fn handled(t: &mut Terminal, description: &str) -> Result<String> {
    assert!(!highlighted(t), "{description}: selection already active");
    t.send("\x1bOQ")?;
    t.still(description, |_| highlighted(t))?;
    t.send("\x1b")?;
    t.still(description, |_| !highlighted(t))
}
/// Esc clears the active selection and changes nothing else, so `context` stays visible.
fn clear_selection(t: &mut Terminal, context: &str) -> Result<String> {
    assert!(highlighted(t), "no selection to clear");
    t.send("\x1b")?;
    t.still("selection cleared", |s| {
        s.contains(context) && !highlighted(t)
    })
}
/// Scrolls until `done` accepts a screen; every step must move the content.
fn scroll_until(
    t: &mut Terminal,
    description: &str,
    scroll: impl Fn(&mut Terminal) -> Result,
    mut done: impl FnMut(&str) -> bool,
) -> Result<String> {
    let mut screen = t.still(description, |_| true)?;
    for _ in 0..24 {
        if done(&screen) {
            return Ok(screen);
        }
        scroll(t)?;
        let previous = screen;
        screen = t.screen(description, |s| s != previous)?;
    }
    Err(format!("{description}: not reached after scrolling:\n{screen}").into())
}

fn find_evidence(t: &mut Terminal, field: &str, query: &str, expected: &str) -> Result<String> {
    if field.is_empty() {
        t.send("/")?;
    } else {
        t.click(field)?;
    }
    // Type first, prove the typing was handled, then search: the guarded wait below then
    // compares against the screen with the query typed, so a match the previous search
    // left on screen cannot pass for this one.
    t.send(&format!("\x01{query}"))?;
    handled(t, "query typed")?;
    t.send("\r")?;
    let rendered_query = format!("{query}▏");
    for _ in 0..128 {
        let screen = t.screen("evidence search result or bounded continuation", |s| {
            s.contains(&rendered_query)
                && (match_shown(s) && evidence_visible(s, expected)
                    || evidence_visible(s, "Search continues")
                    || evidence_visible(s, "No matching evidence recorded"))
        })?;
        if evidence_visible(&screen, expected) {
            return Ok(screen);
        }
        if !screen.contains("Search continues") {
            return Err(format!("search {query:?} did not find {expected:?}:\n{screen}").into());
        }
        // Each continuation may look the same as the one before.
        t.send("\r")?;
        handled(t, "search continued")?;
    }
    Err(format!("search {query:?} did not finish its bounded scan").into())
}

/// A match shows its "Match:" excerpt, or scrolls the details from their "Attempt" header
/// to the matching record.
fn match_shown(screen: &str) -> bool {
    screen.contains("Match: ")
        || !details_top(screen).is_some_and(|line| line.starts_with("│Attempt "))
}
/// The first row inside the details dialog.
fn details_top(screen: &str) -> Option<String> {
    screen
        .lines()
        .skip_while(|line| !line.contains("Task details / attempts"))
        .nth(1)
        .map(str::to_owned)
}

fn evidence_visible(screen: &str, text: &str) -> bool {
    // The query field itself is not proof of a search result.
    screen
        .lines()
        .filter(|line| !line.contains('▏'))
        .any(|line| line.contains(text))
}

fn numbered_transcript(label: &str, minimum_bytes: usize) -> String {
    let mut text = String::new();
    let mut line = 0;
    while text.len() < minimum_bytes {
        text.push_str(&format!(
            "{label} TRANSCRIPT LINE {line:06} retained evidence\n"
        ));
        line += 1;
    }
    text
}

fn transcript_body(screen: &str) -> Result<String> {
    let title = location(screen, "Task details / attempts")?;
    let field = location(screen, "Find transcript")?;
    Ok(screen
        .lines()
        .skip(title.1 + 1)
        .take(field.1 - title.1 - 1)
        .collect::<Vec<_>>()
        .join("\n"))
}

fn scroll_transcript(t: &mut Terminal, baseline: &str, rows: usize, mouse: bool) -> Result<String> {
    let baseline_body = transcript_body(baseline)?;
    let expected_top = baseline_body
        .lines()
        .nth(rows)
        .ok_or("scroll baseline too short")?;
    if mouse {
        assert_eq!(rows, 8);
        t.click("Down")?;
    } else {
        t.send(&"j".repeat(rows))?;
    }
    let scrolled = t.screen("transcript scroll changes the exact visible top row", |s| {
        transcript_body(s).is_ok_and(|body| body.lines().next() == Some(expected_top))
    })?;
    let scrolled_body = transcript_body(&scrolled)?;
    assert_ne!(scrolled_body, baseline_body);
    assert!(
        scrolled_body
            .lines()
            .next()
            .unwrap()
            .contains("TRANSCRIPT LINE")
    );
    Ok(scrolled)
}

fn restore_transcript(
    t: &mut Terminal,
    expected_body: &str,
    action: impl FnOnce(&mut Terminal) -> Result,
) -> Result<String> {
    action(t)?;
    t.screen("exact transcript body restored", |s| {
        transcript_body(s).is_ok_and(|body| body == expected_body)
    })
}

fn keyboard_select(t: &mut Terminal, screen: &str, needle: &str, length: usize) -> Result<String> {
    let start = location(screen, needle)?;
    let title = location(screen, "Task details / attempts")?;
    let body = (title.0 - 1, title.1 + 1);
    assert!(
        !t.selected_at(start.0, start.1),
        "{needle} selected before F2"
    );
    t.send(&format!(
        "\x1bOQ{}{}{}",
        "\x1b[B".repeat(start.1 - body.1),
        "\x1b[C".repeat(start.0 - body.0),
        "\x1b[1;2C".repeat(length - 1)
    ))?;
    // See `highlighted`: the highlight is not screen text.
    t.still("keyboard selected evidence without mouse selection", |_| {
        t.selected_at(start.0, start.1)
    })
}

fn evidence_contents(root: &Path) -> Result<Vec<Vec<String>>> {
    [
        "tasks",
        "task_revisions",
        "revision_models",
        "acceptance_criteria",
        "task_links",
        "attempts",
        "attempt_progress",
        "attempt_steps",
        "criterion_results",
        "model_calls",
        "ai_sessions",
        "escalations",
        "attempt_output",
        "artifacts",
        "events",
        "execution_sessions",
    ]
    .iter()
    .map(|table| table_contents(root, table))
    .collect()
}

fn table_contents(root: &Path, table: &str) -> Result<Vec<String>> {
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    contents_in(db.connection(), table)
}

fn contents_in(connection: &rusqlite::Connection, table: &str) -> Result<Vec<String>> {
    let mut stmt = connection.prepare(&format!("SELECT * FROM {table}"))?;
    let count = stmt.column_count();
    Ok(stmt
        .query_map([], |row| {
            (0..count)
                .map(|i| {
                    row.get::<_, rusqlite::types::Value>(i)
                        .map(|v| format!("{v:?}"))
                })
                .collect::<rusqlite::Result<Vec<_>>>()
                .map(|v| v.join("|"))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}
fn attempts_contents(root: &Path) -> Result<Vec<String>> {
    table_contents(root, "attempts")
}
fn storage_contents(root: &Path) -> Result<Vec<Vec<String>>> {
    let mut db = Database::open_in(&root.join("state/ktask-dev"))?;
    let snapshot = db.connection_mut().transaction()?;
    let tables = snapshot
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tables
        .iter()
        .map(|name| contents_in(&snapshot, name))
        .collect()
}

fn failed_task(root: &Path) -> Result<(i64, i64)> {
    let mut service = service(root)?;
    let mut d = definition("Failed current");
    d.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "fixture-model".into(),
        effort: Some("high".into()),
    });
    let id = service.create(&[d], None, true)?[0];
    let target = target(&mut service, id)?;
    let run = service.begin_run(
        target,
        &format!("fixture-token-{id}"),
        "fixture-base",
        false,
    )?;
    service.output(&run, "stderr", "Check failed: transcript evidence")?;
    for role in ["review", "validation"] {
        let model = ModelConfig {
            provider: "codex".into(),
            model: "fixture-model".into(),
            effort: None,
        };
        let step = service.start_ai_step(
            &run,
            role,
            &model,
            "fixture",
            false,
            &TemplateHash::of("fixture"),
        )?;
        service.criterion(&run, &step, 1, false, &format!("{role} criterion evidence"))?;
        service.finish_step(&step, false, &format!("{role} structured finding"))?;
    }
    service.finish_run(
        &run,
        "failed",
        Some("check"),
        "Failed check with review finding",
        None,
    )?;
    Ok((id, run.attempt))
}

/// A failed task the owner stopped: Pending again, its failed attempt kept.
fn stopped_failure(root: &Path) -> Result<i64> {
    let (id, _) = failed_task(root)?;
    let mut service = service(root)?;
    let failed = target(&mut service, id)?;
    service.stop_task(failed, "Plan it differently")?;
    Ok(id)
}

fn confirm_storage_cleanup_mouse(
    terminal: &mut Terminal,
    root: &Path,
    task_id: i64,
    attempt_id: i64,
    artifact: &Path,
) -> Result {
    terminal.click("Apply")?;
    let confirmation = terminal.screen("mouse irreversible cleanup confirmation", |s| {
        s.contains("Delete stored evidence?")
            && s.contains("This cannot be undone")
            && s.contains("Delete evidence")
            && s.contains("Enter / Ctrl-S: delete evidence")
            && s.contains(&format!("Task #{task_id} attempt #{attempt_id}"))
    })?;
    crate::support::record("RETENTION MOUSE CONFIRMATION SCREEN", true, &confirmation);
    assert!(artifact.exists());
    terminal.click("Cancel")?;
    terminal.screen("mouse cleanup cancelled", |s| {
        !s.contains("Delete stored evidence?") && s.contains("Storage: task output")
    })?;
    assert!(artifact.exists());
    assert!(!service(root)?.task(task_id)?.unwrap().attempts[0].output_pruned);
    terminal.click_action("k Storage")?;
    terminal.screen("mouse cleanup preview reopened", |s| {
        s.contains(&format!("Task #{task_id} attempt #{attempt_id}"))
    })?;
    terminal.click("Save policy")?;
    terminal.click("Apply")?;
    terminal.screen("mouse cleanup reconfirmed", |s| {
        s.contains("Delete stored evidence?")
    })?;
    terminal.click("Delete evidence")?;
    Ok(())
}

fn confirm_storage_cleanup_keyboard(
    terminal: &mut Terminal,
    root: &Path,
    task_id: i64,
    attempt_id: i64,
) -> Result {
    terminal.send("\x13")?;
    let confirmation = terminal.screen("keyboard cleanup confirmation", |s| {
        s.contains("Delete stored evidence?")
            && s.contains("This cannot be undone")
            && s.contains("Delete evidence")
            && s.contains("Enter / Ctrl-S: delete evidence")
    })?;
    crate::support::record(
        "RETENTION KEYBOARD CONFIRMATION SCREEN",
        false,
        &confirmation,
    );
    assert!(!service(root)?.task(task_id)?.unwrap().attempts[0].output_pruned);
    terminal.send("\x1b")?;
    terminal.screen("keyboard cleanup cancelled", |s| {
        !s.contains("Delete stored evidence?") && s.contains("Storage: task output")
    })?;
    assert!(!service(root)?.task(task_id)?.unwrap().attempts[0].output_pruned);
    terminal.send("k")?;
    terminal.screen("keyboard cleanup preview reopened", |s| {
        s.contains(&format!("Task #{task_id} attempt #{attempt_id}"))
    })?;
    terminal.send("\t \x13")?;
    terminal.screen("keyboard cleanup reconfirmed", |s| {
        s.contains("Delete stored evidence?")
    })?;
    terminal.send("\x13")?;
    Ok(())
}

#[test]
fn retention_preview_apply_and_history_are_real_in_cli_and_pty() -> Result {
    use std::os::unix::fs::symlink;
    use std::process::Command;
    let scratch = support::sandbox()?;
    // The previews count the instance's files. No planner is configured, so an observer
    // would only put off the reviews of the new tasks, adding its own files and a write to
    // the database whenever it got to them.
    scratch.hold_observer()?;
    let root = scratch.path();
    support::empty_repository(&project(root))?;
    let (closed_id, closed_attempt) = failed_task(root)?;
    let mut service = service(root)?;
    assert!(service.storage_preview()?.candidates.is_empty()); // unresolved failure
    let closed_target = target(&mut service, closed_id)?;
    service.mark_done(closed_target, "Reviewed failure")?;
    let artifact_dir = root.join(format!("state/ktask-dev/evidence/attempt-{closed_attempt}"));
    fs::create_dir_all(&artifact_dir)?;
    fs::write(artifact_dir.join("step-777.log"), "transcript evidence")?;
    let project_file = root.join("project-secret.txt");
    fs::write(&project_file, "project files must survive")?;
    symlink(&project_file, artifact_dir.join("step-778.log"))?;
    drop(service);
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    for (relative, size) in [
        (
            format!("evidence/attempt-{closed_attempt}/step-777.log"),
            19,
        ),
        (
            format!("evidence/attempt-{closed_attempt}/step-778.log"),
            26,
        ),
    ] {
        db.connection().execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'check','text/plain',?2,?3,1)", rusqlite::params![closed_attempt,relative,size])?;
    }
    drop(db);
    let mut service = self::service(root)?;
    let configured = |title| {
        let mut d = definition(title);
        d.executor = Some(ModelConfig {
            provider: "codex".into(),
            model: "fixture-model".into(),
            effort: None,
        });
        d
    };
    let expected = service.retention_policy()?;
    service.set_retention(expected, 0)?;
    let preview = service.storage_preview()?;
    assert_eq!(preview.candidates.len(), 1);
    assert_eq!(preview.candidates[0].attempt_id, closed_attempt);
    assert_eq!(preview.candidates[0].artifacts, 2);
    assert!(preview.reclaimable_bytes > 0);
    let live_id = service.create(&[configured("Unresolved failure")], None, true)?[0];
    let live_target = target(&mut service, live_id)?;
    let run = service.begin_run(live_target, "retention-live-token", "fixture-base", false)?;
    assert!(service.storage_preview()?.deferred_for_live_work);
    service.output(&run, "stderr", "unresolved evidence")?;
    service.finish_run(&run, "failed", Some("check"), "Keep live evidence", None)?;
    let unresolved_id = live_id;
    let unresolved_attempt = run.attempt;
    assert_eq!(service.task(unresolved_id)?.unwrap().status, "failed");
    drop(service);

    let cli = |args: &[&str]| -> Result<serde_json::Value> {
        let output = Command::new(env!("CARGO_BIN_EXE_ktask-dev"))
            .env_clear()
            .env("HOME", root)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_RUNTIME_DIR", root.join("runtime"))
            .env("TMPDIR", root)
            .current_dir(project(root))
            .arg("--json")
            .args(args)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    // A reader can delay SQLite's checkpoint during cleanup. Show the settled file
    // allocation when the owner opens the storage preview again after that cleanup.
    let checkpoint_cleanup = || -> Result {
        let db = rusqlite::Connection::open(root.join("state/ktask-dev/ktask.sqlite3"))?;
        let checkpoint: (i64, i64, i64) =
            db.query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        assert_eq!(checkpoint, (0, 0, 0), "cleanup WAL was not truncated");
        Ok(())
    };
    let before = cli(&["storage"])?;
    assert_eq!(
        before["data"]["preview"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut t = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        110,
        42,
    )?;
    t.screen("mouse Config navigation", |s| s.contains("9 Config"))?;
    t.click("9 Config")?;
    let config = t.screen("Config storage button", |s| {
        s.contains("Storage: task output")
    })?;
    crate::support::record("RETENTION CONFIG SCREEN", true, &config);
    t.click_action("k Storage")?;
    let modal = t.screen("Storage retention preview", |s| {
        s.contains("eligible:") && !s.contains("step")
    })?;
    crate::support::record("RETENTION PREVIEW SCREEN", true, &modal);
    assert!(modal.contains(&format!("Task #{closed_id} attempt #{closed_attempt}")));
    // The recorded screen reads allocation as zeros, so the number is compared here: it is
    // what the file system gives the database, which changes only at a checkpoint.
    let database = fs::metadata(root.join("state/ktask-dev/ktask.sqlite3"))?;
    assert_eq!(
        shown_bytes(&modal, "│SQLite: ")?,
        std::os::unix::fs::MetadataExt::blocks(&database) * 512,
        "{modal}"
    );
    t.click("Apply")?;
    let mouse_saved = t.screen("mouse policy saved", |s| {
        s.contains("Project configuration saved")
    })?;
    crate::support::record("RETENTION MOUSE POLICY SAVED SCREEN", true, &mouse_saved);
    assert_eq!(self::service(root)?.retention_policy()?.days, 0);
    assert!(artifact_dir.join("step-777.log").exists());
    t.click_action("k Storage")?;
    let mouse_cleanup = t.screen("mouse cleanup preview", |s| {
        s.contains(&format!("Task #{closed_id} attempt #{closed_attempt}"))
    })?;
    crate::support::record(
        "RETENTION MOUSE CLEANUP PREVIEW SCREEN",
        true,
        &mouse_cleanup,
    );
    t.click("Save policy")?;
    let apply_choice = t.screen("Apply preview choice", |s| s.contains("Apply preview"))?;
    crate::support::record("RETENTION MOUSE CHOICE SCREEN", true, &apply_choice);
    confirm_storage_cleanup_mouse(
        &mut t,
        root,
        closed_id,
        closed_attempt,
        &artifact_dir.join("step-777.log"),
    )?;
    let applied = t.screen("Cleaned one attempt", |s| s.contains("Cleaned 1 attempt"))?;
    crate::support::record("RETENTION APPLIED SCREEN", true, &applied);
    checkpoint_cleanup()?;
    t.click_action("k Storage")?;
    let repeated = t.screen("Storage retention repeated preview", |s| {
        s.contains("eligible: 0 bytes")
    })?;
    crate::support::record("RETENTION REPEAT SCREEN", true, &repeated);
    t.click("Cancel")?;
    t.screen("mouse storage cancelled", |s| {
        !s.contains("Retain completed attempts") && s.contains("Storage: task output")
    })?;
    quit(&mut t)?;
    let after = cli(&["storage", "--apply"])?;
    assert!(
        after["data"]["preview"]["candidates"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fs::read_to_string(project_file)?,
        "project files must survive"
    );
    assert!(
        !artifact_dir.exists(),
        "pruned attempt left empty evidence directories"
    );
    let mut service = self::service(root)?;
    assert!(service.task(closed_id)?.unwrap().attempts[0].output_pruned);
    assert!(!service.task(unresolved_id)?.unwrap().attempts[0].output_pruned);
    assert!(!service.task(live_id)?.unwrap().attempts[0].output_pruned);
    assert!(
        service
            .browse_transcript(closed_attempt, 0, 0, &root.join("state/ktask-dev"))?
            .contains("PRUNED:")
    );
    assert_eq!(
        unresolved_attempt,
        service.task(unresolved_id)?.unwrap().attempts[0].id
    );
    let unresolved_target = target(&mut service, unresolved_id)?;
    service.mark_done(unresolved_target, "Resolved after review")?;
    drop(service);
    let mut keyboard = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        110,
        42,
    )?;
    keyboard.send("9")?;
    keyboard.screen("keyboard Config", |s| s.contains("Storage: task output"))?;
    keyboard.send("k")?;
    let keyboard_preview = keyboard.screen("keyboard cleanup preview", |s| {
        s.contains(&format!(
            "Task #{unresolved_id} attempt #{unresolved_attempt}"
        ))
    })?;
    crate::support::record(
        "RETENTION KEYBOARD PREVIEW SCREEN",
        false,
        &keyboard_preview,
    );
    keyboard.send("\t ")?;
    let keyboard_choice =
        keyboard.screen("keyboard apply choice", |s| s.contains("< Apply preview >"))?;
    crate::support::record("RETENTION KEYBOARD CHOICE SCREEN", false, &keyboard_choice);
    confirm_storage_cleanup_keyboard(&mut keyboard, root, unresolved_id, unresolved_attempt)?;
    let keyboard_applied = keyboard.screen("keyboard cleanup applied", |s| {
        s.contains("Cleaned 1 attempt")
    })?;
    crate::support::record(
        "RETENTION KEYBOARD APPLIED SCREEN",
        false,
        &keyboard_applied,
    );
    keyboard.send("3")?;
    keyboard.screen("pruned History", on_history)?;
    key(&mut keyboard, "\r", "Task details / attempts")?;
    keyboard.send("o")?;
    let pruned_history = keyboard.screen("pruned output in History", |s| {
        s.contains("PRUNED: stored output")
    })?;
    crate::support::record("RETENTION PRUNED HISTORY SCREEN", false, &pruned_history);
    keyboard.click("Close")?;
    keyboard.send("9")?;
    keyboard.screen("policy Config", |s| {
        !s.contains("Task details / attempts") && s.contains("Storage: task output")
    })?;
    checkpoint_cleanup()?;
    keyboard.send("k")?;
    keyboard.screen("policy form", |s| s.contains("Retain completed attempts"))?;
    keyboard.send("\x015")?;
    let edited_policy = keyboard.screen("policy edited", |s| s.contains("5▏"))?;
    crate::support::record("RETENTION POLICY EDIT SCREEN", true, &edited_policy);
    keyboard.send("\x13")?;
    let saved_policy = keyboard.screen("policy saved", |s| {
        s.contains("Project configuration saved")
    })?;
    crate::support::record("RETENTION POLICY SAVED SCREEN", true, &saved_policy);
    quit(&mut keyboard)?;
    assert!(self::service(root)?.task(unresolved_id)?.unwrap().attempts[0].output_pruned);
    assert_eq!(self::service(root)?.retention_policy()?.days, 5);
    let policy = cli(&[
        "retention",
        "7",
        "--max-bytes",
        "2097152",
        "--max-files",
        "250",
        "--if-version",
        "3",
    ])?;
    assert_eq!(
        (
            &policy["data"]["retention"]["days"],
            &policy["data"]["retention"]["max_bytes"],
            &policy["data"]["retention"]["max_files"],
        ),
        (
            &serde_json::json!(7),
            &serde_json::json!(2097152),
            &serde_json::json!(250),
        )
    );
    Ok(())
}

#[test]
fn storage_budget_fields_persist_and_validate_by_mouse_and_keyboard_in_real_pty() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let _service = service(root)?;
    let mut mouse = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        120,
        42,
    )?;
    mouse.screen("mouse current loaded", |s| s.contains("9 Config"))?;
    mouse.click("9 Config")?;
    mouse.screen("mouse config loaded", |s| {
        s.contains("Storage: task output")
    })?;
    mouse.click_action("k Storage")?;
    let opened = mouse.screen("mouse storage budget fields", |s| {
        s.contains("Maximum allocated bytes") && s.contains("Maximum files and directories")
    })?;
    crate::support::record("MOUSE STORAGE BUDGET FORM", true, &opened);
    mouse.click("Maximum allocated bytes")?;
    mouse.send("\x01bad")?;
    mouse.click("Apply")?;
    let invalid = mouse.screen("mouse invalid byte budget", |s| {
        s.contains("Bytes must be an integer")
    })?;
    crate::support::record("MOUSE INVALID BYTE BUDGET", true, &invalid);
    mouse.click("Maximum allocated bytes")?;
    mouse.send("\x012097152")?;
    mouse.click("Maximum files and directories")?;
    mouse.send("\x01500")?;
    mouse.click("Apply")?;
    mouse.screen("mouse budget saved", |s| {
        s.contains("Project configuration saved")
    })?;
    assert_eq!(
        (
            service(root)?.retention_policy()?.max_bytes,
            service(root)?.retention_policy()?.max_files
        ),
        (2_097_152, 500)
    );
    mouse.click_action("k Storage")?;
    let reopened = mouse.screen("mouse saved budgets reopened", |s| {
        s.contains("2097152") && s.contains("500")
    })?;
    crate::support::record("MOUSE SAVED BUDGETS", true, &reopened);
    mouse.click("Cancel")?;
    quit(&mut mouse)?;

    let mut keyboard = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        105,
        32,
    )?;
    keyboard.screen("keyboard current loaded", |s| s.contains("9 Config"))?;
    keyboard.send("9")?;
    keyboard.screen("keyboard config loaded", |s| {
        s.contains("Storage: task output")
    })?;
    keyboard.send("k")?;
    keyboard.screen("keyboard storage budget fields", |s| {
        s.contains("Maximum allocated bytes") && s.contains("Maximum files and directories")
    })?;
    keyboard.send("\t\t\x013145728\t\x01600\x13")?;
    let saved = keyboard.screen("keyboard budget saved", |s| {
        s.contains("Project configuration saved")
    })?;
    crate::support::record("KEYBOARD SAVED BUDGETS", false, &saved);
    assert_eq!(
        (
            service(root)?.retention_policy()?.max_bytes,
            service(root)?.retention_policy()?.max_files
        ),
        (3_145_728, 600)
    );
    keyboard.send("k")?;
    let reopened = keyboard.screen("keyboard saved budgets reopened", |s| {
        s.contains("╭ Storage retention") && s.contains("3145728") && s.contains("600")
    })?;
    crate::support::record("KEYBOARD REOPENED BUDGETS", false, &reopened);
    keyboard.send("\t\t\t\x01bad\x13")?;
    let invalid = keyboard.screen("keyboard invalid file budget", |s| {
        s.contains("Files must be an integer")
    })?;
    crate::support::record("KEYBOARD INVALID FILE BUDGET", false, &invalid);
    keyboard.send("\x1b")?;
    fs::write(
        root.join("state/ktask-dev/runner.log"),
        vec![b'x'; 4 * 1024 * 1024],
    )?;
    keyboard.send("k")?;
    let capacity = keyboard.screen("keyboard protected capacity status", |s| {
        s.contains("WORK PAUSED AT CAPACITY") && s.contains("RESERVE")
    })?;
    crate::support::record("KEYBOARD CAPACITY STATUS", false, &capacity);
    quit(&mut keyboard)?;
    Ok(())
}

/// The byte count a storage preview shows after `label`.
fn shown_bytes(screen: &str, label: &str) -> Result<u64> {
    let (_, value) = screen
        .split_once(label)
        .ok_or_else(|| format!("{label} is not shown:\n{screen}"))?;
    let digits = value.find(|c: char| !c.is_ascii_digit()).unwrap_or(0);
    Ok(value[..digits].parse()?)
}

/// The allocation a storage preview shows depends on the file system, which gives a
/// directory, a link or a short file blocks or none. Recorded screens read alike on all.
#[test]
fn recorded_storage_previews_read_alike_whatever_the_file_system_allocates() {
    let none = support::normalise::Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    let preview = |total, eligible, protected, database, wal, logs, evidence| {
        format!(
            "│Retained: 97 logical bytes · eligible: 78 bytes in 1 attempt(s)             │\n\
             │Allocated: {total} bytes in 18 files/directories · eligible files: {eligible} ·   │\n\
             │reusable SQLite: 4096 · protected: {protected} bytes                            │\n\
             │SQLite: {database} · WAL: {wal} · runner logs: {logs} · evidence: {evidence} · directories: 7│\n"
        )
    };
    let read = |screen: String| support::normalise::normalise(&screen, &none);
    let one = read(preview(1024000, 4096, 1019904, 974848, 8192, 0, 8192));
    let other = read(preview(1052672, 8192, 1044480, 974848, 4096, 0, 4096));
    assert_eq!(one, other);
    // What is counted rather than allocated stays, and so does an empty WAL.
    assert_eq!(
        one,
        "│Retained: 97 logical bytes · eligible: 78 bytes in 1 attempt(s)             │\n\
         │Allocated: 0000000 bytes in 18 files/directories · eligible files: 0000 ·   │\n\
         │reusable SQLite: 4096 · protected: 0000000 bytes                            │\n\
         │SQLite: 000000 · WAL: 0000 · runner logs: 0 · evidence: 0000 · directories: 7│\n"
    );
}

fn drain_empty_evidence(service: &mut Service, evidence: &Path) -> Result {
    for _ in 0..20 {
        if fs::read_dir(evidence)?.count() == 0 {
            return Ok(());
        }
        let pending = service.storage_preview()?;
        service.cleanup_storage(&pending)?;
    }
    assert_eq!(
        fs::read_dir(evidence)?.count(),
        0,
        "cleanup did not converge"
    );
    Ok(())
}

#[test]
fn repeated_retention_removes_files_and_empty_directories_but_preserves_unresolved_evidence()
-> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let state = root.join("state/ktask-dev");
    let evidence = state.join("evidence");
    let mut service = self::service(root)?;
    let policy = service.retention_policy()?;
    service.set_retention(policy, 0)?;
    drop(service);
    // The second cycle starts from the sweep position the first one left behind. Bounded
    // passes over a long history are proven by the retention unit tests.
    for cycle in 0..2 {
        let mut last_attempt = (0, 0);
        for _ in 0..2 {
            let (task, attempt) = failed_task(root)?;
            let mut service = self::service(root)?;
            let target = target(&mut service, task)?;
            service.mark_done(target, "Closed after review")?;
            drop(service);
            let db = Database::open_in(&state)?;
            let steps = db
                .connection()
                .prepare("SELECT id FROM attempt_steps WHERE attempt_id=?1 ORDER BY id")?
                .query_map([attempt], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let artifact_step = steps[0];
            let empty_step = steps[1];
            last_attempt = (attempt, empty_step);
            let directory = evidence.join(format!("attempt-{attempt}/step-{artifact_step}"));
            fs::create_dir_all(&directory)?;
            let transcript = directory.join("file-1-0");
            fs::write(&transcript, "recorded evidence")?;
            // A rejected publication can leave a step directory with no artifact row.
            fs::create_dir(evidence.join(format!("attempt-{attempt}/step-{empty_step}")))?;
            db.connection().execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'check','text/plain',?2,17,1)", rusqlite::params![attempt,format!("evidence/attempt-{attempt}/step-{artifact_step}/file-1-0")])?;
        }
        let mut service = self::service(root)?;
        let preview = service.storage_preview()?;
        assert_eq!(preview.candidates.len(), 2, "cycle {cycle}");
        service.cleanup_storage(&preview)?;
        drain_empty_evidence(&mut service, &evidence)?;
        println!(
            "cycle {cycle}: evidence entries after pruning={}",
            fs::read_dir(&evidence)?.count()
        );
        assert_eq!(
            fs::read_dir(&evidence)?.count(),
            0,
            "cycle {cycle}: evidence files or directories remain"
        );
        // A crash may leave empty publication directories after the artifact
        // metadata has already been pruned. The next empty preview still sweeps.
        let interrupted = evidence.join(format!(
            "attempt-{}/step-{}",
            last_attempt.0, last_attempt.1
        ));
        fs::create_dir_all(&interrupted)?;
        let empty_preview = service.storage_preview()?;
        assert!(empty_preview.candidates.is_empty());
        service.cleanup_storage(&empty_preview)?;
        drain_empty_evidence(&mut service, &evidence)?;
        println!(
            "cycle {cycle}: evidence entries after interrupted publication cleanup={}",
            fs::read_dir(&evidence)?.count()
        );
        assert_eq!(
            fs::read_dir(&evidence)?.count(),
            0,
            "cycle {cycle}: interrupted publication remained"
        );
    }
    let mut service = self::service(root)?;
    let task = service.create(&[runnable("Paused success")], None, true)?[0];
    let start = target(&mut service, task)?;
    let run = service.begin_run(start, "success-token", "fixture-base", false)?;
    service.finish_run(&run, "paused", None, "Paused for later work", None)?;
    let transcript = evidence.join(format!("attempt-{}/step-999.log", run.attempt));
    fs::create_dir_all(transcript.parent().unwrap())?;
    fs::write(&transcript, "retained while paused")?;
    let db = Database::open_in(&state)?;
    db.connection().execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'paused check','text/plain',?2,21,1)", rusqlite::params![run.attempt,format!("evidence/attempt-{}/step-999.log",run.attempt)])?;
    assert!(service.storage_preview()?.deferred_for_live_work);
    assert!(transcript.exists());
    let resume = target(&mut service, task)?;
    let resumed = service.begin_run(resume, "unused", "fixture-base", false)?;
    assert_eq!(resumed.attempt, run.attempt);
    service.finish_run(&resumed, "succeeded", None, "Successful after resume", None)?;
    let preview = service.storage_preview()?;
    assert_eq!(preview.candidates.len(), 1);
    service.cleanup_storage(&preview)?;
    drain_empty_evidence(&mut service, &evidence)?;
    println!(
        "pause/resume success: evidence entries={}",
        fs::read_dir(&evidence)?.count()
    );
    assert_eq!(fs::read_dir(&evidence)?.count(), 0);
    drop(service);
    let (unresolved, attempt) = failed_task(root)?;
    let preserved = evidence.join(format!("attempt-{attempt}/step-3"));
    fs::create_dir_all(&preserved)?;
    fs::write(preserved.join("keep"), "historical failure")?;
    let mut service = self::service(root)?;
    let preview = service.storage_preview()?;
    assert!(preview.candidates.is_empty());
    service.cleanup_storage(&preview)?;
    assert_eq!(
        fs::read_to_string(preserved.join("keep"))?,
        "historical failure"
    );
    assert_eq!(service.task(unresolved)?.unwrap().status, "failed");
    Ok(())
}

#[test]
fn storage_preview_handles_more_sibling_directories_than_open_descriptors() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let _service = service(root)?;
    let evidence = root.join("state/ktask-dev/evidence");
    for index in 0..300 {
        fs::create_dir_all(evidence.join(format!("attempt-{index}/step-1")))?;
    }
    let mut command = std::process::Command::new("prlimit");
    command
        .env_clear()
        .env("HOME", root)
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("TMPDIR", root)
        .current_dir(project(root))
        .args([
            "--nofile=64:64",
            "--",
            env!("CARGO_BIN_EXE_ktask-dev"),
            "--json",
            "storage",
        ]);
    let output = command.output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert!(
        response["data"]["preview"]["directory_entries"]
            .as_i64()
            .unwrap()
            >= 600
    );
    Ok(())
}

#[test]
fn substituted_step_entries_do_not_block_later_empty_attempts() -> Result {
    use std::os::unix::fs::symlink;
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let state = root.join("state/ktask-dev");
    let mut service = self::service(root)?;
    let policy = service.retention_policy()?;
    service.set_retention(policy, 0)?;
    drop(service);
    let outside = root.join("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("keep"), "unrelated")?;
    let mut entries = Vec::new();
    for index in 0..3 {
        let (task, attempt) = failed_task(root)?;
        let mut service = self::service(root)?;
        let target = target(&mut service, task)?;
        service.mark_done(target, "Closed after review")?;
        let db = Database::open_in(&state)?;
        let step: i64 = db.connection().query_row(
            "SELECT min(id) FROM attempt_steps WHERE attempt_id=?1",
            [attempt],
            |r| r.get(0),
        )?;
        let path = state.join(format!("evidence/attempt-{attempt}/step-{step}"));
        fs::create_dir_all(path.parent().unwrap())?;
        match index {
            0 => symlink(&outside, &path)?,
            1 => fs::write(&path, "user file")?,
            _ => fs::create_dir(&path)?,
        }
        entries.push(path);
    }
    let mut service = self::service(root)?;
    let preview = service.storage_preview()?;
    service.cleanup_storage(&preview)?;
    assert!(entries[0].symlink_metadata()?.file_type().is_symlink());
    assert_eq!(fs::read_to_string(&entries[1])?, "user file");
    assert_eq!(fs::read_to_string(outside.join("keep"))?, "unrelated");
    assert!(
        !entries[2].exists(),
        "later abandoned directory was stranded"
    );
    Ok(())
}

#[test]
fn populated_storage_backlog_returns_to_the_terminal_between_batches() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    support::empty_repository(&project(root))?;
    let state = root.join("state/ktask-dev");
    let (task, attempt) = failed_task(root)?;
    let mut service = self::service(root)?;
    let target = target(&mut service, task)?;
    service.mark_done(target, "Closed after review")?;
    let policy = service.retention_policy()?;
    service.set_retention(policy, 0)?;
    let db = Database::open_in(&state)?;
    let step: i64 = db.connection().query_row(
        "SELECT min(id) FROM attempt_steps WHERE attempt_id=?1",
        [attempt],
        |r| r.get(0),
    )?;
    let folder = state.join(format!("evidence/attempt-{attempt}/step-{step}"));
    fs::create_dir_all(&folder)?;
    for index in 0..80 {
        fs::write(folder.join(format!("file-1-{index}")), "batch evidence")?;
        db.connection().execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'batch','text/plain',?2,14,1)", rusqlite::params![attempt,format!("evidence/attempt-{attempt}/step-{step}/file-1-{index}")])?;
    }
    let first_sequence: i64 = db.connection().query_row(
        "SELECT coalesce(max(sequence),0) FROM attempt_output WHERE attempt_id=?1",
        [attempt],
        |row| row.get(0),
    )?;
    for index in 1..=80 {
        db.connection().execute("INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content) VALUES (?1,?2,'stdout',1,'row')",rusqlite::params![attempt,first_sequence+index])?;
    }
    drop(db);
    drop(service);
    assert_eq!(fs::read_dir(&folder)?.count(), 80);
    let mut terminal = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        110,
        42,
    )?;
    terminal.send("9")?;
    terminal.screen("keyboard Config with backlog", |s| {
        s.contains("Storage: task output")
    })?;
    terminal.click_action("k Storage")?;
    terminal.screen("mouse backlog preview", |s| s.contains("80 files"))?;
    terminal.click("Save policy")?;
    terminal.screen("mouse apply preview choice", |s| {
        s.contains("< Apply preview >")
    })?;
    terminal.click("Apply")?;
    terminal.screen("mouse backlog confirmation", |s| {
        s.contains("Delete stored evidence?")
    })?;
    terminal.click("Delete evidence")?;
    let first = terminal.screen("mouse batch returned to Config", |s| {
        s.contains("batch limit reached")
    })?;
    crate::support::record("RETENTION POPULATED MOUSE BATCH", true, &first);
    assert_eq!(fs::read_dir(&folder)?.count(), 16);
    terminal.send("k")?;
    terminal.screen("keyboard backlog preview", |s| s.contains("16 files"))?;
    terminal.send("\t \x13")?;
    terminal.screen("keyboard backlog confirmation", |s| {
        s.contains("Delete stored evidence?")
    })?;
    terminal.send("\x13")?;
    let second = terminal.screen("keyboard batch returned to Config", |s| {
        s.contains("Cleaned 1 attempt")
            && s.contains("batch limit reached")
            && !s.contains("Delete stored evidence?")
    })?;
    crate::support::record("RETENTION POPULATED KEYBOARD BATCH", true, &second);
    assert_eq!(
        if folder.exists() {
            fs::read_dir(&folder)?.count()
        } else {
            0
        },
        0
    );
    terminal.send("3")?;
    terminal.screen("keyboard History after partial pruning", on_history)?;
    key(&mut terminal, "\r", "Task details / attempts")?;
    terminal.send("o")?;
    let partial = terminal.screen("keyboard partially pruned History", |s| {
        s.contains("PARTIALLY PRUNED:")
    })?;
    crate::support::record("RETENTION PARTIAL HISTORY SCREEN", true, &partial);
    terminal.click("Reviews")?;
    terminal.screen("mouse reviews tab before partial output", |s| {
        !s.contains("Output page")
    })?;
    terminal.click("Output")?;
    terminal.screen("mouse partially pruned output tab", |s| {
        s.contains("PARTIALLY PRUNED:")
    })?;
    let shown = std::process::Command::new(env!("CARGO_BIN_EXE_ktask-dev"))
        .env_clear()
        .env("HOME", root)
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("TMPDIR", root)
        .current_dir(project(root))
        .args(["show", &task.to_string()])
        .output()?;
    assert!(shown.status.success(), "{shown:?}");
    let shown = String::from_utf8(shown.stdout)?;
    assert!(shown.contains("PARTIALLY PRUNED:"), "{shown}");
    println!("RETENTION PARTIAL CLI\n{shown}");
    let json = std::process::Command::new(env!("CARGO_BIN_EXE_ktask-dev"))
        .env_clear()
        .env("HOME", root)
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("TMPDIR", root)
        .current_dir(project(root))
        .args(["--json", "show", &task.to_string()])
        .output()?;
    assert!(json.status.success(), "{json:?}");
    let json: serde_json::Value = serde_json::from_slice(&json.stdout)?;
    assert_eq!(json["data"]["attempts"][0]["output_pruned"], false);
    assert!(
        json["data"]["attempts"][0]["output_pruning_records"]
            .as_i64()
            .unwrap()
            > 0
    );
    terminal.click("Close")?;
    terminal.send("q")?;
    terminal.finish()?;
    let mut service = self::service(root)?;
    for _ in 0..10 {
        if !folder.parent().unwrap().exists() {
            break;
        }
        let preview = service.storage_preview()?;
        service.cleanup_storage(&preview)?;
    }
    assert!(!folder.parent().unwrap().exists());
    Ok(())
}

fn evidence_footprint(root: &Path) -> Result<(usize, usize)> {
    if !root.exists() {
        return Ok((0, 0));
    }
    let mut files = 0;
    let mut directories = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            directories += 1;
            let children = evidence_footprint(&entry.path())?;
            files += children.0;
            directories += children.1;
        } else {
            files += 1;
        }
    }
    Ok((files, directories))
}

fn reservation_backlog(root: &Path) -> Result<(PathBuf, PathBuf)> {
    support::empty_repository(&project(root))?;
    let state = root.join("state/ktask-dev");
    let (first_task, first_attempt) = failed_task(root)?;
    let mut service = self::service(root)?;
    let first_target = target(&mut service, first_task)?;
    service.mark_done(first_target, "Closed after review")?;
    drop(service);
    let (later_task, later_attempt) = failed_task(root)?;
    let mut service = self::service(root)?;
    let later_target = target(&mut service, later_task)?;
    service.mark_done(later_target, "Closed after review")?;
    let policy = service.retention_policy()?;
    service.set_retention(policy, 0)?;
    let db = Database::open_in(&state)?;
    let first_step: i64 = db.connection().query_row(
        "SELECT min(id) FROM attempt_steps WHERE attempt_id=?1",
        [first_attempt],
        |row| row.get(0),
    )?;
    let first_directory = state.join(format!("evidence/attempt-{first_attempt}"));
    fs::create_dir_all(first_directory.join(format!("step-{first_step}")))?;
    let later_directory = state.join(format!("evidence/attempt-{later_attempt}"));
    fs::create_dir_all(&later_directory)?;
    let revision: i64 = db.connection().query_row(
        "SELECT revision FROM attempts WHERE id=?1",
        [later_attempt],
        |row| row.get(0),
    )?;
    let ordinal: i64 = db.connection().query_row(
        "SELECT coalesce(max(ordinal),0) FROM attempt_steps WHERE attempt_id=?1",
        [later_attempt],
        |row| row.get(0),
    )?;
    let project_id: i64 = db.connection().query_row(
        "SELECT project_id FROM attempts WHERE id=?1",
        [later_attempt],
        |row| row.get(0),
    )?;
    for index in 1..=140 {
        db.connection().execute("INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,command,working_directory,timeout_ms,started_at_ms,finished_at_ms) VALUES (?1,?2,?3,?4,?5,'check','succeeded','true','.',1000,1,2)",rusqlite::params![later_attempt,project_id,later_task,revision,ordinal+index])?;
        let step = db.connection().last_insert_rowid();
        fs::create_dir(later_directory.join(format!("step-{step}")))?;
    }
    db.connection().execute("INSERT INTO artifact_reservations(attempt_id,name,media_type,relative_path,size_bytes,checksum_sha256,source_tree,created_at_ms) VALUES (?1,'interrupted','text/plain',?2,0,?3,?4,1)",rusqlite::params![first_attempt,format!("evidence/attempt-{first_attempt}/step-{first_step}/file-1-0"),"0".repeat(64),"0".repeat(40)])?;
    drop(db);
    let preview = service.storage_preview()?;
    let first = service.cleanup_storage(&preview)?;
    assert!(first.batch_limit_reached);
    assert_eq!(fs::read_dir(&first_directory)?.count(), 1);
    let remaining = fs::read_dir(&later_directory)?.count();
    assert!((1..140).contains(&remaining));
    println!(
        "RESERVATION PTY BEFORE RECOVERY: {:?}",
        evidence_footprint(&state.join("evidence"))?
    );
    Ok((first_directory, later_directory))
}

#[test]
fn reservation_release_continues_in_real_terminal() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let (first_directory, later_directory) = reservation_backlog(root)?;
    let mut terminal = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        110,
        42,
    )?;
    terminal.send("9")?;
    terminal.screen("keyboard Config after reservation recovery", |s| {
        s.contains("Storage: task output")
    })?;
    terminal.click_action("k Storage")?;
    terminal.screen("mouse recovered reservation preview", |s| {
        s.contains("Retain completed attempts")
    })?;
    terminal.click("Save policy")?;
    terminal.screen("mouse select apply", |s| s.contains("< Apply preview >"))?;
    terminal.click("Apply")?;
    terminal.screen("mouse confirmation", |s| {
        s.contains("Delete stored evidence?")
    })?;
    terminal.click("Delete evidence")?;
    let mouse = terminal.screen("mouse bounded continuation", |s| {
        s.contains("batch limit reached")
    })?;
    crate::support::record("RESERVATION RELEASE MOUSE CONTINUATION", true, &mouse);
    assert!(
        !first_directory.exists(),
        "recovered earlier directories remained behind the cursor"
    );
    assert!(later_directory.exists());
    println!(
        "RESERVATION PTY AFTER MOUSE: {:?}",
        evidence_footprint(&root.join("state/ktask-dev/evidence"))?
    );
    terminal.send("k")?;
    terminal.screen("keyboard remaining preview", |s| {
        s.contains("Retain completed attempts")
    })?;
    terminal.send("\t \x13")?;
    terminal.screen("keyboard confirmation", |s| {
        s.contains("Delete stored evidence?")
    })?;
    terminal.send("\x13")?;
    let keyboard = terminal.screen("keyboard bounded continuation", |s| {
        s.contains("Cleaned")
            && s.contains("batch limit reached")
            && !s.contains("Delete stored evidence?")
    })?;
    crate::support::record("RESERVATION RELEASE KEYBOARD CONTINUATION", true, &keyboard);
    assert!(later_directory.exists());
    println!(
        "RESERVATION PTY AFTER KEYBOARD BATCH: {:?}",
        evidence_footprint(&root.join("state/ktask-dev/evidence"))?
    );
    terminal.send("k")?;
    terminal.screen("keyboard final preview", |s| {
        s.contains("Retain completed attempts")
    })?;
    terminal.send("\t \x13")?;
    terminal.screen("keyboard final confirmation", |s| {
        s.contains("Delete stored evidence?")
    })?;
    terminal.send("\x13")?;
    let complete = terminal.screen("keyboard cleanup complete", |s| {
        s.contains("Cleaned")
            && !s.contains("batch limit reached")
            && !s.contains("Delete stored evidence?")
    })?;
    crate::support::record("RESERVATION RELEASE KEYBOARD COMPLETION", true, &complete);
    assert!(!later_directory.exists());
    let final_footprint = evidence_footprint(&root.join("state/ktask-dev/evidence"))?;
    println!("RESERVATION PTY AFTER KEYBOARD: {final_footprint:?}");
    assert_eq!(final_footprint, (0, 0));
    terminal.send("q")?;
    terminal.finish()?;
    Ok(())
}

#[test]
fn retention_rechecks_live_work_and_recovers_partial_artifact_cleanup() -> Result {
    use std::os::unix::fs::symlink;
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (task_id, attempt) = failed_task(root)?;
    let mut service = self::service(root)?;
    let target = target(&mut service, task_id)?;
    service.mark_done(target, "Closed after review")?;
    let policy = service.retention_policy()?;
    service.set_retention(policy, 0)?;
    drop(service);
    let state = root.join("state/ktask-dev");
    let dir = state.join(format!("evidence/attempt-{attempt}"));
    fs::create_dir_all(&dir)?;
    let first = dir.join("step-100.log");
    fs::write(&first, "first transcript")?;
    let db = Database::open_in(&state)?;
    db.connection().execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'first','text/plain',?2,16,1)", rusqlite::params![attempt,format!("evidence/attempt-{attempt}/step-100.log")])?;
    db.connection().execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'second','text/plain','unsafe/step-101.log',16,1)", [attempt])?;
    drop(db);
    let mut service = self::service(root)?;
    let stale = service.storage_preview()?;
    let db = Database::open_in(&state)?;
    db.connection().execute("INSERT INTO model_calls(project_id,role,provider,model,request_key,state,started_at_ms) VALUES (?1,'review','codex','fixture','retention-live-call','running',1)", [service.project_id])?;
    assert!(service.storage_preview()?.deferred_for_live_work);
    assert!(service.cleanup_storage(&stale).is_err());
    assert!(first.exists());
    db.connection().execute("UPDATE model_calls SET state='succeeded',finished_at_ms=2 WHERE request_key='retention-live-call'", [])?;
    drop(db);
    let preview = service.storage_preview()?;
    assert_eq!(preview.candidates.len(), 1);
    assert!(service.cleanup_storage(&preview).is_err());
    assert!(!first.exists());
    let db = Database::open_in(&state)?;
    let first_state: (Option<i64>, Option<i64>) = db.connection().query_row(
        "SELECT pruning_requested_at_ms,pruned_at_ms FROM artifacts WHERE name='first'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert!(first_state.0.is_none() && first_state.1.is_some());
    let second_state: (Option<i64>, Option<i64>) = db.connection().query_row(
        "SELECT pruning_requested_at_ms,pruned_at_ms FROM artifacts WHERE name='second'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert!(second_state.0.is_some() && second_state.1.is_none());
    // Simulate an interrupted unlink: the intended file has already vanished.
    db.connection().execute(
        "UPDATE artifacts SET relative_path=?1 WHERE name='second'",
        [format!("evidence/attempt-{attempt}/step-101.log")],
    )?;
    drop(db);
    let pending = service.storage_preview()?;
    assert_eq!(pending.candidates[0].pending_artifacts, 1);
    assert!(
        service
            .browse_transcript(attempt, 1, 0, &state)?
            .contains("PENDING CLEANUP")
    );
    service.cleanup_storage(&pending)?;
    assert!(service.storage_preview()?.candidates.is_empty());
    assert!(
        service
            .browse_transcript(attempt, 0, 0, &state)?
            .contains("PRUNED:")
    );
    assert!(
        service
            .browse_transcript(attempt, 1, 0, &state)?
            .contains("PRUNED:")
    );
    assert!(service.task(task_id)?.unwrap().attempts[0].output_pruned);
    // A substituted parent directory must never redirect deletion to the
    // project or the production instance's state tree.
    assert!(
        !dir.exists(),
        "completed cleanup kept an empty attempt directory"
    );
    let project_dir = root.join("project-evidence");
    fs::create_dir_all(&project_dir)?;
    fs::write(project_dir.join("step-200.log"), "project evidence")?;
    symlink(&project_dir, &dir)?;
    let other_instance = root.join(format!("state/ktask/evidence/attempt-{attempt}"));
    fs::create_dir_all(&other_instance)?;
    fs::write(
        other_instance.join("step-200.log"),
        "other instance evidence",
    )?;
    let db = Database::open_in(&state)?;
    db.connection().execute("INSERT INTO artifacts(attempt_id,name,media_type,relative_path,size_bytes,created_at_ms) VALUES (?1,'third','text/plain',?2,16,1)", rusqlite::params![attempt,format!("evidence/attempt-{attempt}/step-200.log")])?;
    drop(db);
    let preview = service.storage_preview()?;
    assert!(service.cleanup_storage(&preview).is_err());
    assert_eq!(
        fs::read_to_string(project_dir.join("step-200.log"))?,
        "project evidence"
    );
    assert_eq!(
        fs::read_to_string(other_instance.join("step-200.log"))?,
        "other instance evidence"
    );
    fs::remove_file(&dir)?;
    fs::create_dir(&dir)?;
    fs::write(dir.join("step-200.log"), "safe transcript")?;
    let retry = service.storage_preview()?;
    service.cleanup_storage(&retry)?;
    assert!(!dir.join("step-200.log").exists());
    assert_eq!(
        fs::read_to_string(other_instance.join("step-200.log"))?,
        "other instance evidence"
    );
    Ok(())
}

fn provider_fixture(root: &Path, proposal: serde_json::Value, fail: bool) -> Result<()> {
    let bin = root.join("bin");
    fs::create_dir_all(&bin)?;
    let fixture = root.join("provider-events.jsonl");
    let body = if fail {
        "not-json\n".to_owned()
    } else {
        let message = if proposal.get("action").is_some() {
            serde_json::json!({"judgment": proposal}).to_string()
        } else {
            proposal.to_string()
        };
        [serde_json::json!({"type":"thread.started","thread_id":"fixture"}),
         serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":message}}),
         serde_json::json!({"type":"turn.completed","usage":{"input_tokens":1,"cached_input_tokens":0,"output_tokens":1}})]
            .iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n") + "\n"
    };
    fs::write(&fixture, body)?;
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}/provider-args'\ncat > '{}/provider-prompt'\nwhile [ \"$#\" -gt 0 ]; do if [ \"$1\" = --output-schema ]; then shift; cat \"$1\" > '{}/provider-schema'; break; fi; shift; done\ncat '{}'\n",
        root.display(),
        root.display(),
        root.display(),
        fixture.display()
    );
    let executable = bin.join("codex");
    support::write_planner(&executable, script)?;
    Ok(())
}

fn breakdown_proposal() -> serde_json::Value {
    serde_json::json!({"tasks":[
        {"title":"Plan the implementation","goal":"Implement the first part","criteria":["First part works"]},
        {"title":"Verify the result","goal":"Verify the second part","criteria":["All checks pass"]}
    ],"reason":"Work is easier to verify in two steps."})
}

#[test]
fn breakdown_requires_a_version_reason_before_replacing_the_parent() -> Result {
    let f = super::runner::Fixture::new()?;
    f.add("Plan the versioned check")?;
    f.ok(&[
        "model-default",
        "planning",
        "--provider",
        "codex",
        "--model",
        "planning",
    ])?;
    let mut proposal = breakdown_proposal();
    proposal["tasks"][1]["requirements"] = serde_json::json!([{
        "kind":"executable", "item":"fixture-tool", "version":"3.1", "version_bound":"exact",
        "version_reason":"schema-check.sh: fixture-tool 3.1 emits schema v1",
        "scope":"project", "stage":"check", "reproduction":"schema check fails on other versions"
    }]);
    let args = ["breakdown", "1", "--apply"];
    let long_item = format!("fixture-tool{}", "\x1b".repeat(100));
    let long_refusal = format!(
        "Planner proposal refused for \"fixture-tool{}…\". Version \"3.1\" needs a reason. Break down again.",
        r"\u{1b}".repeat(11)
    );
    for (changes, step, refusal) in [
        (
            serde_json::json!({"version_reason": null}),
            "planner proposal refused",
            "Planner proposal refused for \"fixture-tool\". Version \"3.1\" needs a reason. Break down again.",
        ),
        (
            serde_json::json!({"version_reason": "uses\tABI"}),
            "planner refusal for a tab in the version reason",
            "Planner proposal refused for \"fixture-tool\". Version \"3.1\" has a reason containing a control character. Break down again.",
        ),
        (
            serde_json::json!({"reproduction": "schema\0check"}),
            "planner refusal for a NUL in the reproduction",
            "Planner proposal refused for \"fixture-tool\". Requirement reproduction contains a NUL character. Break down again.",
        ),
        (
            serde_json::json!({"item": long_item, "version_reason": null}),
            "planner refusal with a shortened escaped item",
            long_refusal.as_str(),
        ),
        (
            serde_json::json!({"version": "1".repeat(81)}),
            "planner refusal for a version over 80 bytes",
            "Planner proposal refused for \"fixture-tool\". Requirement version exceeds 80 bytes. Break down again.",
        ),
        (
            serde_json::json!({"reproduction": ""}),
            "planner refusal for an empty reproduction",
            "Planner proposal refused for \"fixture-tool\". Requirement reproduction is empty. Break down again.",
        ),
        (
            serde_json::json!({"item": "fixture\ntool"}),
            "planner refusal for a newline in the item",
            "Planner proposal refused for \"fixture\\u{a}tool\". Requirement item contains a newline. Break down again.",
        ),
    ] {
        let mut invalid = proposal.clone();
        invalid["tasks"][1]["requirements"][0]
            .as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        provider_fixture(f.scratch.path(), invalid, false)?;
        for command in [&args[..2], &args] {
            let refused = f.process().args(command).output()?;
            assert_eq!(refused.status.code(), Some(4), "{refused:?}");
            assert_eq!(
                String::from_utf8(refused.stderr)?.trim_end(),
                format!("conflict: {refusal}")
            );
        }
        let refusal_unwrapped: String = refusal.split_whitespace().collect();
        for (cols, rows) in [(70, 22), (100, 28)] {
            for mouse in [false, true] {
                let mut t = terminal_at(f.scratch.path(), cols, rows)?;
                t.screen("original ready for breakdown", |s| {
                    s.contains("Plan the versioned check")
                })?;
                if mouse {
                    t.click_action("b Break down")?;
                } else {
                    t.send("b")?;
                }
                let screen = t.screen(step, |s| {
                    let notice: String = s.split_whitespace().collect();
                    notice.contains(&refusal_unwrapped)
                })?;
                support::record(step, mouse, &screen);
                quit(&mut t)?;
            }
        }
    }
    assert_eq!(f.ok(&["current"])?["id"], 1);
    assert_eq!(
        f.db()?
            .connection()
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))?,
        1
    );
    let mut duplicate = proposal.clone();
    duplicate["tasks"][1]["requirements"] = serde_json::json!([
        proposal["tasks"][1]["requirements"][0],
        proposal["tasks"][1]["requirements"][0]
    ]);
    provider_fixture(f.scratch.path(), duplicate, false)?;
    assert!(!f.process().args(args).output()?.status.success());
    assert_eq!(f.ok(&["current"])?["id"], 1);
    assert_eq!(
        f.db()?
            .connection()
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))?,
        1
    );
    provider_fixture(f.scratch.path(), proposal, false)?;
    for (cols, rows) in [(70, 22), (100, 28)] {
        for mouse in [false, true] {
            let mut t = terminal_at(f.scratch.path(), cols, rows)?;
            t.screen("original ready for breakdown", |s| {
                s.contains("Plan the versioned check")
            })?;
            if mouse {
                t.click_action("b Break down")?;
            } else {
                t.send("b")?;
            }
            let preview = t.screen("version reason in breakdown proposal", |s| {
                s.contains("Breakdown proposal")
                    && s.contains("fixture-tool =3.1")
                    && s.contains("schema-check.sh:")
                    && s.contains("emits schema v1")
            })?;
            support::record("version reason in breakdown proposal", mouse, &preview);
            if mouse {
                t.click("Cancel")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("breakdown proposal closed", |s| {
                !s.contains("Breakdown proposal")
            })?;
            quit(&mut t)?;
        }
    }
    let applied = f.ok(&args)?;
    let child = applied["receipts"][1].as_i64().unwrap().to_string();
    let task = f.ok(&["show", &child])?;
    assert_eq!(task["dependencies"][0]["requested_by"], "planner");
    let req = &task["dependencies"][0]["requirement"];
    assert_eq!(req["version_bound"], "exact");
    assert_eq!(
        req["version_reason"],
        "schema-check.sh: fixture-tool 3.1 emits schema v1"
    );
    Ok(())
}

#[test]
fn breakdown_pty_keyboard_mouse_pending_stopped_approval_cancel() -> Result {
    use ktask_rs_mk3::application::preferences::{PlannerApproval, Preferences};
    let scratch = support::sandbox()?;
    scratch.hold_observer()?;
    let root = scratch.path();
    provider_fixture(root, breakdown_proposal(), false)?;
    let empty = scratch.snapshot()?;
    let mut fixtures = Vec::new();
    for stopped in [false, true] {
        empty.restore()?;
        let id = if stopped {
            stopped_failure(root)?
        } else {
            service(root)?.create(&[definition("Pending original")], None, true)?[0]
        };
        let mut writer = service(root)?;
        let mut models = writer.project_overrides()?;
        let old = models.clone();
        models[0] = Some(ModelConfig {
            provider: "codex".into(),
            model: "planning-fixture".into(),
            effort: Some("high".into()),
        });
        writer.save_project_overrides(&old, &models)?;
        let config = root.join("config/ktask-dev");
        for approval in [PlannerApproval::Automatic, PlannerApproval::ReviewRequired] {
            let previous = writer.preferences(&config)?;
            if previous.planner_approval != approval {
                writer.save_preferences(
                    &config,
                    &previous,
                    &Preferences {
                        version: 0,
                        mouse: true,
                        planner_approval: approval,
                    },
                )?;
            }
            // Close SQLite before copying the database and its journal.
            drop(writer);
            fixtures.push((stopped, approval, id, scratch.snapshot()?));
            writer = service(root)?;
        }
    }
    for mouse in [false, true] {
        for (stopped, approval, id, configured) in &fixtures {
            for cancel in [false, true] {
                configured.restore()?;
                let before = storage_contents(root)?;
                let attempts = attempts_contents(root)?;
                let mut service = service(root)?;
                let mut terminal = terminal(root)?;
                terminal.screen("original", |s| {
                    s.contains(if *stopped {
                        "Failed current"
                    } else {
                        "Pending original"
                    })
                })?;
                if mouse {
                    terminal.click_action("b Break down")?;
                } else {
                    terminal.send("b")?;
                }
                let screen = terminal.screen("Breakdown proposal", |s| {
                    s.contains("Breakdown proposal · replace task")
                })?;
                crate::support::record(
                    &format!(
                        "BREAKDOWN stopped={stopped} approval={approval:?} cancel={cancel} PROPOSAL"
                    ),
                    mouse,
                    &screen,
                );
                assert!(
                    fs::read_to_string(root.join("provider-prompt"))?
                        .contains("Acceptance checks:")
                );
                assert!(
                    fs::read_to_string(root.join("provider-args"))?.contains("planning-fixture")
                );
                assert!(
                    fs::read_to_string(root.join("provider-args"))?
                        .contains("sandbox_mode=\"read-only\"")
                );
                if cancel {
                    if mouse {
                        terminal.click("Cancel")?;
                    } else {
                        terminal.send("\x1b")?;
                    }
                    crate::support::record(
                        "BREAKDOWN CANCELLED",
                        mouse,
                        &terminal.screen("cancelled", |s| !s.contains("Breakdown proposal"))?,
                    );
                    assert_eq!(storage_contents(root)?, before);
                } else {
                    if mouse {
                        terminal.click("Apply")?;
                    } else {
                        terminal.send("\x13")?;
                    }
                    let screen = terminal.screen("applied", |s| s.contains("Saved"))?;
                    crate::support::record("BREAKDOWN APPLIED", mouse, &screen);
                    let snapshot = service.snapshot()?;
                    assert_eq!(snapshot.queue.len(), 2);
                    assert_eq!(
                        snapshot.queue[0].definition().definition.title,
                        "Plan the implementation"
                    );
                    assert_eq!(
                        snapshot.queue[1].definition().definition.title,
                        "Verify the result"
                    );
                    assert_eq!(
                        snapshot.queue[0].revisions[0].actor.as_deref(),
                        Some("ai: planner")
                    );
                    assert_eq!(
                        snapshot.queue[0].definition().lifecycle,
                        if *approval == PlannerApproval::Automatic {
                            "ready"
                        } else {
                            "draft"
                        }
                    );
                    assert_eq!(snapshot.history[0].id, *id);
                    assert_eq!(snapshot.history[0].lifecycle, "superseded");
                }
                assert_eq!(attempts_contents(root)?, attempts);
                quit(&mut terminal)?;
            }
        }
    }
    Ok(())
}

#[test]
fn breakdown_pty_uses_approval_preference_at_apply() -> Result {
    use ktask_rs_mk3::application::preferences::PlannerApproval;
    for mouse in [false, true] {
        for updated in [PlannerApproval::Automatic, PlannerApproval::ReviewRequired] {
            let scratch = support::sandbox()?;
            // A planner is configured: an observer would review the new tasks with it
            // while the screens are taken, and the Queue names a review that is running.
            scratch.hold_observer()?;
            let root = scratch.path();
            let mut service = service(root)?;
            let id = service.create(&[definition("Preference change target")], None, true)?[0];
            let old = service.project_overrides()?;
            let mut models = old.clone();
            models[0] = Some(ModelConfig {
                provider: "codex".into(),
                model: "planning-fixture".into(),
                effort: None,
            });
            service.save_project_overrides(&old, &models)?;
            let config = root.join("config/ktask-dev");
            let previous = service.preferences(&config)?;
            let initial = if updated == PlannerApproval::Automatic {
                PlannerApproval::ReviewRequired
            } else {
                PlannerApproval::Automatic
            };
            service.save_preferences(
                &config,
                &previous,
                &ktask_rs_mk3::application::preferences::Preferences {
                    planner_approval: initial,
                    ..previous
                },
            )?;
            provider_fixture(root, breakdown_proposal(), false)?;
            let mut terminal = terminal(root)?;
            terminal.screen("original", |s| s.contains("Preference change target"))?;
            if mouse {
                terminal.click_action("b Break down")?;
            } else {
                terminal.send("b")?;
            }
            crate::support::record(
                &format!("BREAKDOWN PREFERENCE initial={initial:?} PROPOSAL"),
                mouse,
                &terminal.screen("proposal", |s| {
                    s.contains("Breakdown proposal · replace task")
                })?,
            );
            let previous = service.preferences(&config)?;
            service.save_preferences(
                &config,
                &previous,
                &ktask_rs_mk3::application::preferences::Preferences {
                    planner_approval: updated,
                    ..previous
                },
            )?;
            if mouse {
                terminal.click("Apply")?;
            } else {
                terminal.send("\x13")?;
            }
            crate::support::record(
                &format!("BREAKDOWN PREFERENCE updated={updated:?} APPLIED"),
                mouse,
                &terminal.screen("applied", |s| s.contains("Saved"))?,
            );
            let snapshot = service.snapshot()?;
            assert_eq!(snapshot.queue.len(), 2);
            assert!(snapshot.queue.iter().all(|task| task.definition().lifecycle
                == if updated == PlannerApproval::Automatic {
                    "ready"
                } else {
                    "draft"
                }));
            assert_eq!(snapshot.history[0].id, id);
            quit(&mut terminal)?;
        }
    }
    Ok(())
}

#[test]
fn breakdown_cli_preview_apply_and_version_guard() -> Result {
    use ktask_rs_mk3::application::preferences::{PlannerApproval, Preferences};
    use std::process::Command;
    for stopped in [false, true] {
        let scratch = support::sandbox()?;
        scratch.hold_observer()?;
        let root = scratch.path();
        let id = if stopped {
            stopped_failure(root)?
        } else {
            service(root)?.create(&[definition("CLI original")], None, true)?[0]
        };
        let mut service = service(root)?;
        let old = service.project_overrides()?;
        let mut models = old.clone();
        models[0] = Some(ModelConfig {
            provider: "codex".into(),
            model: "planning-fixture".into(),
            effort: None,
        });
        service.save_project_overrides(&old, &models)?;
        let config = root.join("config/ktask-dev");
        let previous = service.preferences(&config)?;
        let initial = if stopped {
            PlannerApproval::Automatic
        } else {
            PlannerApproval::ReviewRequired
        };
        service.save_preferences(
            &config,
            &previous,
            &Preferences {
                planner_approval: initial,
                ..previous
            },
        )?;
        provider_fixture(root, breakdown_proposal(), false)?;
        let invoke = |args: &[&str]| -> Result<serde_json::Value> {
            let output = Command::new(env!("CARGO_BIN_EXE_ktask-dev"))
                .env_clear()
                .env("HOME", root)
                .env("XDG_STATE_HOME", root.join("state"))
                .env("XDG_CONFIG_HOME", root.join("config"))
                .env("XDG_CACHE_HOME", root.join("cache"))
                .env("XDG_RUNTIME_DIR", root.join("runtime"))
                .env("TMPDIR", root)
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", root.join("bin").display()),
                )
                .current_dir(project(root))
                .arg("--json")
                .args(args)
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(serde_json::from_slice(&output.stdout)?)
        };
        let id_string = id.to_string();
        let before = storage_contents(root)?;
        let preview = invoke(&["breakdown", &id_string])?;
        assert_eq!(preview["data"]["applied"], false);
        assert_eq!(
            preview["data"]["proposal"]["tasks"][0]["title"],
            "Plan the implementation"
        );
        assert_eq!(storage_contents(root)?, before);
        let previous = service.preferences(&config)?;
        let updated = if stopped {
            PlannerApproval::ReviewRequired
        } else {
            PlannerApproval::Automatic
        };
        service.save_preferences(
            &config,
            &previous,
            &Preferences {
                planner_approval: updated,
                ..previous
            },
        )?;
        let version = service.task(id)?.unwrap().version.to_string();
        let applied = invoke(&["breakdown", &id_string, "--if-version", &version, "--apply"])?;
        assert_eq!(applied["data"]["receipts"].as_array().unwrap().len(), 2);
        let snapshot = service.snapshot()?;
        assert_eq!(
            snapshot
                .queue
                .iter()
                .map(|t| t.definition().definition.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Plan the implementation", "Verify the result"]
        );
        assert_eq!(snapshot.history[0].id, id);
        assert_eq!(snapshot.history[0].lifecycle, "superseded");
        assert!(snapshot.queue.iter().all(|task| task.definition().lifecycle
            == if updated == PlannerApproval::Automatic {
                "ready"
            } else {
                "draft"
            }));
        assert_eq!(
            snapshot.history[0].attempts.len(),
            if stopped { 1 } else { 0 }
        );
        let output = Command::new(env!("CARGO_BIN_EXE_ktask-dev"))
            .env_clear()
            .env("HOME", root)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_RUNTIME_DIR", root.join("runtime"))
            .env("TMPDIR", root)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", root.join("bin").display()),
            )
            .current_dir(project(root))
            .args([
                "--json",
                "breakdown",
                &id_string,
                "--if-version",
                &version,
                "--apply",
            ])
            .output()?;
        assert_eq!(output.status.code(), Some(4));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stderr)?["error"]["code"],
            "conflict"
        );
    }
    Ok(())
}

#[test]
fn breakdown_pending_queue_row_keeps_failed_current_in_place() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        // As in `breakdown_pty_uses_approval_preference_at_apply`: no review while screens
        // are taken.
        scratch.hold_observer()?;
        let root = scratch.path();
        let (failed_id, _) = failed_task(root)?;
        let mut service = service(root)?;
        let pending_id = service.create(&[definition("Pending after failure")], None, true)?[0];
        let old = service.project_overrides()?;
        let mut models = old.clone();
        models[0] = Some(ModelConfig {
            provider: "codex".into(),
            model: "planning-fixture".into(),
            effort: None,
        });
        service.save_project_overrides(&old, &models)?;
        provider_fixture(root, breakdown_proposal(), false)?;
        let mut t = terminal(root)?;
        t.screen("failed current", |s| s.contains("Failed current"))?;
        if mouse {
            t.click("2 Queue")?;
        } else {
            t.send("2")?;
        }
        t.screen("queue", |s| {
            on_queue(s) && s.contains("Pending after failure")
        })?;
        if mouse {
            t.click("#2   Pending")?;
        } else {
            t.send("j")?;
        }
        let selected = t.screen("selected", |s| s.contains("› #2"))?;
        crate::support::record("BREAKDOWN QUEUE SELECTED", mouse, &selected);
        if mouse {
            t.click_action("b Break down")?;
        } else {
            t.send("b")?;
        }
        crate::support::record(
            "BREAKDOWN QUEUE PROPOSAL",
            mouse,
            &t.screen("proposal", |s| {
                s.contains("Breakdown proposal · replace task")
            })?,
        );
        if mouse {
            t.click("Apply")?;
        } else {
            t.send("\x13")?;
        }
        crate::support::record(
            "BREAKDOWN QUEUE APPLIED",
            mouse,
            &t.screen("applied", |s| s.contains("Saved"))?,
        );
        let snapshot = service.snapshot()?;
        assert_eq!(
            snapshot.queue.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![failed_id, pending_id + 1, pending_id + 2]
        );
        assert_eq!(snapshot.queue[0].status, "failed");
        assert_eq!(snapshot.history[0].id, pending_id);
        quit(&mut t)?;
    }
    Ok(())
}

#[test]
fn commands_are_atomic_versioned_relational_and_preserve_usable_revisions() -> Result {
    let scratch = support::sandbox()?;
    let mut a = service(scratch.path())?;
    let mut b = service(scratch.path())?;
    let id = a.create(&[definition("Approved")], None, true)?[0];
    let old = target(&mut a, id)?;
    let mut draft = definition("Draft revision");
    draft.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "test-model".into(),
        effort: None,
    });
    b.revise(old, &draft, false)?;
    assert!(a.revise(old, &definition("Stale overwrite"), true).is_err());
    assert!(a.cancel(old, "Stale cancel").is_err());
    assert_eq!(
        a.snapshot()?.queue[0].definition().definition.title,
        "Approved"
    );
    let current = target(&mut a, id)?;
    a.decide(current, false, "Keep approved inputs")?;
    assert_eq!(
        a.snapshot()?.queue[0].definition().definition.title,
        "Approved"
    );
    let current = target(&mut a, id)?;
    a.revise(current, &draft, false)?;
    let current = target(&mut a, id)?;
    a.decide(current, true, "Reviewed")?;
    let snapshot = a.snapshot()?;
    assert_eq!(
        snapshot.queue[0].definition().definition.executor,
        draft.executor
    );
    assert_eq!(snapshot.queue[0].revisions.len(), 3);
    let mut invalid = definition("Invalid");
    invalid.criteria.clear();
    assert!(
        a.create(&[definition("Must roll back"), invalid], None, true)
            .is_err()
    );
    assert_eq!(a.snapshot()?.queue.len(), 1);
    let db = Database::open_in(&scratch.path().join("state/ktask-dev"))?;
    assert_eq!(
        db.connection()
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        db.connection().query_row(
            "SELECT count(*) FROM revision_models WHERE effort IS NULL",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    assert_eq!(
        db.connection()
            .query_row("SELECT count(*) FROM acceptance_criteria", [], |r| r
                .get::<_, i64>(0))?,
        3
    );
    Ok(())
}

#[test]
fn commands_preserve_order_history_cancelled_copies_and_human_evidence() -> Result {
    let scratch = support::sandbox()?;
    let mut s = service(scratch.path())?;
    let mut human = definition("Human checkpoint");
    human.kind = Kind::Human;
    let ids = s.create(&[human, definition("Last")], None, true)?;
    let inserted = s.create(
        &(0..10)
            .map(|n| definition(&format!("Inserted {n}")))
            .collect::<Vec<_>>(),
        Some(ids[1]),
        true,
    )?;
    assert_eq!(
        s.snapshot()?.queue.iter().map(|t| t.id).collect::<Vec<_>>(),
        [vec![ids[0]], inserted.clone(), vec![ids[1]]].concat()
    );
    let first = target(&mut s, ids[0])?;
    let last = target(&mut s, ids[1])?;
    s.mark_done(first, "")?;
    assert!(s.mark_done(first, "Stale").is_err());
    assert!(s.revise(first, &definition("Bad"), true).is_err());
    let snapshot = s.snapshot()?;
    assert_eq!(snapshot.history[0].lifecycle, "succeeded");
    assert_eq!(
        snapshot.history[0].resolution_reason.as_deref(),
        Some("Marked done by owner")
    );
    assert!(snapshot.history[0].attempts.is_empty());
    let ai = target(&mut s, inserted[0])?;
    s.mark_done(ai, "Done outside ktask")?;
    assert_eq!(s.task(inserted[0])?.unwrap().status, "succeeded_override");
    s.cancel(last, "")?;
    assert!(s.cancel(last, "Twice").is_err());
    let cancelled = s.task(ids[1])?.unwrap();
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(
        cancelled.resolution_reason.as_deref(),
        Some("Cancelled by owner")
    );
    let current = s.snapshot()?.queue[0].id;
    let cancelled = target(&mut s, ids[1])?;
    let copy = s.copy_to_queue(cancelled, Some(current))?;
    assert_eq!(s.snapshot()?.queue[0].id, copy);
    assert_eq!(s.task(copy)?.unwrap().definition().definition.title, "Last");
    assert_eq!(s.task(ids[1])?.unwrap().status, "cancelled");
    drop(s);
    let snapshot = service(scratch.path())?.snapshot()?;
    assert_eq!(snapshot.queue[0].id, copy);
    assert_eq!(snapshot.history.len(), 3);
    Ok(())
}

#[test]
fn project_identity_and_definition_transfer_are_lossless_and_safe() -> Result {
    let scratch = support::sandbox()?;
    let mut s = service(scratch.path())?;
    let nested = scratch.path().join("nested");
    std::fs::create_dir(&nested)?;
    assert!(
        Service::open(
            Database::open_in(&scratch.path().join("state/ktask-dev"))?,
            &nested,
            Some(&s.project_name)
        )
        .is_err()
    );
    let mut other = Service::open(
        Database::open_in(&scratch.path().join("state/ktask-dev"))?,
        &nested,
        Some("Other"),
    )?;
    s.create(&[definition("Private to first")], None, true)?;
    assert!(other.snapshot()?.queue.is_empty());
    let mut d = definition("Unicode 雪\tand\nnewlines\\");
    d.criteria.push("Second\rcriterion".into());
    d.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "family/model".into(),
        effort: Some("custom".into()),
    });
    let text = transfer::encode(&[d.clone()])?;
    assert_eq!(transfer::decode(&text)?, vec![d.clone()]);
    let file = scratch.path().join("tasks.tsv");
    transfer::export(&file, &text, None)?;
    assert!(transfer::export(&file, "overwrite", None).is_err());
    assert!(transfer::export(&file, "overwrite", Some(b"outdated")).is_err());
    assert_eq!(std::fs::read_to_string(&file)?, text);
    transfer::export(&file, &text, Some(text.as_bytes()))?;
    assert_eq!(transfer::import(&file)?, transfer::decode(&text)?);
    assert!(transfer::decode("ktask-tasks-v1\nbad").is_err());
    // Stage limits, categories and lenses round-trip in v4; v1 rows (no stage column) still import without one.
    let mut staged = d.clone();
    staged.stage_timeout_ms = Some(ktask_rs_mk3::application::limits::STAGE_LIMIT_MS);
    let v4 = transfer::encode(&[staged.clone()])?;
    assert!(v4.starts_with("ktask-tasks-v4\n"));
    assert_eq!(transfer::decode(&v4)?, vec![staged]);
    let v1: Vec<String> = text
        .lines()
        .enumerate()
        .map(|(i, line)| {
            if i == 0 {
                "ktask-tasks-v1".into()
            } else {
                let mut fields: Vec<&str> = line.split('\t').collect();
                // v1 rows have neither the category nor the lenses (after the kind) nor the stage limit.
                fields.remove(1);
                fields.remove(1);
                fields.remove(5);
                fields.join("\t")
            }
        })
        .collect();
    assert_eq!(transfer::decode(&v1.join("\n"))?, vec![d]);
    Ok(())
}

#[test]
fn real_tui_saves_across_kill_restart_and_never_simulates_real_tasks() -> Result {
    let scratch = support::sandbox()?;
    let mut t = terminal(scratch.path())?;
    crate::support::record(
        "REAL EMPTY",
        false,
        &t.screen("empty", |s| s.contains("No current task."))?,
    );
    key(&mut t, "a", "Add task")?;
    crate::support::record(
        "REAL ADD",
        false,
        &submit(
            &mut t,
            "Real durable task\tGoal\tCheck\x13",
            "╭ Add task",
            "Real durable task",
        )?,
    );
    key(&mut t, "c", "Execution provider/model")?;
    submit(
        &mut t,
        "\x01codex/worker-v2\t\x01high\r",
        "╭ Task models and limits",
        "Saved",
    )?;
    t.send("1r")?;
    crate::support::record(
        "REAL RUN PREFLIGHT",
        false,
        &t.screen("non-project workspace cannot run", |s| {
            s.contains("#1 asks you:") && s.contains("not a Git repository root")
        })?,
    );
    t.kill()?;
    let mut t = terminal(scratch.path())?;
    crate::support::record(
        "REAL RESTART",
        false,
        &t.screen("persisted", |s| {
            s.contains("Real durable task")
                && s.contains(" : ! #1 ")
                && s.contains("not a Git repository root")
        })?,
    );
    // Rejecting the question's draft keeps the approved task, still without a workspace.
    // The queue is paused first, so it does not run the task again at once.
    t.send("p")?;
    t.screen("queue paused", |s| !s.contains("[p Pause]"))?;
    t.send("2")?;
    t.screen("queue", |s| s.contains("[n Reject]"))?;
    t.send("n")?;
    t.screen("reject the question", |s| s.contains("Reject revision 3"))?;
    t.send("No workspace yet\r")?;
    t.screen("returned to Pending without a workspace", |s| {
        s.contains("› #1   Pending") && !s.contains("Reject revision")
    })?;
    t.send("1")?;
    t.send("c")?;
    t.screen("stored model", |s| {
        s.contains("Execution provider/model") && s.contains("codex/worker-v2")
    })?;
    t.screen("effort persists", |s| s.contains("high"))?;
    submit(
        &mut t,
        "\x1b",
        "╭ Task models and limits",
        "Real durable task",
    )?;
    submit(
        &mut t,
        "e\x01Renamed durable task\r",
        "╭ Edit task",
        "Renamed durable task",
    )?;
    quit(&mut t)?;
    let snapshot = service(scratch.path())?.snapshot()?;
    assert_eq!(snapshot.queue.len(), 1);
    // Added, remodelled, the rejected question draft and the rename.
    assert_eq!(snapshot.queue[0].revisions.len(), 4);
    assert_eq!(
        snapshot.queue[0].definition().definition.title,
        "Renamed durable task"
    );
    assert_eq!(snapshot.queue[0].attempts.len(), 1);
    assert_eq!(snapshot.queue[0].attempts[0].state, "interrupted");
    Ok(())
}

#[test]
fn docs_kind_is_chosen_filtered_and_shown_by_keyboard_and_mouse() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    service(root)?.create(&[definition("Plain AI task")], None, true)?;
    let mut t = terminal_at(root, 100, 30)?;
    t.screen("queue ready", |s| s.contains("Plain AI task"))?;

    // Keyboard: Space on the Kind field cycles AI, Human, Docs.
    key(&mut t, "a", "Add task")?;
    key(&mut t, "Key docs\tGoal\tCriterion\t", "Criterion")?;
    key(&mut t, "  ", "< Docs >")?;
    let saved = submit(
        &mut t,
        "\x14codex/worker\thigh\x13",
        "╭ Task settings",
        "[Docs] Key docs",
    )?;
    crate::support::record("KEYBOARD DOCS TASK SAVED", false, &saved);
    assert!(row_shows(&saved, "[Docs] Key docs", "Pending"));

    // Mouse: each click on Kind advances the choice.
    t.click_action("a Add")?;
    t.screen("mouse form", |s| s.contains("╭ Add task"))?;
    t.click("Title")?;
    type_field(&mut t, "Mouse docs")?;
    t.click("Goal")?;
    type_field(&mut t, "Goal")?;
    t.click("Acceptance criteria")?;
    type_field(&mut t, "Criterion")?;
    t.click("Kind")?;
    t.screen("human", |s| s.contains("< Human >"))?;
    t.click("Kind")?;
    t.screen("docs", |s| s.contains("< Docs >"))?;
    t.click("[Task settings]")?;
    t.screen("settings", |s| s.contains("╭ Task settings"))?;
    t.click("Execution provider/model")?;
    type_field(&mut t, "codex/mouse")?;
    t.click("Apply")?;
    let saved = t.screen("mouse docs saved", |s| {
        !s.contains("╭ Task settings") && s.contains("[Docs] Mouse docs")
    })?;
    crate::support::record("MOUSE DOCS TASK SAVED", true, &saved);

    // The detail pane names the kind of the selected task.
    assert!(saved.contains("Docs"), "{saved}");

    // Keyboard filter: All, AI, Human, Docs.
    for label in ["AI", "Human", "Docs"] {
        key(&mut t, "f", &format!("Filter: {label}"))?;
    }
    let docs = t.screen("docs filter", |s| {
        s.contains("Filter: Docs") && !s.lines().skip(1).any(|line| line.contains("Plain AI task"))
    })?;
    crate::support::record("KEYBOARD DOCS FILTER", true, &docs);
    assert!(docs.contains("[Docs] Key docs") && docs.contains("[Docs] Mouse docs"));
    key(&mut t, "f", "Filter: All")?;
    t.screen("all again", |s| s.contains("Plain AI task"))?;

    // Mouse filter reaches the same state.
    for label in ["AI", "Human", "Docs"] {
        t.click_action("f Filter")?;
        t.screen(label, |s| s.contains(&format!("Filter: {label}")))?;
    }
    let docs = t.screen("docs filter by mouse", |s| {
        !s.lines().skip(1).any(|line| line.contains("Plain AI task"))
    })?;
    crate::support::record("MOUSE DOCS FILTER", true, &docs);
    quit(&mut t)?;

    let snapshot = service(root)?.snapshot()?;
    let kinds: Vec<_> = snapshot
        .queue
        .iter()
        .map(|t| t.definition().definition.kind)
        .collect();
    assert_eq!(kinds, [Kind::Ai, Kind::Docs, Kind::Docs]);
    Ok(())
}

#[test]
fn task_authoring_wraps_and_round_trips_separate_criteria() -> Result {
    const FIRST_LINE: &str = "Keep the report readable when the input spans more than one terminal row and all headings have long names.";
    const SECOND_LINE: &str = "Preserve the original labels.";
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            let mut writer = service(root)?;
            let original = writer.project_overrides()?;
            let mut defaults = original.clone();
            defaults[1] = Some(ModelConfig {
                provider: "codex".into(),
                model: "author".into(),
                effort: Some("high".into()),
            });
            writer.save_project_overrides(&original, &defaults)?;
            let mut t = terminal_at(root, cols, rows)?;
            create_task_with_editors(&mut t, mouse, FIRST_LINE, SECOND_LINE)?;
            t.kill()?;

            let shown = crate::cli::process(crate::cli::DEV, root)
                .current_dir(project(root))
                .args(["--json", "show", "1"])
                .output()?;
            let shown = crate::cli::json_result(shown, 0)?;
            let saved = &shown["data"]["definition"];
            assert_eq!(
                saved["goal"],
                format!(
                    "!{FIRST_LINE}\n{SECOND_LINE}\nGoal middle one\nGoal middle two\nGoal middle three\nGoal final marker"
                )
            );
            assert_eq!(
                saved["criteria"],
                serde_json::json!(["Export matches the fixture", "All headings are present"])
            );

            let mut changed_defaults = defaults.clone();
            changed_defaults[1] = Some(ModelConfig {
                provider: "codex".into(),
                model: "revised-default".into(),
                effort: Some("medium".into()),
            });
            writer.save_project_overrides(&defaults, &changed_defaults)?;
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("reopened task", |s| s.contains("Readable report"))?;
            if mouse {
                t.click_action("e Edit")?;
            } else {
                t.send("e")?;
            }
            let reopened = t.screen("both criteria reopen in the editor", |s| {
                s.contains("╭ Edit task")
                    && s.contains("Export matches the fixture")
                    && s.contains("All headings are present")
            })?;
            support::record("REOPENED CRITERIA", mouse, &reopened);
            page_goal_from_top(&mut t, mouse, rows, &reopened)?;
            if mouse {
                t.click("All headings are present")?;
                key(&mut t, "Verify: ", "Verify: ▏All headings are present")?;
            } else {
                key(
                    &mut t,
                    "\t\x1b[HVerify: ",
                    "Verify: ▏All headings are present",
                )?;
            }
            key(&mut t, &format!("\x1b[F\r{FIRST_LINE}"), "long names.▏")?;
            let count = t.screen("soft wrap still counts as one criterion", |s| {
                s.contains("Acceptance criteria (one per line) · 3") && s.contains("long names.▏")
            })?;
            support::record("SOFT WRAPPED CRITERION COUNT", mouse, &count);
            if mouse {
                t.click("Approval")?;
            } else {
                t.send("\t\t ")?;
            }
            let draft = t.screen("draft with edited criterion", |s| {
                s.contains("< Needs review >")
            })?;
            assert!(draft.contains("Enter / Ctrl-S: save") && !draft.contains("Enter: new line"));
            support::record("DRAFT APPROVAL", mouse, &draft);
            if mouse {
                t.click_after("╭ Edit task", "Kind")?;
                t.screen("kind advanced to Human", |s| s.contains("< Human >"))?;
                t.click_after("╭ Edit task", "Kind")?;
                t.screen("kind advanced to Docs", |s| s.contains("< Docs >"))?;
            } else {
                key(&mut t, "\x1b[Z  ", "< Docs >")?;
            }
            clear_edit_execution_and_save(&mut t, mouse)?;
            t.screen("new revision stored", |s| {
                s.contains("Pending revision 2") && !s.contains("╭ Task settings")
            })?;
            quit(&mut t)?;
            let task = writer.task(1)?.unwrap();
            assert_eq!(task.revisions.len(), 2);
            assert_eq!(task.revisions[0].lifecycle, "ready");
            assert_eq!(task.revisions[0].definition.executor, defaults[1]);
            assert_eq!(
                task.revisions[0].definition.criteria,
                ["Export matches the fixture", "All headings are present"]
            );
            assert_eq!(task.revisions[1].lifecycle, "draft");
            assert_eq!(task.revisions[1].definition.kind, Kind::Docs);
            assert_eq!(
                task.revisions[1].definition.category.as_deref(),
                Some("documents")
            );
            assert_eq!(
                task.revisions[1].definition.criteria,
                [
                    "Export matches the fixture",
                    "Verify: All headings are present",
                    FIRST_LINE
                ]
            );
            let mut expected = changed_defaults[1].clone().unwrap();
            expected.effort = Some("high".into());
            assert_eq!(task.revisions[1].definition.executor, Some(expected));
        }
    }
    Ok(())
}

fn create_task_with_editors(
    t: &mut Terminal,
    mouse: bool,
    first_line: &str,
    second_line: &str,
) -> Result {
    t.screen("empty", |s| s.contains("No current task."))?;
    if mouse {
        t.click_action("a Add")?;
    } else {
        t.send("a")?;
    }
    let form = t.screen("task authoring fields", |s| {
        s.contains("╭ Add task") && s.contains("[Task settings]")
    })?;
    assert!(
        form.contains("Title") && form.contains("Goal") && form.contains("Acceptance criteria")
    );
    assert!(form.contains("Approval") && !form.contains("Execution provider/model"));
    assert!(form.contains("Enter / Ctrl-S: save") && !form.contains("Enter: new line"));
    t.send("Readable report")?;
    if mouse {
        t.click_after("╭ Add task", "Goal")?;
    } else {
        t.send("\t")?;
    }
    key(
        t,
        &format!("\x1b[200~{first_line}\x1b[201~"),
        "long names.▏",
    )?;
    let wrapped = t.screen("goal wraps across visible rows", |s| {
        s.lines()
            .any(|row| row.contains("Keep the report readable"))
            && s.lines().any(|row| {
                row.contains("long names.▏") && !row.contains("Keep the report readable")
            })
    })?;
    assert!(wrapped.contains("Enter: new line"));
    assert!(wrapped.contains("Ctrl-A: clear"));
    support::record("WRAPPING GOAL", mouse, &wrapped);
    key(t, "\x1b[A\x1b[H  !", "!▏Keep the report readable")?;
    key(t, "\x1b[B\x1b[F", "long names.▏")?;
    key(
        t,
        &format!("\r{second_line}"),
        "Preserve the original labels.▏",
    )?;
    key(
        t,
        "\x1b[200~\r\nGoal middle one\r\nGoal middle two\r\nGoal middle three\r\nGoal final marker  \r\n\x1b[201~",
        "Goal final marker",
    )?;
    if mouse {
        t.click("Acceptance criteria")?;
    } else {
        t.send("\t")?;
    }
    let pasted = key(
        t,
        "\x1b[200~  Export matches the fixture  \r\n  All headings are present  \x1b[201~",
        "All headings are present  ▏",
    )?;
    assert!(
        pasted
            .lines()
            .any(|row| row.contains("Export matches the fixture")
                && !row.contains("All headings are present"))
    );
    assert!(pasted.contains("Acceptance criteria (one per line) · 2"));
    support::record("PASTED CRITERIA", mouse, &pasted);
    view_task_settings(t, mouse)?;
    t.screen("task text survives settings", |s| {
        s.contains("╭ Add task")
            && s.contains("Readable report")
            && s.contains("Goal final marker")
            && s.contains("Export matches the fixture")
            && s.contains("All headings are present  ▏")
    })?;
    if mouse {
        t.click("Apply")?;
    } else {
        t.send("\x13")?;
    }
    t.screen("saved task", |s| {
        on_queue(s) && !s.contains("╭ Add task") && s.contains("Readable report")
    })?;
    Ok(())
}

fn page_goal_from_top(t: &mut Terminal, mouse: bool, rows: u16, reopened: &str) -> Result {
    if mouse {
        let (column, row) = location(reopened, "!Keep the report readable")?;
        t.wheel(true, column as u16, row as u16)?;
    } else {
        key(t, "\t\x1b[1;5H", "▏!Keep the report readable")?;
        t.send("\x1b[6~")?;
    }
    let paged = t.screen("one page reaches the middle goal rows", |s| {
        s.contains(if rows == 22 {
            "▏Preserve the original labels."
        } else {
            "▏Goal middle one"
        }) && !s.contains("Goal final marker")
    })?;
    support::record("GOAL PAGED DOWN", mouse, &paged);
    if mouse {
        t.click("Down")?;
        t.screen("Down pages the focused goal", |s| {
            s.contains(if rows == 22 {
                "▏Goal middle two"
            } else {
                "▏Goal final marker"
            })
        })?;
        t.click("Up")?;
        t.screen("Up pages the focused goal", |s| {
            s.contains(if rows == 22 {
                "▏Preserve the original labels."
            } else {
                "▏Goal middle one"
            })
        })?;
        t.click("Up")?;
        t.screen("goal pages up to the first row", |s| {
            s.contains("▏!Keep the report readable")
        })?;
    } else {
        key(t, "\x1b[5~", "▏!Keep the report readable")?;
    }
    Ok(())
}

fn view_task_settings(t: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        t.click("Task settings")?;
    } else {
        t.send("\x14")?;
    }
    let settings = t.screen("settings show effective defaults", |s| {
        s.contains("╭ Task settings") && s.contains("Default execution: codex/author / high")
    })?;
    assert!(
        settings.contains("Default category: AI → code")
            && settings.contains("Default review lenses: architecture")
    );
    assert!(settings.contains("Execution effort") && settings.contains("Work category"));
    assert!(settings.contains("Ctrl-S: save task") && !settings.contains("[Cancel]"));
    support::record("TASK SETTINGS DEFAULTS", mouse, &settings);
    if !settings.contains("Review lens 5") {
        if mouse {
            t.click("Fields +")?;
        } else {
            t.send(&"\t".repeat(7))?;
        }
        let lenses = t.screen("later lens fields at minimum size", |s| {
            s.contains("╭ Task settings") && s.contains("Review lens 5")
        })?;
        support::record("LATER REVIEW LENSES", mouse, &lenses);
        if mouse {
            t.click("Fields -")?;
            t.screen("back to execution fields", |s| {
                s.contains("Execution provider/model")
            })?;
        }
    }
    if mouse {
        t.click("Back")?;
    } else {
        t.send("\x1b")?;
    }
    Ok(())
}

fn clear_edit_execution_and_save(t: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        t.click("Task settings")?;
    } else {
        t.send("\x14")?;
    }
    let settings = t.screen("edit shows pinned and default execution", |s| {
        s.contains("╭ Task settings")
            && s.contains("Default execution: codex/revised-default / medium")
            && s.contains("codex/author▏")
    })?;
    assert!(
        settings
            .lines()
            .skip_while(|line| !line.contains("Work category"))
            .nth(1)
            .is_some_and(|line| line.contains("< Default >"))
    );
    support::record("EDIT TASK SETTINGS DEFAULTS", mouse, &settings);
    t.send("\x01")?;
    if mouse {
        t.click("Apply")?;
    } else {
        t.send("\x13")?;
    }
    Ok(())
}

#[test]
fn task_authoring_insert_validates_both_panels_and_retries() -> Result {
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            let mut writer = service(root)?;
            writer.create(&[definition("Existing task")], None, true)?;
            let lenses = writer.lenses()?;
            let lens = &lenses[0].lens.name;
            let lens_choice = format!("< {lens} >");
            let mut t = terminal_at(root, cols, rows)?;
            t.send("2")?;
            t.screen("seeded queue", |s| {
                on_queue(s) && s.contains("Existing task")
            })?;
            if mouse {
                t.click_action("i Insert")?;
            } else {
                t.send("i")?;
            }
            let insert = t.screen("real Insert opens", |s| {
                s.contains("╭ Insert task") && s.contains("Before task ID")
            })?;
            assert!(insert.contains("Needs review saves a draft."), "{insert}");
            assert_eq!(insert.contains("Approval"), rows != 22, "{insert}");
            support::record("INSERT FORM", mouse, &insert);
            if rows == 22 {
                if mouse {
                    t.click("Fields +")?;
                } else {
                    t.send(&"\t".repeat(5))?;
                }
                let approval =
                    t.screen("Insert Approval is reachable", |s| s.contains("Approval"))?;
                assert!(
                    approval.contains("Needs review saves a draft."),
                    "{approval}"
                );
                support::record("INSERT APPROVAL", mouse, &approval);
            }
            key(&mut t, "\x14", "╭ Task settings")?;
            let title_refusal = key(&mut t, "\x13", "Task text · Title and goal are required")?;
            assert!(title_refusal.contains("Ctrl-T: task text"));
            support::record("TASK TEXT REFUSAL FROM SETTINGS", mouse, &title_refusal);
            key(&mut t, "\x14", "╭ Insert task")?;
            // Reopen after cancellation so the original attempt cannot create a partial row.
            t.send("\x1b")?;
            t.screen("insert closed", |s| !s.contains("╭ Insert task"))?;
            assert_eq!(writer.snapshot()?.queue.len(), 1);
            key(&mut t, "iInserted task\t", "Inserted task")?;
            let paste = format!("\x1b[200~{}\x1b[201~", "界".repeat(8001));
            let capped = key(&mut t, &paste, "8000-character limit")?;
            support::record("GOAL PASTE LIMIT", mouse, &capped);
            key(&mut t, "\x01Retry goal\tCriterion\x14", "╭ Task settings")?;
            key(&mut t, "\t\t\t\t ", &lens_choice)?;
            key(&mut t, "\x14", "╭ Insert task")?;
            let lens_refusal = key(
                &mut t,
                "\x13",
                "Task settings · Choose a lens in Review lens 1",
            )?;
            assert!(lens_refusal.contains("Ctrl-T: settings"));
            support::record("SETTINGS REFUSAL FROM TASK TEXT", mouse, &lens_refusal);
            assert_eq!(writer.snapshot()?.queue.len(), 1);
            t.send(&format!("\x14\t\t\t  \t{}", " ".repeat(lenses.len())))?;
            t.screen("lens fields corrected", |s| {
                s.contains(&lens_choice) && s.contains("< - >") && s.contains("╭ Task settings")
            })?;
            t.send("\x13")?;
            t.screen("corrected insert saves", |s| {
                s.contains("Inserted task") && !s.contains("╭ Task settings")
            })?;
            quit(&mut t)?;
            let snapshot = writer.snapshot()?;
            assert_eq!(snapshot.queue.len(), 2);
            let saved = snapshot
                .queue
                .iter()
                .find(|task| task.definition().definition.title == "Inserted task")
                .unwrap()
                .definition();
            assert_eq!(saved.definition.goal, "Retry goal");
            assert_eq!(saved.definition.criteria, ["Criterion"]);
            assert_eq!(saved.lenses.len(), 1);
            assert_eq!(&saved.lenses[0].name, lens);
        }
    }
    Ok(())
}

#[test]
fn task_authoring_human_category_refusal_names_settings_and_retries() -> Result {
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            let mut reader = service(root)?;
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("empty project", |s| s.contains("No current task."))?;
            if mouse {
                t.click_action("a Add")?;
            } else {
                t.send("a")?;
            }
            t.screen("Add task opens", |s| s.contains("╭ Add task"))?;
            key(
                &mut t,
                "Write a report\tExplain the result\tCheck the figures",
                "Check the figures▏",
            )?;
            if mouse {
                t.click("[Task settings]")?;
                t.screen("Task settings opens", |s| s.contains("╭ Task settings"))?;
                t.click("Work category")?;
            } else {
                t.send("\x14\t\t ")?;
            }
            t.screen("explicit code category", |s| s.contains("< code >"))?;
            if mouse {
                t.click("[Back]")?;
                t.screen("back to task text", |s| s.contains("╭ Add task"))?;
                t.click_after("╭ Add task", "Kind")?;
                t.screen("Human kind selected", |s| s.contains("< Human >"))?;
                t.click("[Apply]")?;
            } else {
                t.send("\x14\t \x13")?;
            }
            let refusal = t.screen("category refusal points to the hidden panel", |s| {
                s.contains("╭ Add task")
                    && s.contains("Task settings · Human tasks have no work category")
                    && s.contains("Ctrl-T: settings")
            })?;
            support::record("HUMAN CATEGORY REFUSAL", mouse, &refusal);
            assert!(reader.snapshot()?.queue.is_empty());

            key(&mut t, "\x14\t\t   ", "< Default >")?;
            submit_new_task(&mut t, "\x13", "Write a report")?;
            quit(&mut t)?;
            let snapshot = reader.snapshot()?;
            assert_eq!(snapshot.queue.len(), 1);
            let saved = &snapshot.queue[0].definition().definition;
            assert_eq!(saved.kind, Kind::Human);
            assert_eq!(saved.category, None);
            assert_eq!(saved.goal, "Explain the result");
            assert_eq!(saved.criteria, ["Check the figures"]);
        }
    }
    Ok(())
}

#[test]
fn queue_add_sets_execution_model_by_keyboard_and_mouse() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut t = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        100,
        30,
    )?;
    t.screen("empty current", |s| s.contains("No current task."))?;

    let form = key(&mut t, "a\x14", "╭ Task settings")?;
    crate::support::record("KEYBOARD NEW TASK FORM", false, &form);
    let saved = submit_new_task(
        &mut t,
        "\x14Keyboard model task\tGoal\tCriterion\x14codex/worker\thigh\x13",
        "Keyboard model task",
    )?;
    crate::support::record("KEYBOARD MODEL SAVED", false, &saved);
    assert!(on_queue(&saved), "saving a new task shows it in Queue");
    t.click_action("a Add")?;
    let form = t.screen("mouse new task form", |s| s.contains("╭ Add task"))?;
    crate::support::record("MOUSE NEW TASK FORM", true, &form);
    t.click("Title")?;
    type_field(&mut t, "Mouse model task")?;
    t.click("Goal")?;
    type_field(&mut t, "Goal")?;
    t.click("Acceptance criteria")?;
    type_field(&mut t, "Criterion")?;
    t.click("[Task settings]")?;
    t.screen("settings", |s| s.contains("╭ Task settings"))?;
    t.click("Execution provider/model")?;
    type_field(&mut t, "codex/mouse")?;
    t.click("Execution effort")?;
    type_field(&mut t, "low")?;
    t.click("Apply")?;
    let saved = t.screen("mouse model saved", |s| {
        !s.contains("╭ Task settings") && s.contains("Mouse model task")
    })?;
    crate::support::record("MOUSE MODEL SAVED", true, &saved);
    t.send("iInserted model task\tGoal\tCriterion\t\t1\x14codex/insert\tmax\x13")?;
    let inserted = t.screen("keyboard insert committed", |s| {
        on_queue(s)
            && !s.contains("╭ Insert task")
            && !s.contains("╭ Task settings")
            && row_shows(s, "Inserted model task", "Pending")
    })?;
    crate::support::record("INSERTED MODEL SAVED", true, &inserted);
    t.click_action("i Insert")?;
    let form = t.screen("mouse insert task form", |s| {
        s.contains("Before task ID") && s.contains("╭ Insert task")
    })?;
    crate::support::record("MOUSE INSERT TASK FORM", true, &form);
    t.click("Title")?;
    type_field(&mut t, "Mouse inserted task")?;
    t.click("Goal")?;
    type_field(&mut t, "Goal")?;
    t.click("Acceptance criteria")?;
    type_field(&mut t, "Criterion")?;
    t.click("Before task ID")?;
    type_field(&mut t, "2")?;
    t.click("[Task settings]")?;
    t.screen("settings", |s| s.contains("╭ Task settings"))?;
    t.click("Execution provider/model")?;
    type_field(&mut t, "codex/mouse-insert")?;
    t.click("Execution effort")?;
    type_field(&mut t, "medium")?;
    t.click("Apply")?;
    let inserted = t.screen("mouse inserted model saved", |s| {
        on_queue(s)
            && !s.contains("╭ Insert task")
            && !s.contains("╭ Task settings")
            && row_shows(s, "Mouse inserted task", "Pending")
            && s.contains("codex/mouse-insert")
    })?;
    crate::support::record("MOUSE INSERTED MODEL SAVED", true, &inserted);
    quit(&mut t)?;

    let snapshot = service(root)?.snapshot()?;
    assert_eq!(snapshot.queue.len(), 4);
    for (task, model, effort) in [
        (&snapshot.queue[0], "insert", "max"),
        (&snapshot.queue[1], "worker", "high"),
        (&snapshot.queue[2], "mouse-insert", "medium"),
        (&snapshot.queue[3], "mouse", "low"),
    ] {
        assert_eq!(task.revisions.len(), 1);
        assert_eq!(
            task.definition()
                .definition
                .executor
                .as_ref()
                .unwrap()
                .provider,
            "codex"
        );
        assert_eq!(
            task.definition()
                .definition
                .executor
                .as_ref()
                .unwrap()
                .model,
            model
        );
        assert_eq!(
            task.definition()
                .definition
                .executor
                .as_ref()
                .unwrap()
                .effort
                .as_deref(),
            Some(effort)
        );
    }
    Ok(())
}

#[test]
fn queue_add_whitespace_fields_keep_project_model_default() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let old = writer.project_overrides()?;
    let mut defaults = old.clone();
    defaults[1] = Some(ModelConfig {
        provider: "codex".into(),
        model: "default".into(),
        effort: Some("medium".into()),
    });
    writer.save_project_overrides(&old, &defaults)?;
    drop(writer);

    let mut t = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask-dev"),
        root,
        &project(root),
        100,
        30,
    )?;
    let form = key(&mut t, "a\x14", "Default execution: codex/default")?;
    crate::support::record("WHITESPACE DEFAULT FORM", false, &form);
    let saved = submit_new_task(
        &mut t,
        "\x14Default whitespace task\tGoal\tCriterion\x14  \t  \x13",
        "Default whitespace task",
    )?;
    crate::support::record("WHITESPACE DEFAULT SAVED", false, &saved);
    t.send("c")?;
    let models = t.screen("stored default model", |s| {
        s.contains("Execution provider/model") && s.contains("codex/default")
    })?;
    crate::support::record("WHITESPACE DEFAULT MODELS", false, &models);
    submit(
        &mut t,
        "\x1b",
        "╭ Task models and limits",
        "Default whitespace task",
    )?;
    let form = key(&mut t, "a\x14", "Default execution: codex/default")?;
    crate::support::record("WHITESPACE EFFORT FORM", false, &form);
    let saved = submit_new_task(
        &mut t,
        "\x14Trimmed effort task\tGoal\tCriterion\x14  \t  high  \x13",
        "Trimmed effort task",
    )?;
    crate::support::record("TRIMMED EFFORT SAVED", false, &saved);
    quit(&mut t)?;

    let snapshot = service(root)?.snapshot()?;
    assert_eq!(snapshot.queue.len(), 2);
    assert_eq!(
        snapshot.queue[0].definition().definition.executor,
        defaults[1]
    );
    assert_eq!(
        snapshot.queue[1]
            .definition()
            .definition
            .executor
            .as_ref()
            .unwrap()
            .effort
            .as_deref(),
        Some("high")
    );
    Ok(())
}

#[test]
fn real_tui_mouse_approval_mark_done_cancel_copy_and_all_views() -> Result {
    let scratch = support::sandbox()?;
    let mut s = service(scratch.path())?;
    let mut human = definition("Human approval");
    human.kind = Kind::Human;
    s.create(&[human, definition("Cancel and copy")], None, false)?;
    let mut t = terminal(scratch.path())?;
    t.screen("draft", |s| s.contains(" : ! #1 "))?;
    t.click_action("v Approve")?;
    t.screen("approved human task", |s| {
        s.contains(" : ! #1 ") && s.contains("#1 revision 1 approved")
    })?;
    t.click_action("D Mark done")?;
    t.screen("mark done form", |s| {
        s.contains("Mark done #1 Human approval")
    })?;
    t.click("Apply")?;
    t.screen("next", |s| s.contains(" : ! #2 "))?;
    t.click_action("v Approve")?;
    t.screen("approved AI task with missing setup", |s| {
        s.contains(" : ! #2 ") && s.contains("#2 revision 1 approved")
    })?;
    t.click("2 Queue")?;
    t.screen("queue", on_queue)?;
    t.click_action("x Cancel")?;
    t.screen("confirm", |s| s.contains("Cancel #2 Cancel and copy"))?;
    t.click("Apply")?;
    t.screen("cancelled", |s| s.contains("Queue · 0 shown / 0 total"))?;
    t.click("3 History")?;
    // History lists the latest closed task first and selects it.
    t.screen("history", |s| {
        on_history(s) && s.contains("› #2") && row_shows(s, "Cancel and", "Cancelled")
    })?;
    t.click_action("C Copy to queue")?;
    t.screen("copy form", |s| {
        s.contains("Copy to queue #2 Cancel and copy")
    })?;
    t.click("Apply")?;
    t.screen("copied", |s| {
        s.contains(" : ! #3 ") && s.contains("Copied to the queue as #3")
    })?;
    // Use text specific to each destination.
    let anywhere: fn(&str) -> bool = |_| true;
    for (tab, view, text) in [
        ("1 Current", on_current as fn(&str) -> bool, "│Run blocked"),
        ("2 Queue", on_queue, "Cancel and copy"),
        ("3 History", on_history, "Human approv"),
        ("9 Config", anywhere, "Storage: task output"),
    ] {
        t.click(tab)?;
        crate::support::record(
            &format!("REAL {tab}"),
            true,
            &t.screen(tab, |s| view(s) && s.contains(text))?,
        );
    }
    t.click("h About")?;
    crate::support::record(
        "REAL ABOUT",
        true,
        &t.screen("About from Config", |s| s.contains("A visual workspace"))?,
    );
    t.click("Close")?;
    t.screen("back to Config", |s| !s.contains("╭ About "))?;
    key(&mut t, "9e", "Project preferences")?;
    t.click("< Enabled >")?;
    t.screen("disabled", |s| s.contains("< Disabled >"))?;
    submit(&mut t, "\r", "Project preferences", "Mouse: Disabled")?;
    submit(&mut t, "e \r", "Project preferences", "Mouse: Enabled")?;
    crate::support::record("SQLITE STATS", true, &key(&mut t, "S", "Scope:")?);
    submit(&mut t, "\x1b", "Scope:", "Mouse: Enabled")?;
    crate::support::record("SQLITE EVENTS", true, &key(&mut t, "l", "Project events")?);
    submit(&mut t, "\x1b", "Project events", "Mouse: Enabled")?;
    key(&mut t, "?", "Keyboard help")?;
    crate::support::record(
        "SQLITE HELP",
        true,
        &key(&mut t, "\x1b[F", "Changes save immediately")?,
    );
    quit(&mut t)?;
    for (id, lifecycle) in [(1, "succeeded"), (2, "cancelled"), (3, "ready")] {
        assert_eq!(s.task(id)?.unwrap().lifecycle, lifecycle);
    }
    assert!(s.task(1)?.unwrap().attempts.is_empty());
    Ok(())
}

#[test]
fn two_real_windows_reject_stale_forms_and_refresh_external_changes() -> Result {
    let scratch = support::sandbox()?;
    service(scratch.path())?.create(&[definition("Original")], None, true)?;
    let mut a = terminal(scratch.path())?;
    let mut b = terminal(scratch.path())?;
    for t in [&mut a, &mut b] {
        t.screen("original", |s| s.contains("Original"))?;
        key(t, "e", "Edit task")?;
    }
    submit(&mut a, "\x01First writer\r", "╭ Edit task", "First writer")?;
    // A readiness change refreshes the workspace behind the open form. The
    // form must still submit with the version it captured when it was opened.
    service(scratch.path())?.set_check("build", "true", 1000)?;
    b.screen("first writer visible behind the stale form", |s| {
        s.starts_with(" project : ! #1 First writer") && s.contains("╭ Edit task")
    })?;
    crate::support::record(
        "CONFLICT",
        false,
        &key(&mut b, "\x01Stale writer\r", "Task changed elsewhere")?,
    );
    submit(&mut b, "\x1b", "╭ Edit task", "First writer")?;
    quit(&mut a)?;
    quit(&mut b)?;
    assert_eq!(
        service(scratch.path())?.snapshot()?.queue[0]
            .definition()
            .definition
            .title,
        "First writer"
    );
    Ok(())
}

#[test]
fn real_tui_disk_import_export_preview_overwrite_and_atomic_error() -> Result {
    let scratch = support::sandbox()?;
    service(scratch.path())?.create(&[definition("Transfer me")], None, true)?;
    let mut t = terminal(scratch.path())?;
    t.screen("startup", |s| s.contains("Transfer me"))?;
    key(&mut t, "2E", "Export task definitions")?;
    key(&mut t, "\r", "Exported to disk")?;
    let exported = project(scratch.path()).join("tasks.tsv");
    assert!(exported.is_file());
    let definitions = fs::read_to_string(&exported)?;
    // A stale file shows whether a later export replaced it: the message stays the same.
    fs::write(&exported, "stale")?;
    key(&mut t, "E\r", "Overwrite file?")?;
    t.click("Cancel")?;
    t.screen("cancelled", |s| !s.contains("Overwrite file?"))?;
    assert_eq!(fs::read_to_string(&exported)?, "stale");
    key(&mut t, "E\r", "Overwrite file?")?;
    t.click("Apply")?;
    t.screen("exported", |s| {
        !s.contains("Overwrite file?") && s.contains("Exported to disk")
    })?;
    assert_eq!(fs::read_to_string(&exported)?, definitions);
    t.click_action("o Import")?;
    t.screen("import", |s| s.contains("Import task definitions"))?;
    t.click("Apply")?;
    crate::support::record(
        "IMPORT PREVIEW",
        true,
        &t.screen("preview", |s| {
            s.contains("Import preview") && s.contains("Transfer me")
        })?,
    );
    key(&mut t, "999\r", "insertion target is not in this queue")?;
    assert_eq!(service(scratch.path())?.snapshot()?.queue.len(), 1);
    key(&mut t, "\x011\r", " / 2 total · execution order")?;
    t.send("1")?;
    t.screen("Current", |s| on_current(s) && s.contains("#2 "))?;
    quit(&mut t)?;
    Ok(())
}

#[test]
fn real_instances_and_demo_never_share_task_data() -> Result {
    let scratch = support::sandbox()?;
    service(scratch.path())?.create(&[definition("Development only")], None, true)?;
    let mut prod = Terminal::open_project(
        env!("CARGO_BIN_EXE_ktask"),
        scratch.path(),
        &project(scratch.path()),
        70,
        22,
    )?;
    prod.screen("empty production", |s| {
        s.contains("No current task.") && !s.contains("Development only")
    })?;
    let mut demo = Terminal::open_at(env!("CARGO_BIN_EXE_ktask-dev"), scratch.path(), 70, 22)?;
    demo.screen("demo", |s| {
        s.starts_with(" demo workspace : ") && s.contains("Mock workspace")
    })?;
    submit(
        &mut demo,
        "aDemo only\tGoal\tCheck\x13",
        "╭ Add task",
        "Demo only",
    )?;
    quit(&mut demo)?;
    quit(&mut prod)?;
    assert_eq!(service(scratch.path())?.snapshot()?.queue.len(), 1);
    Ok(())
}

#[test]
fn running_guards_and_real_failure_resolution_preserve_attempt_evidence() -> Result {
    use ktask_rs_mk3::storage::execution::StartAttempt;
    let scratch = support::sandbox()?;
    // Mark done stashes a failed attempt's changes, so the project is a Git checkout.
    support::empty_repository(&project(scratch.path()))?;
    let mut s = service(scratch.path())?;
    let mut d = definition("Stored failure");
    d.executor = Some(ModelConfig {
        provider: "codex".into(),
        model: "worker".into(),
        effort: Some("medium".into()),
    });
    let id = s.create(&[d.clone()], None, true)?[0];
    let mut db = Database::open_in(&scratch.path().join("state/ktask-dev"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64;
    let attempt = db.start_attempt(StartAttempt {
        task_id: id,
        expected_version: 1,
        execution_token: "fixture-not-real-execution",
        now_ms: now,
    })?;
    assert!(
        s.create(&[definition("Cannot precede running")], Some(id), true)
            .is_err()
    );
    let running = target(&mut s, id)?;
    assert!(s.revise(running, &d, true).is_err());
    assert!(s.cancel(running, "Running").is_err());
    assert!(s.move_before(running, None).is_err());
    db.connection().execute("UPDATE attempts SET state = 'failed', finished_at_ms = started_at_ms, outcome = 'Recorded fixture failure', failure_category = 'check' WHERE id = ?1", [attempt])?;
    db.connection().execute("INSERT INTO attempt_output(attempt_id, sequence, stream, recorded_at_ms, content) VALUES (?1, 1, 'system', ?2, 'Original evidence retained')", rusqlite::params![attempt, now])?;
    let mut t = terminal(scratch.path())?;
    t.screen("failed", |s| s.contains(" : ✗ #1 "))?;
    t.send("\r")?;
    let details = t.screen("stored failure details", |s| {
        s.contains("Task details / attempts") && s.contains("Outcome: Recorded fixture failure")
    })?;
    crate::support::record("STORED FAILURE", false, &details);
    submit(&mut t, "\x1b", "Task details / attempts", " : ✗ #1 ")?;
    key(&mut t, "D", "Mark done #1 Stored failure")?;
    key(&mut t, "Accepted evidence\r", "Queue complete.")?;
    let overview = key(&mut t, "3\r", "Outcome: Marked done")?;
    assert!(overview.contains("Reason: Accepted evidence"), "{overview}");
    assert!(
        overview.contains(&format!(
            "Last attempt #{attempt}: failed · Recorded fixture failure"
        )),
        "{overview}"
    );
    key(&mut t, "o", "Original evidence retained")?;
    crate::support::record(
        "STORED RESOLUTION",
        false,
        &key(&mut t, "\x1b[F", "Accepted evidence")?,
    );
    quit(&mut t)?;
    let history = s.snapshot()?.history.remove(0);
    assert_eq!(history.lifecycle, "succeeded_override");
    assert_eq!(history.attempts[0].state, "failed");
    assert_eq!(
        history.attempts[0].outcome.as_deref(),
        Some("Recorded fixture failure")
    );
    Ok(())
}

#[test]
fn real_forms_save_drafts_all_model_roles_limits_and_reject_without_blocking() -> Result {
    let scratch = support::sandbox()?;
    service(scratch.path())?.create(&[definition("Keep ready")], None, true)?;
    let mut t = terminal(scratch.path())?;
    t.screen("ready", |s| s.contains("Keep ready"))?;
    key(
        &mut t,
        "e\x01Proposed title\t\t\t\t \r",
        "Pending revision 2",
    )?;
    t.send("nKeep old inputs\r")?;
    t.screen("draft rejected", |s| {
        !s.contains("╭ Reject revision") && !s.contains("Pending revision") && s.contains("Saved")
    })?;
    t.screen("ready survived", |s| {
        s.contains("Keep ready") && !s.contains("Pending revision")
    })?;
    t.click_action("c Models")?;
    crate::support::record(
        "STORED MODEL FORM",
        true,
        &t.screen("models", |s| s.contains("Execution provider/model"))?,
    );
    key(&mut t, "malformed\r", "Use provider/model (for example")?;
    key(&mut t, "\x01codex/executor\tlow\t\x017\t  ", "< 6 h >")?;
    key(&mut t, "\t ", "< 30 min >")?;
    crate::support::record(
        "STORED MODEL LIMITS",
        true,
        &t.screen("limits", |s| s.contains("Attempt limit"))?,
    );
    t.click("Apply")?;
    t.screen("saved", |s| {
        !s.contains("╭ Task models and limits") && s.contains("Saved")
    })?;
    key(&mut t, "2i", "Insert task")?;
    submit(
        &mut t,
        "Earlier task\tGoal\tCheck\t\t1\r",
        "╭ Insert task",
        "Earlier task",
    )?;
    key(&mut t, "m\x1b[B", "After:  #1 Keep ready")?;
    submit(&mut t, "\r", "Move pending task", "Saved")?;
    key(&mut t, "m\x1b[A", "Before: #1 Keep ready")?;
    t.send("\r")?;
    t.screen("order restored", |s| {
        on_queue(s) && s.contains("#2 ") && !s.contains("Move pending task")
    })?;
    t.send("1")?;
    t.screen("Current", |s| on_current(s) && s.contains("#2 "))?;
    quit(&mut t)?;
    let snapshot = service(scratch.path())?.snapshot()?;
    let d = &snapshot.queue[1].definition().definition;
    assert_eq!(d.title, "Keep ready");
    assert_eq!(d.attempt_limit, Some(7));
    assert_eq!(
        d.timeout_ms,
        Some(ktask_rs_mk3::application::limits::TASK_LIMIT_MS)
    );
    assert_eq!(
        d.stage_timeout_ms,
        Some(ktask_rs_mk3::application::limits::STAGE_LIMIT_MS)
    );
    assert_eq!(d.executor.as_ref().unwrap().model, "executor");
    assert_eq!(d.executor.as_ref().unwrap().effort.as_deref(), Some("low"));
    Ok(())
}

#[test]
fn sqlite_queue_and_history_handle_240_tasks_in_execution_order() -> Result {
    let scratch = support::sandbox()?;
    let mut s = service(scratch.path())?;
    let definitions = (1..=240)
        .map(|n| {
            let mut d = definition(&format!("Durable task {n}"));
            if n <= 120 {
                d.kind = Kind::Human;
            }
            d
        })
        .collect::<Vec<_>>();
    let ids = s.create(&definitions, None, true)?;
    for id in &ids[..120] {
        s.mark_done(
            VersionedTask {
                id: *id,
                version: 1,
            },
            "",
        )?;
    }
    let mut t = terminal(scratch.path())?;
    t.screen("large stored queue", |s| s.contains(" : ! #121 "))?;
    t.send("2\x1b[F")?;
    t.screen("Queue end", |s| {
        on_queue(s) && s.contains("Durable task 240")
    })?;
    crate::support::record(
        "LARGE SQLITE QUEUE",
        false,
        &t.screen("last page", |s| s.contains("120 / 120"))?,
    );
    t.send("3\x1b[H")?;
    let history = t.screen("first history row", |s| {
        s.contains("History · 1 / 120") && s.contains("#120") && s.contains("Attempts Time Usage")
    })?;
    crate::support::record("LARGE SQLITE HISTORY", false, &history);
    let details = key(&mut t, "\r", "Task details / attempts")?;
    assert!(details.contains("Durable task 120"), "{details}");
    crate::support::record("LARGE SQLITE HISTORY DETAILS", false, &details);
    close_details(&mut t, |s| s.contains("History · 1 / 120"))?;
    submit(
        &mut t,
        "/Durable task 1\r",
        "Enter Apply search",
        "Search: Durable task 1",
    )?;
    t.send("2")?;
    t.screen("Queue", |s| on_queue(s) && s.contains("Durable task 240"))?;
    t.send("1")?;
    t.screen("Current", |s| on_current(s) && s.contains("#121 "))?;
    quit(&mut t)?;
    assert_eq!(s.snapshot()?.queue.len(), 120);
    Ok(())
}

#[test]
fn move_mode_previews_and_commits_full_order_on_a_filtered_240_task_queue() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let alpha = "Prepare the next release for Linux alpha";
    let beta = "Prepare the next release for Linux beta";
    // The 240-task queue is built once; every size and input path starts from a copy of it.
    {
        let (mut writer, _) = running_fixture(root, "Running first")?;
        let definitions: Vec<_> = (2..=240)
            .map(|id| {
                let mut task = match id {
                    2 => definition("Hidden human review"),
                    3 => runnable(alpha),
                    4 => runnable(beta),
                    _ => definition(&format!("Durable task {id}")),
                };
                if id == 2 {
                    task.kind = Kind::Human;
                }
                if matches!(id, 3 | 4) {
                    task.executor.as_mut().unwrap().model =
                        "fixture-model-with-a-long-name-that-must-yield-to-titles".into();
                }
                task
            })
            .collect();
        writer.create(&definitions, None, true)?;
    }
    let fixture = scratch.snapshot()?;
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            fixture.restore()?;
            let mut writer = service(root)?;
            // The stored order answers what a preview, a cancel or a refused move changed.
            // The whole queue is read through the application once, after the move.
            let stored = Database::open_in(&root.join("state/ktask-dev"))?;
            let order = || -> Result<Vec<i64>> {
                let mut tasks = stored.connection().prepare(
                    "SELECT id FROM tasks WHERE closed_at_ms IS NULL ORDER BY order_key",
                )?;
                let ids = tasks.query_map([], |row| row.get(0))?;
                Ok(ids.collect::<rusqlite::Result<_>>()?)
            };
            let original = order()?;
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("first task awaits reconciliation", |s| {
                s.contains(" : ‖ #1 ") && s.contains("│Runner stopped")
            })?;
            tab(&mut t, mouse, "2 Queue")?;
            let queue = t.screen("both distinct titles fit", |s| {
                on_queue(s) && s.contains(alpha) && s.contains(beta)
            })?;
            assert_eq!(queue.contains("╮╭ Details "), cols >= 100, "{queue}");
            support::record("QUEUE TITLES AT FULL LENGTH", mouse, &queue);
            if mouse {
                t.click("f Filter")?;
                t.screen("AI filter applied", |s| s.contains("239 shown / 240 total"))?;
                t.click(beta)?;
            } else {
                t.send("fjj")?;
            }
            let selected = t.screen("filtered selected row", |s| {
                s.contains("Filter: AI")
                    && s.contains("› #4 ")
                    && !s.contains("[Human] Hidden human review")
            })?;
            support::record("FILTERED QUEUE", mouse, &selected);
            if mouse && cols >= 100 {
                t.click("Goal:")?;
                t.click("╮")?;
            }
            let enter = |t: &mut Terminal, label| if mouse { t.click(label) } else { t.send("\r") };
            enter(&mut t, "Enter Details")?;
            let details = t.screen("explicit details opens the selected task", |s| {
                s.contains("Task details / attempts") && s.contains(beta)
            })?;
            support::record("EXPLICIT QUEUE DETAILS", mouse, &details);
            close_details(&mut t, |s| s.contains("› #4 "))?;

            control(&mut t, mouse, "m Move")?;
            let start = t.screen("proposal starts at the selected task's position", |s| {
                s.contains("Move pending task")
                    && s.contains("position 4 / 240")
                    && s.contains("Before: #5 Durable task 5")
            })?;
            support::record("ENTER MOVE MODE", mouse, &start);
            if mouse {
                t.click("End")?;
            } else {
                t.send("\x1b[F")?;
            }
            let end = t.screen("move preview reaches the last page", |s| {
                s.contains("position 240 / 240") && s.contains("After:  #240 Durable task 240")
            })?;
            support::record("MOVE DESTINATION AT END", mouse, &end);
            if mouse {
                t.wheel(false, 10, 10)?;
            } else {
                t.send("\x1b[5~")?;
            }
            t.screen("move mode scrolls up from the end", |s| {
                s.contains("Move pending task") && !s.contains("position 240 / 240")
            })?;
            if mouse {
                t.click("Top")?;
                t.screen("move mode returns to the first legal position", |s| {
                    s.contains("position 2 / 240")
                })?;
                t.click_after("Before:", &format!("#3 {alpha}"))?;
            } else {
                t.send("\x1b[H\x1b[B")?;
            }
            let proposed = t.screen("proposal shows hidden actual neighbor", |s| {
                s.contains("position 3 / 240")
                    && s.contains("After:  #2 Hidden human review")
                    && s.contains(&format!("Before: #3 {alpha}"))
            })?;
            support::record("PREVIEW MOVE ACROSS FILTERED TASK", mouse, &proposed);
            if mouse {
                t.click("#1 Running · Running first")?;
                t.click("Top")?;
            } else {
                t.send("\x1b[A\x1b[A")?;
            }
            let guarded = t.screen("earliest destination is behind running work", |s| {
                s.contains("position 2 / 240")
                    && s.contains("After:  #1 Running first")
                    && s.contains("Before: #2 Hidden human review")
            })?;
            support::record("CANNOT PROPOSE BEFORE RUNNING", mouse, &guarded);
            if mouse {
                t.click("Esc Cancel")?;
            } else {
                t.send("\x1b")?;
            }
            let canceled = t.screen("cancel preserves the task and filter", |s| {
                on_queue(s) && s.contains("› #4 ") && s.contains("Filter: AI")
            })?;
            support::record("MOVE CANCELLED", mouse, &canceled);
            assert_eq!(order()?, original);

            let propose = |t: &mut Terminal| -> Result {
                control(t, mouse, "m Move")?;
                t.screen("move reopened", |s| {
                    s.contains("Move pending task") && s.contains("After:  #3")
                })?;
                if mouse {
                    t.click_after("Before:", &format!("#3 {alpha}"))?;
                } else {
                    t.send("\x1b[A")?;
                }
                Ok(())
            };
            propose(&mut t)?;
            t.screen("gap ready before concurrent edit", |s| {
                s.contains("After:  #2 Hidden human review")
            })?;
            let inserted = writer.create(&[definition("Concurrent neighbor")], Some(3), true)?[0];
            let edited = order()?;
            enter(&mut t, "Enter Apply move")?;
            let conflict = t.screen("changing the destination gap prevents a stale move", |s| {
                s.contains("Queue position changed elsewhere") && s.contains("Move pending task")
            })?;
            support::record("DESTINATION CHANGED ELSEWHERE", mouse, &conflict);
            assert_eq!(order()?, edited);
            if mouse {
                t.click("Esc Cancel")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("queue refreshed with inserted task", |s| {
                s.contains("240 shown / 241 total") && s.contains("› #4 ")
            })?;
            propose(&mut t)?;
            let retried = t.screen("reopened move previews the new neighbor", |s| {
                s.contains(&format!("After:  #{inserted} Concurrent neighbor"))
                    && s.contains(&format!("Before: #3 {alpha}"))
            })?;
            support::record("RETRY PREVIEWS NEW NEIGHBORS", mouse, &retried);
            enter(&mut t, "Enter Apply move")?;
            let moved = t.screen("applied move preserves filter and selection", |s| {
                on_queue(s)
                    && s.contains("Saved")
                    && s.contains("› #4 ")
                    && s.contains("Filter: AI")
            })?;
            support::record("MOVE APPLIED AND SELECTED", mouse, &moved);
            quit(&mut t)?;
            let mut expected = edited;
            expected.swap(3, 4);
            assert_eq!(order()?, expected);
            drop(stored);
            let queue = writer.snapshot()?.queue;
            let shown: Vec<_> = queue.into_iter().map(|task| task.id).collect();
            assert_eq!(shown, expected);
            drop(writer);
        }
    }
    Ok(())
}

#[test]
fn large_current_log_stays_responsive_to_mouse_motion_and_screen_switches() -> Result {
    // One read's worth of motion reports (12 bytes each); a larger burst can split a report.
    const POINTER_MOVES: usize = 60;
    for (cols, rows) in [(70, 22), (120, 30)] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        let (mut writer, run) = running_fixture(root, "Large current log")?;
        let pending: Vec<_> = (0..200)
            .map(|i| definition(&format!("Pending {i}")))
            .collect();
        writer.create(&pending, None, true)?;
        let line =
            "Large task output: retain every line without rewrapping on every pointer move.\n";
        writer.output(&run, "stdout", &line.repeat(28_000))?;
        writer.output(&run, "stdout", "LAST LOG MARKER")?;
        let mut t = Terminal::open_project(
            env!("CARGO_BIN_EXE_ktask-dev"),
            root,
            &project(root),
            cols,
            rows,
        )?;
        t.screen("workflow ready", |s| s.contains("╭ Workflow "))?;
        t.send("o")?;
        crate::support::record(
            "LARGE CURRENT",
            false,
            &t.screen("large log loaded", |s| s.contains("LAST LOG MARKER"))?,
        );
        // Hover changes nothing on screen, so it must not redraw; the unit test
        // redraws_reuse_wrapped_rows covers what a redraw costs.
        let frames = t.redraw_count();
        t.send(&"\x1b[<35;50;12M".repeat(POINTER_MOVES))?;
        t.click("2 Queue")?;
        let queue = t.screen("queue after pointer flood", |s| {
            s.contains("Queue · 201 shown")
        })?;
        let redraws = t.redraw_count() - frames;
        println!("POINTER FLOOD {cols}x{rows}: {redraws} redraws");
        crate::support::record("POINTER FLOOD", true, &queue);
        assert!(
            redraws < POINTER_MOVES,
            "{POINTER_MOVES} pointer moves caused {redraws} redraws"
        );
        t.send("1")?;
        t.screen("current revisited", |s| s.contains("LAST LOG MARKER"))?;
        t.send("2")?;
        crate::support::record(
            "KEYBOARD QUEUE",
            true,
            &t.screen("keyboard queue", |s| s.contains("Queue · 201 shown"))?,
        );
        writer.output(&run, "stdout", "NEW OUTPUT INVALIDATES CACHE")?;
        t.send("1")?;
        crate::support::record(
            "CURRENT CACHE UPDATED",
            true,
            &t.screen("new output visible", |s| {
                s.contains("NEW OUTPUT INVALIDATES CACHE")
            })?,
        );
        writer.output(&run, "stdout", "OUTPUT DURING CONTINUOUS HOVER")?;
        // The pointer keeps moving; the synchronised frame includes the stored output.
        t.send("\x1b[<35;45;12M")?;
        let rested = t.still("output shown during hover", |s| {
            s.contains("OUTPUT DURING CONTINUOUS HOVER")
        })?;
        crate::support::record("CURRENT REFRESH DURING HOVER", true, &rested);
        quit(&mut t)
            .map_err(|error| format!("quit after continuous hover at {cols}x{rows}: {error}"))?;
    }
    Ok(())
}

/// Applies the open dialog: Enter by keyboard, its [Apply] button by mouse.
fn apply(t: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        t.click("Apply")
    } else {
        t.send("\r")
    }
}
/// Presses a task control by its key or clicks its labelled button, e.g. "x Cancel".
fn control(t: &mut Terminal, mouse: bool, button: &str) -> Result {
    if mouse {
        t.click_action(button)
    } else {
        t.send(&button[..1])
    }
}
fn tab(t: &mut Terminal, mouse: bool, label: &str) -> Result {
    if mouse {
        t.click(label)
    } else {
        t.send(&label[..1])
    }
}
fn resolution(service: &mut Service, id: i64) -> Result<(String, Option<String>)> {
    let task = service.task(id)?.unwrap();
    Ok((task.status, task.resolution_reason))
}

#[test]
fn cancel_pending_from_current_and_queue_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        service(root)?.create(
            &[
                definition("Cancel from current"),
                definition("Stays pending"),
                definition("Cancel from queue"),
            ],
            None,
            true,
        )?;
        let mut t = terminal_at(root, 120, 34)?;
        t.screen("pending current", |s| s.contains(" : ! #1 "))?;
        control(&mut t, mouse, "x Cancel")?;
        let form = t.screen("cancel current form", |s| {
            s.contains("Cancel #1 Cancel from current") && s.contains("Reason (optional)")
        })?;
        crate::support::record("CANCEL CURRENT FORM", mouse, &form);
        if mouse {
            t.click("Reason (optional)")?;
        }
        type_field(&mut t, "Not needed")?;
        apply(&mut t, mouse)?;
        t.screen("current cancelled", |s| {
            !s.contains("Cancel #1") && s.contains(" : ! #2 ")
        })?;
        tab(&mut t, mouse, "2 Queue")?;
        t.screen("queue", |s| on_queue(s) && s.contains("› #2"))?;
        if mouse {
            t.click("#3   ")?;
        } else {
            t.send("j")?;
        }
        t.screen("queued task selected", |s| s.contains("› #3"))?;
        control(&mut t, mouse, "x Cancel")?;
        t.screen("cancel queued form", |s| {
            s.contains("Cancel #3 Cancel from queue")
        })?;
        apply(&mut t, mouse)?;
        let screen = t.screen("queued task cancelled", |s| {
            !s.contains("Cancel #3") && s.contains(" / 1 total · execution order")
        })?;
        crate::support::record("CANCELLED FROM QUEUE", mouse, &screen);
        tab(&mut t, mouse, "3 History")?;
        let history = t.screen("both cancelled in history", |s| {
            on_history(s)
                && row_shows(s, "Cancel from current", "Cancelled")
                && row_shows(s, "Cancel from queue", "Cancelled")
        })?;
        crate::support::record("CANCELLED HISTORY", mouse, &history);
        quit(&mut t)?;
        let mut reader = service(root)?;
        assert_eq!(
            resolution(&mut reader, 1)?,
            ("cancelled".into(), Some("Not needed".into()))
        );
        assert_eq!(
            resolution(&mut reader, 3)?,
            ("cancelled".into(), Some("Cancelled by owner".into()))
        );
        assert_eq!(reader.task(2)?.unwrap().status, "ready");
    }
    Ok(())
}

#[test]
fn supersede_pending_requires_known_replacing_ids_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        scratch.hold_observer()?;
        let root = scratch.path();
        service(root)?.create(
            &[
                definition("Replaced work"),
                definition("Replacement one"),
                definition("Replacement two"),
            ],
            None,
            true,
        )?;
        let mut t = terminal_at(root, 120, 34)?;
        t.screen("pending current", |s| s.contains(" : ! #1 "))?;
        control(&mut t, mouse, "R Supersede")?;
        let form = t.screen("supersede form", |s| {
            s.contains("Supersede #1 Replaced work")
                && s.contains("Replaced by task IDs (comma separated)")
        })?;
        crate::support::record("SUPERSEDE FORM", mouse, &form);
        let before = storage_contents(root)?;
        apply(&mut t, mouse)?;
        let blank = t.screen("blank IDs refused", |s| {
            s.contains("Name at least one replacing task") && s.contains("Supersede #1")
        })?;
        crate::support::record("SUPERSEDE BLANK", mouse, &blank);
        if mouse {
            t.click("Replaced by task IDs")?;
        }
        type_field(&mut t, "99")?;
        apply(&mut t, mouse)?;
        let unknown = t.screen("unknown ID refused", |s| {
            s.contains("Task #99 is not in this project") && s.contains("Supersede #1")
        })?;
        crate::support::record("SUPERSEDE UNKNOWN", mouse, &unknown);
        assert_eq!(storage_contents(root)?, before);
        if mouse {
            t.click("Replaced by task IDs")?;
        }
        t.send("\x01")?;
        type_field(&mut t, "2, 3")?;
        if mouse {
            t.click("Reason (optional)")?;
        } else {
            t.send("\t")?;
        }
        type_field(&mut t, "Split up")?;
        apply(&mut t, mouse)?;
        t.screen("superseded", |s| {
            !s.contains("Supersede #1") && s.contains(" : ! #2 ")
        })?;
        tab(&mut t, mouse, "3 History")?;
        let history = t.screen("superseded in history", |s| {
            on_history(s) && row_shows(s, "Replaced work", "Superseded")
        })?;
        crate::support::record("SUPERSEDED HISTORY", mouse, &history);
        quit(&mut t)?;
        let mut reader = service(root)?;
        assert_eq!(
            resolution(&mut reader, 1)?,
            (
                "superseded".into(),
                Some("Superseded by #2, #3: Split up".into())
            )
        );
        let db = Database::open_in(&root.join("state/ktask-dev"))?;
        let mut links = db
            .connection()
            .prepare("SELECT task_id,related_task_id,kind FROM task_links ORDER BY task_id")?;
        let links = links
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<Vec<(i64, i64, String)>>>()?;
        assert_eq!(
            links,
            [(2, 1, "replaces".to_owned()), (3, 1, "replaces".to_owned())]
        );
    }
    Ok(())
}

#[test]
fn copy_to_queue_from_history_for_done_cancelled_and_superseded_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        let mut writer = service(root)?;
        writer.create(
            &[
                definition("Done original"),
                definition("Cancelled original"),
                definition("Superseded original"),
                definition("Replacement"),
            ],
            None,
            true,
        )?;
        let done = target(&mut writer, 1)?;
        writer.mark_done(done, "Finished by hand")?;
        let cancelled = target(&mut writer, 2)?;
        writer.cancel(cancelled, "")?;
        let superseded = target(&mut writer, 3)?;
        writer.supersede(superseded, &[4], "")?;
        let originals = (1..=3)
            .map(|id| resolution(&mut writer, id))
            .collect::<Result<Vec<_>>>()?;
        drop(writer);
        let mut t = terminal_at(root, 120, 34)?;
        t.screen("startup", |s| on_current(s) && s.contains(" #4 "))?;
        // History lists #3, #2, #1; the copies become #5, #6 and #7.
        for (id, title, state, copy) in [
            (1, "Done original", "Done", 5),
            (2, "Cancelled original", "Cancelled", 6),
            (3, "Superseded original", "Superseded", 7),
        ] {
            tab(&mut t, mouse, "3 History")?;
            t.screen("history", |s| on_history(s) && row_shows(s, title, state))?;
            if mouse {
                t.click(&format!("#{id}   "))?;
            } else {
                t.send(&format!("\x1b[H{}", "j".repeat(3 - id as usize)))?;
            }
            t.still("original selected", |s| s.contains(&format!("› #{id}")))?;
            control(&mut t, mouse, "C Copy to queue")?;
            let form = t.screen("copy form", |s| {
                s.contains(&format!("Copy to queue #{id} {title}"))
                    && s.contains("Before task ID (blank = end of Queue)")
            })?;
            crate::support::record(&format!("COPY FORM {state}"), mouse, &form);
            // The mouse copies the done task to the front, before #4.
            if mouse && id == 1 {
                t.click("Before task ID")?;
                type_field(&mut t, "4")?;
            }
            apply(&mut t, mouse)?;
            let queue = t.screen("copied", |s| {
                on_queue(s) && s.contains(&format!("Copied to the queue as #{copy}"))
            })?;
            crate::support::record(&format!("COPIED {state}"), mouse, &queue);
        }
        quit(&mut t)?;
        let mut reader = service(root)?;
        let order = reader
            .snapshot()?
            .queue
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>();
        assert_eq!(order, if mouse { [5, 4, 6, 7] } else { [4, 5, 6, 7] });
        for (offset, original) in originals.iter().enumerate() {
            let id = offset as i64 + 1;
            assert_eq!(&resolution(&mut reader, id)?, original);
            let copy = reader.task(id + 4)?.unwrap();
            assert_eq!(copy.status, "ready");
            assert_eq!(
                copy.definition().definition,
                reader.task(id)?.unwrap().definition().definition
            );
        }
        let db = Database::open_in(&root.join("state/ktask-dev"))?;
        let derived: Vec<(i64, i64)> = db
            .connection()
            .prepare("SELECT task_id,related_task_id FROM task_links WHERE kind='derived_from' ORDER BY task_id")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(derived, [(5, 1), (6, 2), (7, 3)]);
    }
    Ok(())
}

#[test]
fn mark_done_failed_current_and_pending_queue_task_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        // Mark done stashes a failed attempt's changes, so the project is a Git checkout.
        support::empty_repository(&project(root))?;
        let (failed, attempt) = failed_task(root)?;
        let pending = service(root)?.create(&[definition("Pending done")], None, true)?[0];
        let mut t = terminal_at(root, 120, 34)?;
        t.screen("failed current", |s| s.contains(" : ✗ #1 "))?;
        control(&mut t, mouse, "D Mark done")?;
        let form = t.screen("mark done failed form", |s| {
            s.contains("Mark done #1 Failed current") && s.contains("Reason (optional)")
        })?;
        crate::support::record("MARK DONE FAILED FORM", mouse, &form);
        if mouse {
            t.click("Reason (optional)")?;
        }
        type_field(&mut t, "Accepted as is")?;
        apply(&mut t, mouse)?;
        let done = t.screen("failed marked done", |s| {
            s.contains("#1 marked done") && s.contains(" : ! #2 ")
        })?;
        crate::support::record("MARKED FAILED DONE", mouse, &done);
        tab(&mut t, mouse, "2 Queue")?;
        t.screen("queue", |s| on_queue(s) && s.contains("› #2"))?;
        control(&mut t, mouse, "D Mark done")?;
        t.screen("mark done pending form", |s| {
            s.contains("Mark done #2 Pending done")
        })?;
        apply(&mut t, mouse)?;
        t.screen("pending marked done", |s| {
            s.contains("#2 marked done") && s.contains(" : No current task")
        })?;
        tab(&mut t, mouse, "3 History")?;
        let history = t.screen("both done in history", |s| {
            on_history(s)
                && row_shows(s, "Failed current", "Done")
                && row_shows(s, "Pending done", "Done")
        })?;
        crate::support::record("MARKED DONE HISTORY", mouse, &history);
        quit(&mut t)?;
        let mut reader = service(root)?;
        assert_eq!(
            resolution(&mut reader, failed)?,
            ("succeeded_override".into(), Some("Accepted as is".into()))
        );
        let kept = reader.task(failed)?.unwrap().attempts.remove(0);
        assert_eq!((kept.id, kept.state.as_str()), (attempt, "failed"));
        assert_eq!(
            kept.outcome.as_deref(),
            Some("Failed check with review finding")
        );
        assert_eq!(
            resolution(&mut reader, pending)?,
            (
                "succeeded_override".into(),
                Some("Marked done by owner".into())
            )
        );
        assert!(reader.task(pending)?.unwrap().attempts.is_empty());
    }
    Ok(())
}

#[test]
fn history_details_explain_manual_closure_and_hide_empty_evidence() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let (failed, attempt) = failed_task(root)?;
    // The runner had pinned and prepared the destination before the check failed.
    Database::open_in(&root.join("state/ktask-dev"))?
        .connection()
        .execute(
            "INSERT INTO attempt_delivery(attempt_id,mode,remote,destination_url,base_branch,stage)
         VALUES (?1,'direct','origin','https://github.com/owner/repo.git','main','work')",
            [attempt],
        )?;
    let mut writer = service(root)?;
    let failed_target = target(&mut writer, failed)?;
    writer.mark_done(failed_target, "Accepted manually after the failed check")?;
    let mut human = definition("Human task");
    human.kind = Kind::Human;
    let ids = writer.create(
        &[
            human,
            definition("Cancelled task"),
            definition("Replaced task"),
        ],
        None,
        true,
    )?;
    let human = target(&mut writer, ids[0])?;
    writer.mark_done(human, "Owner delivered the work")?;
    let cancelled = target(&mut writer, ids[1])?;
    writer.cancel(cancelled, "Request withdrawn")?;
    let replacement = writer.create(&[definition("Replacement work")], None, true)?[0];
    let superseded = target(&mut writer, ids[2])?;
    writer.supersede(superseded, &[replacement], "Requirements changed")?;
    drop(writer);

    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("started", |s| s.contains("3 History"))?;
            tab(&mut t, mouse, "3 History")?;
            t.screen("history", on_history)?;
            for (id, outcome, reason) in [
                (ids[2], "Superseded", "Requirements changed"),
                (ids[1], "Cancelled", "Request withdrawn"),
                (ids[0], "Owner completed", "Owner delivered the work"),
                (
                    failed,
                    "Marked done",
                    "Accepted manually after the failed check",
                ),
            ] {
                let row = format!("#{id}");
                if mouse {
                    t.click(&format!("{row} "))?;
                }
                t.still("history selection", |s| s.contains(&format!("› {row} ")))?;
                if mouse {
                    t.click_action("Enter Details")?;
                } else {
                    t.send("\r")?;
                }
                let details = t.screen("history outcome and reason", |s| {
                    s.contains(&format!("Outcome: {outcome}")) && s.contains(reason)
                })?;
                support::record(outcome, mouse, &details);
                if id == failed {
                    assert!(
                        details.contains("Intended destination: origin/main"),
                        "{details}"
                    );
                    assert!(details.contains("Not pushed"), "{details}");
                    assert!(
                        !details.contains("Push confirmation unavailable"),
                        "{details}"
                    );
                    assert!(details.contains(&format!("Last attempt #{attempt}: failed")));
                    assert!(details.contains("Failed check with review finding"));
                    assert!(details.contains("[Failures]"));
                } else {
                    assert!(details.contains("Delivery: No attempt recorded"));
                    for control in [
                        "Summary",
                        "Reviews",
                        "Failures",
                        "Results",
                        "Output",
                        "Transcripts",
                        "Prev attempt",
                        "Next attempt",
                        "Older",
                        "Newer",
                        "Find",
                    ] {
                        assert!(!details.contains(&format!("[{control}]")), "{details}");
                    }
                    if !mouse {
                        t.send("[]voft<>.,/")?;
                        t.still("irrelevant shortcuts preserve the overview", |s| {
                            s == details
                        })?;
                    }
                }
                if mouse {
                    t.click_action("Close")?;
                    t.screen("history again", |s| {
                        on_history(s) && !s.contains("Task details / attempts")
                    })?;
                } else {
                    close_details(&mut t, on_history)?;
                    t.send("j")?;
                }
            }
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn history_distinguishes_an_interrupted_push_from_never_pushed() -> Result {
    use ktask_rs_mk3::application::{configuration::DeliveryConfig, delivery::Stage};

    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let base = "1".repeat(40);
    let older_head = "2".repeat(40);
    let head = "3".repeat(40);
    let config = DeliveryConfig {
        mode: "pr".into(),
        ..DeliveryConfig::default()
    };
    let destination = "https://github.com/owner/repo.git";
    for prior_push in [false, true] {
        let title = if prior_push {
            "Interrupted second push"
        } else {
            "Interrupted publication"
        };
        let id = writer.create(&[runnable(title)], None, true)?[0];
        let version = target(&mut writer, id)?;
        let run = writer.begin_run(version, &format!("fixture-pr-push-{id}"), &base, false)?;
        writer.ensure_attempt_delivery(&run, &config, Some("ktask/topic"), destination)?;
        writer.finish_delivery_prepare(&run, &base)?;
        if prior_push {
            writer.delivery_branch(&config)?;
            writer.delivery_stage(&run, Stage::Checkpointed, Some(&older_head), Some(&base))?;
            writer.record_delivery_tip(&run, None, &older_head)?;
        }
        writer.delivery_stage(&run, Stage::Checkpointed, Some(&head), Some(&base))?;
        writer.delivery_push_intent(&run, &head, if prior_push { &older_head } else { "" })?;
        writer.finish_run(
            &run,
            "interrupted",
            Some("interrupted"),
            "Interrupted before push acknowledgement",
            None,
        )?;
        let version = target(&mut writer, id)?;
        writer.mark_done(version, "Owner closed the task")?;
    }
    drop(writer);

    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("started", |s| s.contains("3 History"))?;
            tab(&mut t, mouse, "3 History")?;
            t.screen("history", on_history)?;
            for prior_push in [true, false] {
                if !prior_push {
                    if mouse {
                        t.click("Interrupted publication")?;
                    } else {
                        t.send("j")?;
                    }
                    t.screen("first push task selected", |s| s.contains("› #1 "))?;
                }
                if mouse {
                    t.click_action("Enter Details")?;
                } else {
                    t.send("\r")?;
                }
                let details = t.screen("push intent without a confirmation", |s| {
                    s.contains("Outcome: Marked done")
                        && s.contains("Push confirmation unavailable")
                })?;
                let destination = if prior_push {
                    "Delivery"
                } else {
                    "Intended destination"
                };
                assert!(
                    details.contains(&format!("{destination}: origin/ktask/topic → main")),
                    "{details}"
                );
                assert!(details.contains(&format!("Commit: {head}")), "{details}");
                assert!(!details.contains("Not pushed"), "{details}");
                let frame = if prior_push {
                    assert!(
                        details.contains(&format!("Push confirmed for {older_head}")),
                        "{details}"
                    );
                    "OLDER PUSH CONFIRMED"
                } else {
                    assert!(!details.contains("Push confirmed"), "{details}");
                    "PUSH ACKNOWLEDGEMENT MISSING"
                };
                support::record(frame, mouse, &details);
                close_details(&mut t, on_history)?;
            }
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn history_keeps_earlier_pushes_and_labels_unchanged_verified_revisions() -> Result {
    use ktask_rs_mk3::application::{configuration::DeliveryConfig, delivery::Stage};

    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let base = "1".repeat(40);
    let pushed = "2".repeat(40);
    let remote = "https://github.com/owner/repo.git";
    let config = DeliveryConfig {
        mode: "direct".into(),
        ..DeliveryConfig::default()
    };
    let mut retries = Vec::new();
    for fresh_receipt in [false, true] {
        let title = if fresh_receipt {
            "Destination changed"
        } else {
            "Remote removed"
        };
        let id = writer.create(&[runnable(title)], None, true)?[0];
        let version = target(&mut writer, id)?;
        let first = writer.begin_run(version, &format!("confirmed-push-{id}"), &base, false)?;
        writer.ensure_attempt_delivery(&first, &config, None, remote)?;
        writer.finish_delivery_prepare(&first, &base)?;
        writer.delivery_stage(&first, Stage::Pushed, Some(&pushed), Some(&base))?;
        writer.finish_run(
            &first,
            "failed",
            Some("transport"),
            "Interrupted after confirmed push",
            None,
        )?;
        // The durable receipt of the completed push survives both kinds of retry.
        let db = Database::open_in(&root.join("state/ktask-dev"))?;
        db.connection().execute(
            "UPDATE attempt_delivery SET pushed_head=?2 WHERE attempt_id=?1",
            rusqlite::params![first.attempt, pushed],
        )?;
        let version = target(&mut writer, id)?;
        let retry = writer.begin_run(version, &format!("retry-push-{id}"), &base, false)?;
        if fresh_receipt {
            writer.ensure_attempt_delivery(
                &retry,
                &config,
                None,
                "https://github.com/owner/other.git",
            )?;
        }
        writer.finish_run(
            &retry,
            "failed",
            Some("transport"),
            "Retry stopped before push",
            None,
        )?;
        let version = target(&mut writer, id)?;
        writer.mark_done(version, "Owner closed the task")?;
        retries.push((id, title, first.attempt, fresh_receipt));
    }

    let id = writer.create(&[runnable("Unchanged verified revision")], None, true)?[0];
    let version = target(&mut writer, id)?;
    let run = writer.begin_run(version, "verified-existing-head", &base, false)?;
    writer.ensure_attempt_delivery(&run, &DeliveryConfig::default(), None, "")?;
    let model = ModelConfig {
        provider: "codex".into(),
        model: "fixture-judge".into(),
        effort: None,
    };
    let validation = writer.start_ai_step(
        &run,
        "validation",
        &model,
        "fixture",
        false,
        &TemplateHash::of("fixture"),
    )?;
    writer.finish_step(&validation, true, "Verified existing HEAD")?;
    writer.finish_run(
        &run,
        "succeeded",
        None,
        "Verified without edits",
        Some(&base),
    )?;
    drop(writer);

    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("started", |s| s.contains("3 History"))?;
            tab(&mut t, mouse, "3 History")?;
            t.screen("history", on_history)?;
            if !mouse {
                for (key, label) in [("V", "reviews"), ("F", "failures")] {
                    t.send(key)?;
                    let message = format!("#{id} has no recorded {label} · Enter Details");
                    t.screen("unavailable evidence", |s| s.contains(&message))?;
                }
            }
            if mouse {
                t.click_action("Enter Details")?;
            } else {
                t.send("\r")?;
            }
            let details = t.screen("unchanged delivery", |s| {
                s.contains(&format!("Verified revision: {base}")) && s.contains("No new commit")
            })?;
            assert!(!details.contains("Commit:"), "{details}");
            support::record("VERIFIED REVISION", mouse, &details);
            if mouse {
                t.click_action("Summary")?;
            } else {
                t.send("s")?;
            }
            let summary = t.screen("summary for an attempt with validation only", |s| {
                s.contains("Recorded steps")
            })?;
            assert!(
                summary.contains("Artifacts") && summary.contains("No artifacts recorded."),
                "{summary}"
            );
            assert!(
                !summary.contains("Reviews")
                    && !summary.contains("Failures")
                    && !summary.contains("Transcripts"),
                "{summary}"
            );
            support::record("VALIDATION ONLY SUMMARY", mouse, &summary);
            if mouse {
                t.click_action("Overview")?;
            } else {
                t.send("h")?;
            }
            t.screen("back to overview", |s| s.contains("Verified revision:"))?;
            close_details(&mut t, on_history)?;

            for &(id, title, attempt, fresh) in retries.iter().rev() {
                if mouse {
                    t.click(title)?;
                } else {
                    t.send("j")?;
                }
                t.screen("retry selected", |s| s.contains(&format!("› #{id} ")))?;
                if mouse {
                    t.click_action("Enter Details")?;
                } else {
                    t.send("\r")?;
                }
                let details = t.screen("earlier attempt credited", |s| {
                    s.contains(&format!("Attempt #{attempt}: Push confirmed for"))
                        && s.contains(&pushed)
                })?;
                let expected = if fresh {
                    "Not pushed"
                } else {
                    "Delivery: No receipt recorded"
                };
                assert!(details.contains(expected), "{details}");
                support::record(
                    if fresh {
                        "FRESH RETRY RECEIPT"
                    } else {
                        "NO RETRY RECEIPT"
                    },
                    mouse,
                    &details,
                );
                close_details(&mut t, on_history)?;
            }
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn history_attributes_an_advanced_base_to_the_remote_after_delivery_resumes() -> Result {
    use ktask_rs_mk3::application::{configuration::DeliveryConfig, delivery::Stage};

    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let original = "1".repeat(40);
    let advanced = "2".repeat(40);
    let mut tasks = Vec::new();
    for (mode, title, branch) in [
        ("direct", "Direct without edits", None),
        ("pr", "PR without edits", Some("ktask/project")),
    ] {
        let task = writer.create(&[runnable(title)], None, true)?[0];
        let version = target(&mut writer, task)?;
        let run = writer.begin_run(version, mode, &original, false)?;
        let config = DeliveryConfig {
            mode: mode.into(),
            ..DeliveryConfig::default()
        };
        writer.ensure_attempt_delivery(
            &run,
            &config,
            branch,
            "https://github.com/owner/repo.git",
        )?;
        writer.finish_delivery_prepare(&run, &original)?;
        writer.delivery_stage(&run, Stage::Checkpointed, Some(&original), None)?;
        assert!(writer.begin_delivery_integration(&run, &advanced)?);
        writer.finish_run(&run, "paused", None, "Paused during integration", None)?;
        drop(writer);

        writer = service(root)?;
        let version = target(&mut writer, task)?;
        let resumed = writer.begin_run(version, "resume", &advanced, false)?;
        assert_eq!(resumed.attempt, run.attempt);
        assert_eq!(
            writer.attempt_base(task)?.as_deref(),
            Some(original.as_str())
        );
        assert_eq!(
            writer.attempt_delivery(&resumed)?.fetched_base.as_deref(),
            Some(advanced.as_str())
        );
        writer.delivery_stage(&resumed, Stage::Pushed, Some(&advanced), None)?;
        Database::open_in(&root.join("state/ktask-dev"))?
            .connection()
            .execute(
                "UPDATE attempt_delivery SET pushed_head=?2 WHERE attempt_id=?1",
                rusqlite::params![resumed.attempt, advanced],
            )?;
        writer.finish_run(
            &resumed,
            "succeeded",
            None,
            "Verified without edits after remote advance",
            Some(&advanced),
        )?;
        tasks.push((task, title));
    }
    drop(writer);

    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            let mut t = terminal_at(root, cols, rows)?;
            t.screen("started", |s| s.contains("3 History"))?;
            tab(&mut t, mouse, "3 History")?;
            t.screen("history", on_history)?;
            for (index, &(task, title)) in tasks.iter().rev().enumerate() {
                if index > 0 {
                    if mouse {
                        t.click(title)?;
                    } else {
                        t.send("j")?;
                    }
                    t.screen("delivery selected", |s| s.contains(&format!("› #{task} ")))?;
                }
                if mouse {
                    t.click_action("Enter Details")?;
                } else {
                    t.send("\r")?;
                }
                let verified = format!("Verified revision: {advanced}");
                let details = t.screen(title, |s| s.contains(&verified))?;
                assert!(
                    details.contains("No new commit") && !details.contains("Commit:"),
                    "{details}"
                );
                support::record(title, mouse, &details);
                close_details(&mut t, on_history)?;
            }
            quit(&mut t)?;
        }
    }
    Ok(())
}

#[test]
fn real_pty_stop_and_done_behind_paused_prerequisite_preserve_its_edits() -> Result {
    for a_state in ["failed", "paused"] {
        for mouse in [false, true] {
            for done in [false, true] {
                let scratch = support::sandbox()?;
                let root = scratch.path();
                let checkout = project(root);
                support::empty_repository(&checkout)?;
                fs::write(checkout.join(".git/info/exclude"), "*\n!b-untracked.rs\n")?;
                let (a, a_attempt) = failed_task(root)?;
                if a_state == "paused" {
                    Database::open_in(&root.join("state/ktask-dev"))?.connection().execute(
                    "UPDATE attempts SET state='paused',outcome=NULL,finished_at_ms=NULL,failure_category=NULL WHERE id=?1",
                    [a_attempt],
                )?;
                }
                let mut writer = service(root)?;
                let b = writer.create(&[runnable("Paused prerequisite")], Some(a), true)?[0];
                let head = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&checkout)
                    .args(["rev-parse", "HEAD"])
                    .output()?;
                let head = String::from_utf8(head.stdout)?.trim().to_owned();
                let b_target = target(&mut writer, b)?;
                let run = writer.begin_run(b_target, "fixture-b", &head, false)?;
                writer.finish_run(&run, "paused", None, "Owner paused B", None)?;
                writer.release_supervisor(&run)?;
                let file = checkout.join("b-work.txt");
                fs::write(&file, "staged B\n")?;
                let staged = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&checkout)
                    .args(["add", "-f", "b-work.txt"])
                    .output()?;
                assert!(staged.status.success());
                fs::write(&file, "unstaged B\n")?;
                fs::write(checkout.join("b-untracked.rs"), "untracked B\n")?;
                let before = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&checkout)
                    .args(["status", "--porcelain"])
                    .output()?
                    .stdout;
                let mut t = terminal_at(root, 120, 34)?;
                t.screen("paused prerequisite current", |s| {
                    s.contains(" : ‖ #2 ") && support::paused(s)
                })?;
                tab(&mut t, mouse, "2 Queue")?;
                t.screen("queue with failed A", |s| {
                    on_queue(s) && s.contains("#1") && s.contains("#2")
                })?;
                if mouse {
                    t.click(if a_state == "paused" {
                        "#1   Paused"
                    } else {
                        "#1   Failed"
                    })?;
                } else {
                    t.send("j")?;
                }
                t.screen("failed A selected", |s| s.contains("› #1"))?;
                control(&mut t, mouse, if done { "D Mark done" } else { "s Stop" })?;
                t.screen("control A dialog", |s| {
                    s.contains(if done { "Mark done #1" } else { "Stop #1" })
                })?;
                if mouse {
                    t.click("Apply")?;
                } else {
                    t.send("\r")?;
                }
                let screen = t.screen("A controlled", |s| {
                    s.contains(if done { "#1 marked done" } else { "#1 stopped" })
                })?;
                crate::support::record(
                    &format!("CONTROL A WITH PAUSED B done={done}"),
                    mouse,
                    &screen,
                );
                quit(&mut t)?;
                let after = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&checkout)
                    .args(["status", "--porcelain"])
                    .output()?
                    .stdout;
                assert_eq!(before, after);
                assert_eq!(fs::read_to_string(file)?, "unstaged B\n");
                assert_eq!(
                    fs::read_to_string(checkout.join("b-untracked.rs"))?,
                    "untracked B\n"
                );
                let b_task = writer.task(b)?.unwrap();
                assert_eq!(
                    b_task.state(),
                    ktask_rs_mk3::application::lifecycle::State::Paused
                );
                assert_eq!(b_task.attempts[0].id, run.attempt);
            }
        }
    }
    Ok(())
}

#[test]
fn real_pty_controls_save_failed_or_paused_a_behind_unstarted_b() -> Result {
    for state in ["failed", "paused"] {
        for mouse in [false, true] {
            for done in [false, true] {
                pty_control_behind_unstarted_prerequisite(state, mouse, done)?;
            }
        }
    }
    Ok(())
}

fn pty_control_behind_unstarted_prerequisite(state: &str, mouse: bool, done: bool) -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let checkout = project(root);
    support::empty_repository(&checkout)?;
    fs::write(checkout.join(".git/info/exclude"), "*\n!a-untracked.rs\n")?;
    let (a, attempt) = failed_task(root)?;
    let mut writer = service(root)?;
    if state == "paused" {
        Database::open_in(&root.join("state/ktask-dev"))?.connection().execute(
            "UPDATE attempts SET state='paused',outcome=NULL,finished_at_ms=NULL,failure_category=NULL WHERE id=?1",
            [attempt],
        )?;
    }
    let b = writer.create(&[runnable("Unstarted prerequisite")], Some(a), true)?[0];
    fs::write(checkout.join("a-work.txt"), "staged A\n")?;
    let staged = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["add", "-f", "a-work.txt"])
        .output()?;
    assert!(staged.status.success());
    fs::write(checkout.join("a-work.txt"), "unstaged A\n")?;
    fs::write(checkout.join("a-untracked.rs"), "untracked A\n")?;
    let mut t = terminal_at(root, 120, 34)?;
    t.screen("unstarted B current", |s| s.contains(" : ! #2 "))?;
    tab(&mut t, mouse, "2 Queue")?;
    t.screen("A behind unstarted B", |s| {
        on_queue(s) && s.contains("#1") && s.contains("#2")
    })?;
    if mouse {
        t.click(if state == "paused" {
            "#1   Paused"
        } else {
            "#1   Failed"
        })?;
    } else {
        t.send("j")?;
    }
    t.screen("A selected", |s| s.contains("› #1"))?;
    control(&mut t, mouse, if done { "D Mark done" } else { "s Stop" })?;
    t.screen("A control dialog", |s| {
        s.contains(if done { "Mark done #1" } else { "Stop #1" })
    })?;
    apply(&mut t, mouse)?;
    let screen = t.screen("A saved", |s| {
        s.contains(if done { "#1 marked done" } else { "#1 stopped" })
    })?;
    crate::support::record(
        &format!("CONTROL A WITH UNSTARTED B state={state} done={done}"),
        mouse,
        &screen,
    );
    quit(&mut t)?;
    let b_task = writer.task(b)?.unwrap();
    assert_eq!(
        b_task.state(),
        ktask_rs_mk3::application::lifecycle::State::Pending
    );
    assert!(b_task.attempts.is_empty());
    assert!(!checkout.join("a-work.txt").exists());
    assert!(!checkout.join("a-untracked.rs").exists());
    let stash = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["stash", "list"])
        .output()?;
    assert!(String::from_utf8(stash.stdout)?.contains("ktask: task #1 attempt #1"));
    Ok(())
}

#[test]
fn recorded_mark_done_wins_a_racing_runner_success() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let checkout = project(root);
    support::empty_repository(&checkout)?;
    let mut writer = service(root)?;
    let id = writer.create(&[runnable("Owner verdict wins")], None, true)?[0];
    let head = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["rev-parse", "HEAD"])
        .output()?;
    let head = String::from_utf8(head.stdout)?.trim().to_owned();
    let opening = target(&mut writer, id)?;
    let run = writer.begin_run(opening, "fixture-race", &head, false)?;
    writer.set_actor(Actor {
        kind: ActorKind::Human,
        name: "reviewer".into(),
    })?;
    let running = target(&mut writer, id)?;
    writer.request_control(
        running,
        ktask_rs_mk3::application::lifecycle::Action::MarkDone,
        "Owner accepted",
    )?;
    writer.finish_run(&run, "succeeded", None, "Runner accepted", Some(&head))?;
    assert_eq!(
        writer.task(id)?.unwrap().state(),
        ktask_rs_mk3::application::lifecycle::State::Paused
    );
    ktask_rs_mk3::runner::control::finish_pending(&mut writer)?;
    let task = writer.task(id)?.unwrap();
    assert_eq!(
        task.state(),
        ktask_rs_mk3::application::lifecycle::State::Done
    );
    assert_eq!(task.resolution_reason.as_deref(), Some("Owner accepted"));
    assert_eq!(task.resolved_by.as_deref(), Some("human: reviewer"));
    assert_eq!(task.attempts[0].state, "interrupted");
    Ok(())
}

#[test]
fn interrupted_control_recovers_branch_prefixed_stash_once() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let checkout = project(root);
    support::empty_repository(&checkout)?;
    fs::write(checkout.join(".git/info/exclude"), "*\n!a-work.rs\n")?;
    let mut writer = service(root)?;
    let a = writer.create(&[runnable("Recover saved work")], None, true)?[0];
    let head = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["rev-parse", "HEAD"])
        .output()?;
    let head = String::from_utf8(head.stdout)?.trim().to_owned();
    let opening = target(&mut writer, a)?;
    let run = writer.begin_run(opening, "fixture-recovery", &head, false)?;
    writer.set_actor(Actor {
        kind: ActorKind::Human,
        name: "reviewer".into(),
    })?;
    fs::write(checkout.join("a-work.rs"), "A work\n")?;
    let running = target(&mut writer, a)?;
    writer.request_control(
        running,
        ktask_rs_mk3::application::lifecycle::Action::MarkDone,
        "Accepted A",
    )?;
    let label = "ktask: task #1 attempt #1";
    let saved = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["stash", "push", "--include-untracked", "--message", label])
        .output()?;
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    let subject = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["stash", "list", "--format=%gs"])
        .output()?;
    let subject = String::from_utf8(subject.stdout)?;
    assert!(
        subject.starts_with("On ") && subject.trim_end().ends_with(label),
        "{subject}"
    );
    writer.finish_run(&run, "paused", None, "Worker stopped", None)?;
    writer.release_supervisor(&run)?;
    let b = writer.create(&[runnable("Later work")], Some(a), true)?[0];
    fs::write(checkout.join("b-work.txt"), "staged B\n")?;
    let staged = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["add", "-f", "b-work.txt"])
        .output()?;
    assert!(staged.status.success());
    fs::write(checkout.join("b-work.txt"), "unstaged B\n")?;
    let before = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["status", "--porcelain"])
        .output()?
        .stdout;
    assert!(ktask_rs_mk3::runner::control::finish_pending(&mut writer)?);
    assert!(!ktask_rs_mk3::runner::control::finish_pending(&mut writer)?);
    assert_eq!(
        writer.task(a)?.unwrap().state(),
        ktask_rs_mk3::application::lifecycle::State::Done
    );
    assert_eq!(
        writer.task(b)?.unwrap().state(),
        ktask_rs_mk3::application::lifecycle::State::Pending
    );
    let after = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["status", "--porcelain"])
        .output()?
        .stdout;
    assert_eq!(before, after);
    assert_eq!(
        fs::read_to_string(checkout.join("b-work.txt"))?,
        "unstaged B\n"
    );
    let receipt = writer.pending_control()?.unwrap();
    assert!(receipt.completed && receipt.stash.as_deref() == Some(label));
    assert_eq!(receipt.actor.name, "reviewer");
    assert_eq!(receipt.reason, "Accepted A");
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    let events: i64 = db.connection().query_row(
        "SELECT count(*) FROM events WHERE task_id=?1 AND kind='task.stash'",
        [a],
        |r| r.get(0),
    )?;
    assert_eq!(events, 1);
    let stashes = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["stash", "list", "--format=%gs"])
        .output()?;
    assert_eq!(String::from_utf8(stashes.stdout)?.lines().count(), 1);
    Ok(())
}

#[test]
fn reject_draft_only_task_cancels_it_by_keyboard_and_mouse() -> Result {
    for (cols, rows, mouse) in [
        (70, 22, false),
        (70, 22, true),
        (120, 34, false),
        (120, 34, true),
    ] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        let mut writer = service(root)?;
        writer.create(&[definition("Draft only")], None, false)?;
        writer.create(&[definition("Next ready")], None, true)?;
        drop(writer);
        let mut t = terminal_at(root, cols, rows)?;
        t.screen("draft current", |s| s.contains(" : ! #1 "))?;
        control(&mut t, mouse, "n Reject")?;
        let preview = t.screen("draft-only rejection preview", |s| {
            s.contains("╭ Reject revision 1")
                && s.contains("Proposed revision 1 · Draft only")
                && s.contains("No ready revision")
                && s.contains("[Reject revision 1]")
                && s.contains("Rejecting cancels the task and moves it to History.")
        })?;
        crate::support::record("DRAFT-ONLY REJECTION PREVIEW", mouse, &preview);
        if cols == 70 {
            if mouse {
                t.click("Reject revision 1")?;
            } else {
                t.send("\r")?;
            }
            let error = t.screen("overflow and outcome stay visible with an error", |s| {
                s.contains("A reason is required")
                    && s.contains("↓ More below")
                    && s.contains("Rejecting cancels the task and moves it to History.")
            })?;
            crate::support::record("DRAFT-ONLY REJECTION NEEDS A REASON", mouse, &error);
        }
        if mouse {
            t.click("Reason")?;
        }
        let confirm = type_field(&mut t, "Not wanted")?;
        assert!(
            confirm.contains("Rejecting cancels the task and moves it to History."),
            "{confirm}"
        );
        crate::support::record("DRAFT-ONLY REJECTION CONFIRMATION", mouse, &confirm);
        if mouse {
            t.click("Reject revision 1")?;
        } else {
            t.send("\r")?;
        }
        t.screen("rejected", |s| {
            !s.contains("╭ Reject revision 1") && s.contains(" : ! #2 ")
        })?;
        tab(&mut t, mouse, "3 History")?;
        let history = t.screen("cancelled in history", |s| {
            on_history(s) && row_shows(s, "Draft only", "Cancelled")
        })?;
        crate::support::record("REJECTED DRAFT", mouse, &history);
        quit(&mut t)?;
        let task = service(root)?.task(1)?.unwrap();
        assert_eq!(task.status, "cancelled");
        assert_eq!(task.resolution_reason.as_deref(), Some("Not wanted"));
        assert_eq!(task.revisions[0].lifecycle, "rejected");
    }
    Ok(())
}

#[test]
fn refused_keys_on_failed_current_name_the_offered_actions() -> Result {
    let scratch = support::sandbox()?;
    scratch.hold_observer()?;
    let root = scratch.path();
    failed_task(root)?;
    let before = storage_contents(root)?;
    let mut t = terminal_at(root, 120, 34)?;
    let screen = t.screen("failed current", |s| s.contains(" : ✗ #1 "))?;
    // Every button shown is enabled, so the mouse is never offered a refused action.
    for button in ["x Cancel", "R Supersede", "C Copy to queue"] {
        assert!(!screen.contains(button), "{button} offered:\n{screen}");
    }
    for (key, action) in [("x", "Cancel"), ("R", "Supersede")] {
        t.send(key)?;
        let refused = t.screen("refusal", |s| {
            s.contains(&format!(
                "#1: {action} is not available for a failed task; it offers Retry, Edit, Stop, Restart, Mark done"
            ))
        })?;
        crate::support::record(&format!("REFUSED {action}"), false, &refused);
        assert!(!refused.contains(&format!("{action} #1")));
    }
    quit(&mut t)?;
    assert_eq!(storage_contents(root)?, before);
    Ok(())
}

/// Activates the actual one-row button, even when the same action also has a toolbar button.
fn action_line_command(
    t: &mut Terminal,
    mouse: bool,
    screen: &str,
    rows: u16,
    label: &str,
    key: &str,
) -> Result {
    let row = usize::from(rows - 3);
    let bar = screen.lines().nth(row).unwrap();
    let button = format!("[{label}]");
    let (column, _) = location(bar, &button)?;
    if mouse {
        t.send(&format!(
            "\x1b[<0;{};{}M\x1b[<0;{};{}m",
            column + 1,
            row + 1,
            column + 1,
            row + 1
        ))
    } else {
        t.send(key)
    }
}

fn move_selected_draft(t: &mut Terminal, mouse: bool) -> Result {
    let moving_draft =
        |s: &str| s.contains("Move pending task") && s.contains("Moving #3 Draft third");
    if mouse {
        t.click("m Move")?;
    } else {
        t.send("m")?;
    }
    t.screen("Queue Move opens for the selected draft", moving_draft)?;
    t.send("\x1b")?;
    t.screen("Move closes", |s| on_queue(s) && !moving_draft(s))?;

    if mouse {
        t.click("F8 More")?;
    } else {
        t.send("\x1b[19~")?;
    }
    let more = t.screen("Queue More opens for the draft", |s| {
        s.contains("╭ More actions ")
    })?;
    let popup = support::dialog_text(&more, "More actions", None);
    assert!(popup.contains("m  Move"), "{more}");
    support::record("QUEUE DRAFT MORE ACTIONS", mouse, &more);
    control(t, mouse, "m Move")?;
    t.screen("More opens Move for the selected draft", moving_draft)?;
    t.send("\x1b")?;
    t.screen("Move closes", |s| on_queue(s) && !moving_draft(s))?;
    Ok(())
}

fn about_from_configuration(t: &mut Terminal, mouse: bool) -> Result {
    let selection = |s: &str| s.lines().any(|row| row.contains("› Mouse:"));
    t.still("Mouse is selected in Configuration", selection)?;
    if mouse {
        t.click("h About")?;
    } else {
        t.send("h")?;
    }
    let about = t.screen("About from Configuration", |s| {
        s.contains("╭ About ") && s.contains("A visual workspace")
    })?;
    support::record("ABOUT FROM CONFIGURATION", mouse, &about);
    if mouse {
        t.click("Close")?;
    } else {
        t.send("\x1b")?;
    }
    t.screen("About returns to the selected setting", |s| {
        !s.contains("╭ About ") && s.contains("╭ Config ·") && selection(s)
    })?;
    Ok(())
}

fn open_and_close_current_details(t: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        t.click("Enter Details")?;
    } else {
        t.send("\r")?;
    }
    t.screen("Current details open", |s| {
        s.contains("Task details / attempts")
    })?;
    t.send("\x1b")?;
    t.screen("Current details close", |s| {
        !s.contains("Task details / attempts")
    })?;
    Ok(())
}

#[test]
fn main_screen_action_lines_follow_the_selection_and_execution_state() -> Result {
    for (cols, rows) in [(70, 22), (100, 30)] {
        for mouse in [false, true] {
            let sandbox = support::sandbox()?;
            let root = sandbox.path();
            let (mut writer, run) = running_fixture(root, "Active first")?;
            writer.active_time(&run, 440_000)?;
            writer.create(&[runnable("Ready second")], None, true)?;
            writer.create(&[runnable("Draft third")], None, false)?;
            let id = writer.create(&[runnable("Closed fourth")], None, true)?[0];
            let closed = target(&mut writer, id)?;
            writer.mark_done(closed, "Closed for History")?;

            let mut t = terminal_at(root, cols, rows)?;
            let bar = |s: &str| s.lines().nth(usize::from(rows - 3)).unwrap().to_owned();
            let current = t.screen("unreconciled attempt", |s| {
                s.contains(" : ‖ #1 ") && s.contains("│Runner stopped · 7m 20s · attempt 1")
            })?;
            assert!(bar(&current).starts_with("[p Pause] [s Stop]"), "{current}");
            support::record("CURRENT RUNNING", mouse, &current);
            open_and_close_current_details(&mut t, mouse)?;
            for running in [true, false] {
                if !running {
                    // Advance the same persisted attempt while the TUI is open.
                    writer.finish_run(&run, "paused", None, "Paused for inspection", None)?;
                    writer.release_supervisor(&run)?;
                }
                let (state, label) = if running {
                    ("Running", "Runner stopped")
                } else {
                    ("Paused", "Paused")
                };
                let queue = |s: &str| {
                    on_queue(s) && s.contains(" : ‖ #1 ") && row_shows(s, "Active first", label)
                };
                if running {
                    tab(&mut t, mouse, "2 Queue")?;
                    t.screen("Queue opens", queue)?;
                } else {
                    // Queue is still open and reads the stored pause without input.
                    t.still("Queue shows the stored pause", queue)?;
                }
                if !running {
                    // Queue remembers the previous selection.
                    if mouse {
                        t.click_after("╭ Queue ·", "Active first")?;
                    } else {
                        t.send("\x1b[H")?;
                    }
                }
                for (id, title, prefix, label, shortcut, dialog) in [
                    (
                        1,
                        "Active first",
                        if running {
                            "#1 [Enter Details] [s Stop]"
                        } else {
                            "#1 [Enter Details] [e Edit]"
                        },
                        "Enter Details",
                        "\r",
                        "Task details / attempts",
                    ),
                    (
                        2,
                        "Ready second",
                        "#2 [Enter Details] [e Edit] [m Move] [x Cancel]",
                        "e Edit",
                        "e",
                        "Edit task",
                    ),
                    (
                        3,
                        "Draft third",
                        "#3 [v Approve] [n Reject] [e Edit] [Enter Details]",
                        "a Add",
                        "a",
                        "Add task",
                    ),
                ] {
                    if id > 1 {
                        if mouse {
                            t.click_after("╭ Queue ·", title)?;
                        } else {
                            t.send("j")?;
                        }
                    }
                    let selected = t.screen(title, |s| {
                        on_queue(s)
                            && s.contains(&format!("› #{id} "))
                            && bar(s).starts_with(prefix)
                    })?;
                    let actions = bar(&selected);
                    assert_eq!(actions.matches(&format!("#{id} ")).count(), 1, "{selected}");
                    assert!(actions.contains("[a Add]"), "{selected}");
                    assert!(!actions.contains("[p Pause]"), "{selected}");
                    if cols == 100 {
                        assert_eq!(actions.contains("[r Resume]"), !running, "{selected}");
                    }
                    support::record(&format!("QUEUE {state} · {title}"), mouse, &selected);
                    action_line_command(&mut t, mouse, &selected, rows, label, shortcut)?;
                    t.screen(dialog, |s| s.contains(dialog))?;
                    t.send("\x1b")?;
                    t.screen("Queue dialog closes", |s| {
                        on_queue(s) && !s.contains(dialog)
                    })?;
                }
            }

            if cols == 70 {
                move_selected_draft(&mut t, mouse)?;
            }

            tab(&mut t, mouse, "1 Current")?;
            let paused = t.screen("paused Current", |s| {
                bar(s).starts_with("[r Resume]") && s.contains("│Paused · 7m 20s · attempt 1")
            })?;
            support::record("CURRENT PAUSED", mouse, &paused);
            open_and_close_current_details(&mut t, mouse)?;

            let current = target(&mut writer, run.task)?;
            let resumed = writer.begin_run(current, "resume-token", "test-base", false)?;
            assert_eq!(resumed.attempt, run.attempt);
            writer.finish_run(
                &resumed,
                "failed",
                Some("check"),
                "Check failed for fixture",
                None,
            )?;
            let failed = t.screen("failed Current", |s| {
                bar(s).starts_with("[r Retry]") && s.contains("│Failed · 7m 20s · attempt 1")
            })?;
            assert_eq!(bar(&failed).contains("[e Edit]"), cols == 100, "{failed}");
            support::record("CURRENT FAILED", mouse, &failed);
            open_and_close_current_details(&mut t, mouse)?;

            tab(&mut t, mouse, "3 History")?;
            let history = t.screen("History action line", on_history)?;
            let prefix = "#4 [Enter Details] [C Copy to queue] [d Discussion]";
            assert!(bar(&history).starts_with(prefix), "{history}");
            if cols == 100 {
                assert!(
                    bar(&history).starts_with(&format!("{prefix} [/ Search]")),
                    "{history}"
                );
            }
            support::record("HISTORY ACTIONS", mouse, &history);
            action_line_command(&mut t, mouse, &history, rows, "d Discussion", "d")?;
            t.screen("History discussion opens", |s| {
                s.contains("Task #4 · Discussion")
            })?;
            t.send("\x1b")?;
            t.screen("History discussion closes", |s| {
                !s.contains("Task #4 · Discussion")
            })?;
            action_line_command(&mut t, mouse, &history, rows, "C Copy to queue", "C")?;
            t.screen("copy opens", |s| s.contains("Copy to queue #4"))?;
            t.send("\x1b")?;
            t.screen("copy closes", |s| !s.contains("Copy to queue #4"))?;

            tab(&mut t, mouse, "9 Config")?;
            let config = t.screen("Configuration action line", |s| {
                bar(s).starts_with("[Enter Edit] [Esc Back] [e Preferences]")
            })?;
            support::record("CONFIGURATION ACTIONS", mouse, &config);
            action_line_command(&mut t, mouse, &config, rows, "Enter Edit", "\r")?;
            t.screen("selected setting opens", |s| {
                s.contains("Project preferences")
            })?;
            t.send("\x1b")?;
            t.screen("selected setting closes", |s| {
                !s.contains("Project preferences")
            })?;

            about_from_configuration(&mut t, mouse)?;

            tab(&mut t, mouse, "0 Projects")?;
            let projects = t.screen("Projects action line", |s| {
                bar(s).starts_with("[Enter Open]")
            })?;
            support::record("PROJECTS ACTIONS", mouse, &projects);
            action_line_command(&mut t, mouse, &projects, rows, "Enter Open", "\r")?;
            t.screen("opening active project returns to Configuration", |s| {
                s.contains("╭ Config ·")
            })?;
            quit(&mut t)?;
        }
    }
    Ok(())
}

const MORE_ACTIONS_MENU: &str = "╭ More actions ";

#[test]
fn more_actions_click_finds_a_label_past_a_wide_task_title() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    failed_task(root)?;
    let mut queued = runnable("雪 queued task");
    queued.executor.as_mut().unwrap().model = "queued-model".into();
    service(root)?.create(&[queued], None, true)?;

    let mut t = terminal_at(root, 70, 22)?;
    t.screen("failed task ready", |s| s.contains(" : ✗ #1 "))?;
    tab(&mut t, true, "2 Queue")?;
    t.screen("Queue opens", on_queue)?;
    t.click_after("╭ Queue ·", "雪 queued task")?;
    t.screen("Queue selects the wide title", |s| s.contains("› #2 "))?;
    open_more_actions(&mut t, true)?;
    let popup = t.screen("Queue overflow", |s| s.contains(MORE_ACTIONS_MENU))?;
    assert!(
        popup
            .lines()
            .any(|row| row.contains("雪 queued task") && row.contains("Mark done")),
        "{popup}"
    );
    t.click_action("Models")?;
    t.screen("Models opens for the selected task", |s| {
        s.contains("Task models and limits")
            && s.contains("codex/queued-model")
            && !s.contains(MORE_ACTIONS_MENU)
    })?;
    t.send("\x1b")?;
    t.screen("Models closes", |s| !s.contains("Task models and limits"))?;
    quit(&mut t)
}

#[test]
fn duplicate_labels_are_ambiguous_beside_wide_text_and_across_pages() -> Result {
    let page = concat!(
        "雪  ╭ More actions ─────────╮\n",
        "    │ Details              │\n",
        "    │› Ctrl Space  Details │\n",
        " 雪 │  a           Add     │\n",
        "雪  ╰ 1–2 of 3 ────────────╯",
    );
    let next = concat!(
        "    ╭ More actions ─────────╮\n",
        " 雪 │ Queue                │\n",
        "    │  a           Add     │\n",
        "雪  │› d           Details │\n",
        "  雪╰ 2–3 of 3 ────────────╯",
    );
    let corner = location(page, MORE_ACTIONS_MENU)?;
    assert_eq!(corner, (4, 0));
    assert_eq!(support::more_position(page), Some((1, 2, 3)));
    assert_eq!(support::more_position(next), Some((2, 3, 3)));
    let add = support::unique_more_action(page, corner, "Add", None)?;
    assert_eq!(add, Some(2));
    assert_eq!(support::unique_more_action(next, corner, "Add", add)?, add);

    let details = support::unique_more_action(page, corner, "Details", None)?;
    assert_eq!(details, Some(1));
    for (screen, found) in [(next, details), (&page.replace("Add", "Details"), None)] {
        let error = support::unique_more_action(screen, corner, "Details", found).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("More actions label \"Details\" is ambiguous"),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn more_actions_popup_keeps_context_and_dispatches_each_input_path() -> Result {
    for (cols, rows) in [(70, 22), (100, 30)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            let (history, _) = failed_task(root)?;
            let mut writer = service(root)?;
            let closed = target(&mut writer, history)?;
            writer.mark_done(closed, "Reviewed for History")?;
            failed_task(root)?;
            let mut queued = runnable("Queued next task");
            queued.executor.as_mut().unwrap().model = "queued-model".into();
            writer.create(&[queued], None, true)?;

            let mut t = terminal_at(root, cols, rows)?;
            t.screen("Current task ready", |s| s.contains(" : ✗ #2 "))?;
            open_more_actions(&mut t, mouse)?;
            let current = t.screen("Current overflow", |s| s.contains(MORE_ACTIONS_MENU))?;
            assert!(current.contains("#2 Failed current"), "{current}");
            assert!(cols == 70 || support::more_position(&current).is_none());
            let popup = support::dialog_text(&current, "More actions", None);
            let groups = popup
                .split_whitespace()
                .filter(|word| *word != "›")
                .collect::<Vec<_>>()
                .join(" ");
            let expected = if cols == 70 {
                "Current #2 T Restart c Models e Edit d Discussion u Readiness O Ask ops Project a Add ktask S Stats ? Help q Quit"
            } else {
                "Current #2 d Discussion u Readiness O Ask ops Project a Add ktask S Stats ? Help q Quit"
            };
            assert_eq!(groups, expected, "{current}");
            support::record("CURRENT MORE ACTIONS", mouse, &current);
            t.send("\x1b[19~")?;
            t.screen("F8 closes More", |s| !s.contains(MORE_ACTIONS_MENU))?;
            open_more_actions(&mut t, mouse)?;
            t.screen("Current More reopens", |s| s.contains(MORE_ACTIONS_MENU))?;
            control(&mut t, mouse, "d Discussion")?;
            t.screen("More opens the current task's discussion", |s| {
                s.contains("Task #2 · Discussion") && !s.contains(MORE_ACTIONS_MENU)
            })?;
            t.send("\x1b")?;
            t.screen("Discussion closes", |s| !s.contains("Task #2 · Discussion"))?;

            tab(&mut t, mouse, "2 Queue")?;
            t.screen("Queue opens", on_queue)?;
            if mouse {
                t.click_after("╭ Queue ·", "Queued next task")?;
            } else {
                t.send("\x1b[B")?;
            }
            t.screen("Queue selects the next task", |s| s.contains("› #3 "))?;
            open_more_actions(&mut t, mouse)?;
            let queue = t.screen("Queue overflow", |s| s.contains(MORE_ACTIONS_MENU))?;
            assert!(
                queue.contains("› #3 ") && queue.contains("Queued next task"),
                "{queue}"
            );
            let popup = support::dialog_text(&queue, "More actions", None);
            assert_eq!(popup.matches("#3").count(), 1, "{queue}");
            assert!(
                popup.contains("Task #3") && popup.contains("Queue"),
                "{queue}"
            );
            assert_eq!(popup.contains("ktask"), cols == 100, "{queue}");
            let position = support::more_position(&queue);
            assert_eq!(position.is_some(), cols == 70, "{queue}");
            support::record("QUEUE MORE ACTIONS", mouse, &queue);

            if mouse {
                if cols == 70 {
                    scroll_queue_more_with_wheel(&mut t, &queue)?;
                }
                t.click_action("? Help")?;
            } else {
                open_queue_more_help_with_keys(&mut t, &queue, position.is_some())?;
            }
            t.screen("More opens Help", |s| {
                s.contains("Keyboard help") && !s.contains(MORE_ACTIONS_MENU)
            })?;
            t.send("\x1b")?;
            t.screen("Help closes", |s| !s.contains("Keyboard help"))?;
            open_more_actions(&mut t, mouse)?;
            t.screen("Queue More reopens", |s| s.contains(MORE_ACTIONS_MENU))?;
            if cols == 70 && !mouse {
                t.send("\x1b[F")?;
                let end = t.screen("Queue More scrolls to the last action", |s| {
                    s.contains("│› q")
                })?;
                assert!(!support::dialog_text(&end, "More actions", None).contains("Models"));
            }
            if mouse {
                t.click_action("Models")?;
            } else {
                t.send("c")?;
            }
            t.screen("Models opens for the selected task", |s| {
                s.contains("Task models and limits")
                    && s.contains("codex/queued-model")
                    && !s.contains(MORE_ACTIONS_MENU)
            })?;
            t.send("\x1b")?;
            t.screen("Models closes", |s| !s.contains("Task models and limits"))?;

            tab(&mut t, mouse, "3 History")?;
            t.screen("History opens", on_history)?;
            open_more_actions(&mut t, mouse)?;
            let history = t.screen("History overflow", |s| s.contains(MORE_ACTIONS_MENU))?;
            assert!(
                history.contains("› #1 ") && history.contains("Failed current"),
                "{history}"
            );
            assert!(cols == 70 || support::more_position(&history).is_none());
            support::record("HISTORY MORE ACTIONS", mouse, &history);
            t.send("\x1b")?;
            t.screen("Escape closes More", |s| {
                !s.contains(MORE_ACTIONS_MENU) && on_history(s)
            })?;
            if cols == 70 {
                clear_history_search_from_more(&mut t, mouse)?;
            }

            tab(&mut t, mouse, "9 Config")?;
            t.screen("Settings open", |s| s.contains("╭ Config ·"))?;
            open_more_actions(&mut t, mouse)?;
            let settings = t.screen("Settings overflow", |s| s.contains(MORE_ACTIONS_MENU))?;
            assert!(cols == 70 || support::more_position(&settings).is_none());
            assert!(support::dialog_text(&settings, "More actions", None).contains("Storage"));
            support::record("CONFIG MORE ACTIONS", mouse, &settings);
            control(&mut t, mouse, "k Storage")?;
            t.screen("k selects Storage rather than moving the highlight", |s| {
                s.contains("╭ Storage retention") && !s.contains(MORE_ACTIONS_MENU)
            })?;
            t.send("\x1b")?;
            t.screen("Storage closes", |s| !s.contains("╭ Storage retention"))?;
            quit(&mut t)?;
        }
    }
    Ok(())
}

fn open_more_actions(t: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        t.click("F8 More")
    } else {
        t.send("\x1b[19~")
    }
}

fn clear_history_search_from_more(t: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        t.click("/ Search")?;
        t.send("Failed\r")?;
    } else {
        t.send("/Failed\r")?;
    }
    t.screen("History search applied", |s| {
        s.contains("[/ Search: Failed]") && !s.contains("Apply search")
    })?;
    open_more_actions(t, mouse)?;
    let filtered = t.screen("Filtered History overflow", |s| {
        s.contains(MORE_ACTIONS_MENU)
    })?;
    assert!(support::dialog_text(&filtered, "More actions", None).contains("Del  Clear"));
    if mouse {
        t.click_action("Esc Clear")?;
    } else {
        support::record("HISTORY MORE ACTIONS WITH CLEAR", mouse, &filtered);
        t.send("\x1b[3~")?;
    }
    t.screen("More clears the History search", |s| {
        s.contains("[/ Search: type to find]") && !s.contains(MORE_ACTIONS_MENU)
    })?;
    Ok(())
}

fn open_queue_more_help_with_keys(t: &mut Terminal, initial: &str, scrollable: bool) -> Result {
    t.send("e")?;
    t.still("a shortcut from the bar leaves the popup alone", |s| {
        s == initial
    })?;
    if scrollable {
        assert_queue_more_page(initial)?;
        for shortcut in [
            'B', 'c', 'b', 'R', 'd', 'r', 'i', '/', 'f', 'o', 'E', 'w', 'S', 'l', '?',
        ] {
            t.send("\x1b[B")?;
            let page = t.screen("Down selects the next More action", |s| {
                s.contains(&format!("│› {shortcut}  "))
            })?;
            assert_queue_more_page(&page)?;
        }
    }
    t.send("\x1b[F")?;
    let end = t.screen("End selects Quit", |s| s.contains("│› q"))?;
    if scrollable {
        let (first, last, total) = assert_queue_more_page(&end)?;
        assert!(first > 1 && last == total, "{end}");
        support::record("QUEUE MORE ACTIONS SCROLLED", false, &end);

        t.send("\x1b[H")?;
        let home = t.screen("Home selects the first More action", |s| {
            s.contains("│› D  Mark done")
        })?;
        assert_eq!(home, initial);
        support::record("QUEUE MORE ACTIONS HOME", false, &home);
        t.send("\x1b[F")?;
        t.screen("End returns to Quit", |s| s.contains("│› q"))?;
    }
    t.send("\x1b[A")?;
    t.screen("Up selects Help", |s| s.contains("│› ?"))?;
    t.send("\r")
}

fn assert_queue_more_page(screen: &str) -> Result<(usize, usize, usize)> {
    let actions = [
        ("Task #3", "D Mark done"),
        ("Task #3", "B Stop after"),
        ("Task #3", "c Models"),
        ("Task #3", "b Break down"),
        ("Task #3", "R Supersede"),
        ("Task #3", "d Discussion"),
        ("Current #2", "r Retry"),
        ("Queue", "i Insert"),
        ("Queue", "/ Search"),
        ("Queue", "f Filter"),
        ("Queue", "o Import"),
        ("Queue", "E Export"),
        ("Queue", "w Review queue"),
        ("ktask", "S Stats"),
        ("ktask", "l Events"),
        ("ktask", "? Help"),
        ("ktask", "q Quit"),
    ];
    let position = support::more_position(screen).expect("scrollable More actions range");
    let (first, last, total) = position;
    assert!(1 <= first && first <= last && last <= total, "{screen}");
    assert_eq!(total, actions.len(), "{screen}");
    let corner = location(screen, MORE_ACTIONS_MENU)?;
    let mut heading = String::new();
    let mut entries = Vec::new();
    for (_, cells) in support::dialog_rows(screen, corner) {
        let cells = cells.trim_end();
        if let Some(entry) = cells
            .strip_prefix("  ")
            .or_else(|| cells.strip_prefix("› "))
        {
            entries.push((
                heading.clone(),
                entry.split_whitespace().collect::<Vec<_>>().join(" "),
            ));
        } else if !cells.is_empty() {
            heading = cells.trim().into();
        }
    }
    let visible: Vec<_> = entries
        .iter()
        .map(|(group, action)| (group.as_str(), action.as_str()))
        .collect();
    assert_eq!(visible, actions[first - 1..last], "{screen}");
    Ok(position)
}

fn scroll_queue_more_with_wheel(t: &mut Terminal, initial: &str) -> Result {
    let (left, top) = location(initial, "╭ More actions ")?;
    let (mut first, mut last, total) = assert_queue_more_page(initial)?;
    for down in [true, false] {
        while if down { last < total } else { first > 1 } {
            t.wheel(down, (left + 2) as u16, (top + 1) as u16)?;
            let page = t.screen("wheel moves the More actions page", |s| {
                support::more_position(s).is_some_and(|(next, _, _)| {
                    if down { next > first } else { next < first }
                })
            })?;
            let (next, end, _) = assert_queue_more_page(&page)?;
            if down && first == 1 {
                support::record("QUEUE MORE ACTIONS SCROLLED", true, &page);
            }
            (first, last) = (next, end);
        }
    }
    Ok(())
}

#[test]
fn running_session_pending_queue_selection_shows_every_enabled_control_at_both_sizes() -> Result {
    for (cols, rows) in [(100, 30), (70, 22)] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        let (mut writer, _run) = running_fixture(root, "Running first")?;
        let ids = writer.create(
            &[runnable("Pending second"), runnable("Pending third")],
            None,
            true,
        )?;
        let mut t = terminal_at(root, cols, rows)?;
        t.screen("current awaits reconciliation", |s| {
            s.contains(" : ‖ #1 ") && s.contains("│Runner stopped")
        })?;
        key(&mut t, "2", "Queue · 3 shown")?;
        let screen = key(&mut t, "j", "› #2 ")?;
        crate::support::record("RUNNING PENDING QUEUE", false, &screen);
        let bar = screen.lines().nth(usize::from(rows - 3)).unwrap();
        assert!(
            bar.starts_with("#2 [Enter Details] [e Edit] [m Move] [x Cancel]"),
            "{screen}"
        );
        t.click("F8 More")?;
        let menu = t.screen("running Queue has overflow controls", |s| {
            s.contains("╭ More actions ")
        })?;
        crate::support::record("RUNNING PENDING QUEUE MENU", true, &menu);
        let popup = support::dialog_text(&menu, "More actions", None);
        assert!(
            !popup.contains("Edit") && !popup.contains("Clear"),
            "{menu}"
        );
        assert!(!menu.contains("[r Run]") && !menu.contains("[Esc Clear]"));
        let second = target(&mut writer, ids[0])?;
        writer.cancel(second, "Removed while the menu was open")?;
        let refreshed = t.screen("changed selection closes a stale menu", |s| {
            s.contains("› #1 ") && !s.contains("╭ More actions ")
        })?;
        crate::support::record("RUNNING QUEUE MENU INVALIDATED", true, &refreshed);
        t.click_action("q Quit")?;
        t.finish()?;
    }
    Ok(())
}

#[test]
fn cli_and_tui_search_match_the_state_label_a_row_prints() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut writer = service(root)?;
    let ids = writer.create(
        &[
            definition("Alpha shipped"),
            definition("Bravo dropped"),
            definition("Charlie waiting"),
        ],
        None,
        true,
    )?;
    let (finished, dropped, waiting) = (ids[0], ids[1], ids[2]);
    let target_done = target(&mut writer, finished)?;
    writer.mark_done(target_done, "Accepted")?;
    let target_cancelled = target(&mut writer, dropped)?;
    writer.cancel(target_cancelled, "")?;
    drop(writer);

    let found = |scope: &str, query: &str| -> Result<Vec<i64>> {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_ktask-dev"))
            .env_clear()
            .env("HOME", root)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_RUNTIME_DIR", root.join("runtime"))
            .env("TMPDIR", root)
            .current_dir(project(root))
            .args(["--json", "list", "--scope", scope, "--search", query])
            .output()?;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let list: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        Ok(list["data"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|task| task["id"].as_i64().unwrap())
            .collect())
    };
    assert_eq!(found("history", "done")?, [finished]);
    assert_eq!(found("history", "DONE")?, [finished]);
    assert_eq!(found("history", "cancelled")?, [dropped]);
    assert_eq!(found("all", "pending")?, [waiting]);
    assert!(found("all", "succeeded")?.is_empty());
    assert!(found("all", "deleted")?.is_empty());

    let mut t = terminal(root)?;
    t.screen("startup", |s| s.contains("3 History"))?;
    t.send("3")?;
    t.screen("History", on_history)?;
    for (query, shown, hidden) in [
        ("done", "Alpha shipped", "Bravo dropped"),
        ("cancelled", "Bravo dropped", "Alpha shipped"),
    ] {
        t.send("/")?;
        t.send(query)?;
        let screen = t.screen(query, |s| {
            s.contains(&format!("Search: {query}▏")) && !s.contains(hidden)
        })?;
        crate::support::record(&format!("TUI SEARCH {query}"), false, &screen);
        assert!(screen.contains(shown), "{screen}");
        t.send("\x1b")?;
        t.screen("search cleared", |s| {
            s.contains("Alpha shipped") && s.contains("Bravo dropped")
        })?;
    }
    quit(&mut t)?;
    Ok(())
}
