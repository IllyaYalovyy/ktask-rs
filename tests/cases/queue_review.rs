use super::*;
use serde_json::json;

const PROVIDER: &str = r#"#!/bin/sh
set -eu
printf '%s\n' "$@" > "$HOME/queue-review-args"
cat > "$HOME/queue-review-prompt"
touch "$HOME/queue-review-started"
while [ -f "$HOME/hold-queue-review" ]; do sleep 0.05; done
cat "$HOME/queue-review-reply"
"#;

fn setup() -> Result<Fixture> {
    let f = Fixture::new()?;
    support::write_executable(&f.scratch.path().join("bin/codex"), PROVIDER)?;
    f.ok(&[
        "model-default",
        "planning",
        "--provider",
        "codex",
        "--model",
        "queue-planner",
        "--effort",
        "high",
    ])?;
    Ok(f)
}

fn file(f: &Fixture, name: &str) -> PathBuf {
    f.scratch.path().join(name)
}

fn add(f: &Fixture, title: &str, goal: &str, criterion: &str) -> Result {
    f.ok(&[
        "add",
        "--title",
        title,
        "--goal",
        goal,
        "--criterion",
        criterion,
        "--approval",
        "ready",
    ])?;
    Ok(())
}

fn define_problem_queue(f: &Fixture) -> Result {
    add(
        f,
        "Export CSV",
        "Export the report using the report schema from task #2",
        "The exported CSV has every schema column",
    )?;
    f.ok(&[
        "require",
        "1",
        "--kind",
        "executable",
        "--item",
        "csvlint",
        "--scope",
        "project",
        "--stage",
        "check",
        "--reproduction",
        "csvlint executable missing",
    ])?;
    add(
        f,
        "Define report schema",
        "Choose the report columns and their order",
        "Schema names every report column in order",
    )?;
    add(
        f,
        "Improve reports",
        "Improve reports",
        "Reports are better",
    )?;
    add(
        f,
        "Export as CSV",
        "Export the same report as task #1 in CSV",
        "The exported CSV has every schema column",
    )?;
    Ok(())
}

fn recommendations(revision: i64) -> Value {
    json!({
        "summary": "Three changes would make this queue executable.",
        "findings": [
            {"task_ids":[1,4], "description":"Both tasks request the same CSV export. Their acceptance criteria also check the same schema columns.", "recommendation":"Keep the export in #1. Ask the owner whether #4 covers any distinct consumer before removing the duplicate."},
            {"task_ids":[3], "description":"Better reports is not measurable. The goal and its acceptance check leave the intended change open.", "recommendation":"Name one report behavior to change and specify an observable result the owner can verify."},
            {"task_ids":[1,2], "description":"The export depends on the later schema. Task #1 names task #2 as the source of its CSV columns.", "recommendation":"Define the schema before the export so the column names and order are known when work begins."}
        ],
        "questions": [{"task_id":3,"revision":revision,"question":"Which report behavior should change?"}],
        "proposed_order": {
            "task_ids":[2,1,3,4],
            "reason":"Task #2 supplies the schema that task #1 needs."
        }
    })
}

fn reply(f: &Fixture, proposal: Value) -> Result {
    let events = [
        json!({"type":"thread.started","thread_id":"fixture"}),
        json!({"type":"item.completed","item":{"type":"agent_message","text":proposal.to_string()}}),
        json!({"type":"turn.completed","usage":{}}),
    ];
    let output = events.map(|event| event.to_string()).join("\n") + "\n";
    fs::write(file(f, "queue-review-reply"), output)?;
    Ok(())
}

fn task_discussion(f: &Fixture, task: &str) -> Result<Value> {
    Ok(f.ok(&["discussion", task])?["topics"].clone())
}

fn snapshot_prompt(f: &Fixture) -> Result<(String, Value)> {
    let prompt = fs::read_to_string(file(f, "queue-review-prompt"))?;
    let (instruction, snapshot) = prompt.rsplit_once('\n').unwrap();
    Ok((instruction.to_string(), serde_json::from_str(snapshot)?))
}

fn pending_review(f: &Fixture) -> Result {
    let started = file(f, "queue-review-started");
    if started.exists() {
        fs::remove_file(started)?;
    }
    fs::write(file(f, "hold-queue-review"), "")?;
    Ok(())
}

fn release_review(f: &Fixture) -> Result {
    fs::remove_file(file(f, "hold-queue-review"))?;
    Ok(())
}

fn assert_review_input(f: &Fixture, id: &str) -> Result {
    let (instruction, input) = snapshot_prompt(f)?;
    for instruction_part in [
        "acceptance criterion",
        "prerequisites",
        "duplicate",
        "overlapping",
        "contradictions",
        "wrong order",
        id,
    ] {
        assert!(
            instruction.contains(instruction_part),
            "missing {instruction_part}"
        );
    }
    let tasks = input["tasks"].as_array().unwrap();
    assert_eq!(
        tasks
            .iter()
            .map(|task| task["id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert_eq!(
        tasks[0]["definition"]["goal"],
        "Export the report using the report schema from task #2"
    );
    assert_eq!(
        tasks[0]["definition"]["criteria"][0],
        "The exported CSV has every schema column"
    );
    assert_eq!(
        tasks[0]["prerequisites"][0]["requirement"]["item"],
        "csvlint"
    );
    assert_eq!(tasks[2]["pending_draft"]["goal"], "Improve some reports");
    let args = fs::read_to_string(file(f, "queue-review-args"))?;
    assert!(args.contains("sandbox_mode=\"read-only\"") && args.contains("queue-planner"));

    Ok(())
}

#[test]
fn queue_review_cli_returns_specific_advice_and_uses_guarded_owner_commands() -> Result {
    let f = setup()?;
    define_problem_queue(&f)?;
    f.ok(&[
        "edit",
        "3",
        "--goal",
        "Improve some reports",
        "--approval",
        "draft",
    ])?;
    // Another project in the same instance and a completed task in this project are outside scope.
    let other = f.scratch.path().join("another-project");
    fs::create_dir(&other)?;
    f.ok_in(
        &other,
        &[
            "add",
            "--title",
            "Other queue",
            "--goal",
            "Do other work",
            "--criterion",
            "Done",
        ],
    )?;
    add(
        &f,
        "Completed task",
        "The owner verifies a report",
        "The report exists",
    )?;
    f.ok(&["done", "6"])?;
    let before = f.ok(&["list", "--scope", "queue"])?;
    let proposal = recommendations(2);
    reply(&f, proposal.clone())?;

    let review = f.ok(&["queue-review"])?;
    assert_eq!(review["proposal"], proposal);
    assert_eq!(
        review["model"],
        json!({"provider":"codex","model":"queue-planner","effort":"high"})
    );
    assert_eq!(review["stale"], false);
    let id = review["snapshot"].as_str().unwrap();
    assert_eq!(id.len(), 64);
    assert_eq!(review["reviewed_queue"][2]["id"], 3);
    assert_eq!(review["reviewed_queue"][2]["revision"], 1);
    assert_eq!(review["reviewed_queue"][2]["pending_revision"], 2);

    assert_review_input(&f, id)?;

    let topic = task_discussion(&f, "3")?;
    assert!(topic[0]["title"].as_str().unwrap().contains(id));
    assert_eq!(
        topic[0]["messages"][0]["author"],
        "queue planner codex/queue-planner"
    );
    assert_eq!(topic[0]["messages"][0]["author_kind"], "ai");
    assert_eq!(
        topic[0]["messages"][0]["body"],
        proposal["questions"][0]["question"]
    );
    assert_eq!(topic[0]["messages"][0]["revision"], 2);
    assert_eq!(topic[0]["messages"][0]["unanswered"], true);
    assert_eq!(topic[0]["messages"][0]["planning"], Value::Null);
    assert_eq!(task_discussion(&f, "1")?, json!([]));

    // A retry after publication returns the original message receipt and no second question.
    let retried = f.ok(&["queue-review"])?;
    assert_eq!(retried, review);
    assert_eq!(task_discussion(&f, "3")?, topic);
    assert_eq!(f.ok(&["list", "--scope", "queue"])?, before);

    let version = |index: usize| {
        review["reviewed_queue"][index]["version"]
            .as_i64()
            .unwrap()
            .to_string()
    };
    let export_version = version(0);
    let schema_version = version(1);
    f.ok(&[
        "move",
        "2",
        "--before",
        "1",
        "--if-version",
        &schema_version,
    ])?;
    f.ok(&[
        "edit",
        "1",
        "--if-version",
        &export_version,
        "--goal",
        "Export the report using its approved schema",
    ])?;
    for args in [
        vec!["move", "2", "--if-version", &schema_version],
        vec![
            "edit",
            "1",
            "--if-version",
            &export_version,
            "--goal",
            "Stale goal",
        ],
        vec!["move", "6", "--before", "1"],
        vec!["edit", "6", "--goal", "Closed task"],
    ] {
        let failed = f.process().args(&args).output()?;
        assert_eq!(failed.status.code(), Some(4), "{args:?}: {failed:?}");
    }

    // Reject an invented ID before publishing even a well-formed question for another task.
    let mut invalid = proposal;
    invalid["findings"][0]["task_ids"] = json!([1, 6]);
    invalid["questions"][0]["question"] = json!("This should never be published.");
    reply(&f, invalid)?;
    let invalid = f.process().args(["queue-review"]).output()?;
    assert_eq!(invalid.status.code(), Some(4), "{invalid:?}");
    assert_eq!(task_discussion(&f, "3")?, topic);
    f.no_scratch()?;
    Ok(())
}

#[test]
fn queue_review_cli_accepts_a_sound_queue_beyond_two_hundred_tasks() -> Result {
    let f = setup()?;
    add(
        &f,
        "Define the schema",
        "Specify the columns",
        "The named columns are ordered",
    )?;
    let mut service = Service::find(f.db()?, &f.root)?.unwrap();
    let first = service.task(1)?.unwrap().definition().definition.clone();
    let remaining: Vec<_> = (2..=205)
        .map(|index| Definition {
            title: format!("Verify schema consumer {index}"),
            goal: format!("Verify schema consumer {index} uses the columns from task #1"),
            criteria: vec![format!("Consumer {index} preserves the column order")],
            ..first.clone()
        })
        .collect();
    service.create(&remaining, None, true)?;
    let sound = json!({
        "summary":"The schema is first and each consumer has its own check.",
        "findings":[], "questions":[], "proposed_order":null,
    });
    reply(&f, sound.clone())?;
    let report = f.ok(&["queue-review"])?;
    assert_eq!(report["proposal"], sound);
    assert_eq!(report["discussion"], json!([]));
    let (_, snapshot) = snapshot_prompt(&f)?;
    assert_eq!(snapshot["tasks"].as_array().unwrap().len(), 205);
    assert_eq!(
        snapshot["tasks"][204]["definition"]["title"],
        "Verify schema consumer 205"
    );
    assert_eq!(report["reviewed_queue"][204]["id"], 205);
    f.no_scratch()?;
    Ok(())
}

#[test]
fn queue_review_pty_cancels_retries_shows_stale_reports_and_posts_questions() -> Result {
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let f = setup()?;
            define_problem_queue(&f)?;
            reply(&f, recommendations(1))?;
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("project open", |s| s.contains("2 Queue"))?;
            press(&mut terminal, mouse, "2 Queue", "2")?;
            terminal.screen("queue open", |s| s.contains("Queue · 4 shown"))?;
            if !mouse {
                terminal.send("j")?;
                terminal.screen("second task selected", |s| s.contains("› #2 "))?;
                terminal.send("g")?;
                terminal.screen("g selects the first task", |s| s.contains("› #1 "))?;
            }
            pending_review(&f)?;
            press(&mut terminal, mouse, "w Review queue", "w")?;
            let pending = terminal.screen("review pending", |s| s.contains("Reviewing queue"))?;
            support::record("QUEUE REVIEW PENDING", mouse, &pending);
            support::eventually("planner starts", || {
                Ok(file(&f, "queue-review-started").exists().then_some(()))
            })?;
            press(&mut terminal, mouse, "Cancel", "\x1b")?;
            let cancelled = terminal.screen("review cancelled", |s| {
                !s.contains("Reviewing queue") && s.contains("Queue · 4 shown")
            })?;
            support::record("QUEUE REVIEW CANCELLED", mouse, &cancelled);
            support::eventually("cancelled planner scratch cleared", || {
                let workers = file(&f, "cache/ktask-dev/workers");
                let active = fs::read_dir(workers)?.any(|entry| {
                    entry.is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("run-"))
                });
                Ok((!active).then_some(()))
            })?;
            assert_eq!(task_discussion(&f, "3")?, json!([]));

            // An edit from another client during the provider call retains the report for
            // the old queue and suppresses its questions, even for an otherwise unchanged task.
            pending_review(&f)?;
            press(&mut terminal, mouse, "w Review queue", "w")?;
            support::eventually("retry planner starts", || {
                Ok(file(&f, "queue-review-started").exists().then_some(()))
            })?;
            f.ok(&["edit", "4", "--criterion", "The header matches the schema"])?;
            release_review(&f)?;
            let stale = terminal.screen("stale during review", |s| {
                s.contains("Queue changed since this snapshot.")
            })?;
            support::record("QUEUE REVIEW CHANGED WHILE PLANNING", mouse, &stale);
            assert_eq!(task_discussion(&f, "3")?, json!([]));
            press(&mut terminal, mouse, "Close", "\x1b")?;
            terminal.screen("old review closed", |s| !s.contains("Queue changed since"))?;

            press(&mut terminal, mouse, "w Review queue", "w")?;
            let reviewed = terminal.screen("recommendation opens", |s| {
                s.contains("Three changes would make this queue executable.")
            })?;
            support::record("QUEUE REVIEW RECOMMENDATIONS", mouse, &reviewed);
            if mouse {
                for _ in 0..8 {
                    terminal.wheel(true, cols / 2, rows / 2)?;
                }
            } else {
                terminal.send("\x1b[F")?;
            }
            let lower = terminal.screen("report contains order and question", |s| {
                s.contains("Proposed order") && s.contains("Which report behavior should change?")
            })?;
            support::record("QUEUE REVIEW PROPOSED ORDER AND QUESTION", mouse, &lower);
            assert!(lower.contains("#2 → #1 → #3 → #4") && lower.contains("supplies the schema"));

            f.ok(&[
                "edit",
                "4",
                "--criterion",
                "CSV includes the schema columns",
            ])?;
            let changed = terminal.screen("stale while report open", |s| {
                s.contains("Queue changed since this snapshot.")
            })?;
            support::record("QUEUE REVIEW CHANGED WHILE OPEN", mouse, &changed);
            press(&mut terminal, mouse, "Close", "\x1b")?;
            terminal.screen("review closed", |s| !s.contains("Queue changed since"))?;
            let report_task =
                terminal.screen("task row visible", |s| s.contains("Improve reports"))?;
            assert!(report_task.contains("#3"));
            press(&mut terminal, mouse, "Improve reports", "jj")?;
            terminal.screen("task #3 selected", |s| s.contains("› #3 "))?;
            press(&mut terminal, mouse, "d Discussion", "d")?;
            let topics =
                terminal.screen("queue review topic found", |s| s.contains("Queue review "));
            topics?;
            press(&mut terminal, mouse, "Open", "\r")?;
            let question = terminal.screen("question in task discussion", |s| {
                s.contains("unanswered") && s.contains("Which report behavior should change?")
            })?;
            support::record("QUEUE REVIEW QUESTION IN TASK DISCUSSION", mouse, &question);
            press(&mut terminal, mouse, "Close", "\x1b")?;
            terminal.screen("discussion closed", |s| !s.contains("Task #3 · Discussion"))?;
            terminal.send("q")?;
            terminal.finish()?;
            f.no_scratch()?;
        }
    }
    Ok(())
}
