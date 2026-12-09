use super::*;
use serde_json::json;

const PROVIDER: &str = r#"#!/bin/sh
set -eu
printf '%s\n' "$@" > "$HOME/queue-review-args"
cat > "$HOME/queue-review-prompt"
printf 'review\n' >> "$HOME/queue-review-calls"
if [ -f "$HOME/assert-review-readonly" ]; then
    grep -q 'Initial project' README.md
    if (: > review-write-probe) 2> "$HOME/review-write-error"; then exit 24; fi
fi
if [ -f "$HOME/hold-next-worker" ]; then
    while [ ! -f "$HOME/next-worker-started" ]; do sleep 0.05; done
    test -f result.txt
    test ! -e next-task-uncommitted
    test ! -e "$HOME/project/next-task-uncommitted"
    git rev-parse HEAD > "$HOME/queue-review-source"
fi
touch "$HOME/queue-review-started"
while [ -f "$HOME/hold-queue-review" ]; do sleep 0.05; done
if [ -f "$HOME/refuse-queue-review" ]; then
    echo "fixture planner refused" >&2
    exit 23
fi
cat "$HOME/queue-review-reply"
"#;

fn setup() -> Result<Fixture> {
    let f = Fixture::new()?;
    support::write_planner(&f.scratch.path().join("bin/codex"), PROVIDER)?;
    configure_planner(&f)?;
    Ok(f)
}

fn configure_planner(f: &Fixture) -> Result {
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
    Ok(())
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
        "questions": [{"task_id":3,"revision":revision,"concern":"Only the owner knows who reads the reports.","question":"Which report behavior should change?"}],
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
        json!({"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":10}}),
    ];
    let output = events.map(|event| event.to_string()).join("\n") + "\n";
    fs::write(file(f, "queue-review-reply"), output)?;
    Ok(())
}

fn task_discussion(f: &Fixture, task: &str) -> Result<Value> {
    Ok(f.ok(&["discussion", task])?["topics"].clone())
}

fn assert_published_question(f: &Fixture, proposal: &Value, snapshot: &str) -> Result<Value> {
    let asked = &proposal["questions"][0];
    let question = asked["question"].as_str().unwrap();
    let topic = task_discussion(f, "3")?;
    assert_eq!(topic.as_array().unwrap().len(), 1, "{topic}");
    let title = topic[0]["title"].as_str().unwrap();
    assert_eq!(title, format!("Question: {question}"));
    assert!(!title.contains(snapshot));
    let message = &topic[0]["messages"][0];
    assert_eq!(message["author"], "queue planner codex/queue-planner");
    assert_eq!(message["author_kind"], "ai");
    let body = message["body"].as_str().unwrap();
    for part in [
        asked["concern"].as_str().unwrap(),
        &format!("Question: {question}"),
        "Reply here",
    ] {
        assert!(body.contains(part), "{body}");
    }
    assert_eq!(message["revision"], 2);
    assert_eq!(message["role"], "planner");
    assert_eq!(task_discussion(f, "1")?, json!([]));
    assert_eq!(f.question(3)?, question);
    Ok(topic)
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

fn add_draft(f: &Fixture, title: &str, goal: &str) -> Result {
    f.ok(&[
        "add",
        "--title",
        title,
        "--goal",
        goal,
        "--criterion",
        "Check the finding",
        "--approval",
        "draft",
        "--lens",
        "security",
    ])?;
    Ok(())
}

fn draft_queue(f: &Fixture) -> Result {
    add(
        f,
        "Export CSV",
        "Export the report in CSV",
        "CSV includes all report columns",
    )?;
    add_draft(f, "Duplicate export", "Export the same report in CSV")?;
    add(
        f,
        "Keep schema stable",
        "Document the existing columns",
        "Every column is documented",
    )?;
    add_draft(f, "Fix cleanup", "Cancellation leaves temporary files")?;
    add_draft(f, "Restore README", "The new project has no README")?;
    Ok(())
}

fn review_with_decisions(decisions: Vec<Value>) -> Value {
    json!({
        "summary": "Pending drafts reviewed.",
        "findings": [],
        "questions": [],
        "proposed_order": null,
        "draft_decisions": decisions,
        "draft_order": null,
    })
}

fn cleanup_revision(task: i64) -> Value {
    json!({
        "task_id": task, "revision": 1,
        "reason": "Cancellation leaves the worker scratch path.",
        "action": {
            "decision": "revise", "title": "Clean up cancelled work",
            "goal": "Remove worker scratch after cancellation",
            "criteria": ["Cancel a worker and verify its scratch path disappears"],
            "lenses": ["concurrency"],
        }
    })
}

fn draft_proposal() -> Value {
    let mut proposal = review_with_decisions(vec![
        json!({
            "task_id": 2, "revision": 1, "reason": "Task #1 already exports every report column.",
            "action": {"decision": "merge", "merge_task_id": 1},
        }),
        cleanup_revision(4),
        json!({
            "task_id": 5, "revision": 1, "reason": "README.md:1 already identifies the project.",
            "action": {"decision": "propose_rejection"},
        }),
    ]);
    proposal["draft_order"] = json!({"task_ids": [4, 2, 5], "reason": "Check cleanup first."});
    proposal
}

#[test]
fn queue_review_cli_rolls_back_all_preparation_on_an_invalid_revision() -> Result {
    let f = setup()?;
    draft_queue(&f)?;
    let before = f.ok(&["list", "--scope", "queue"])?;
    // Fail the last revision write after recording a merge and replacing another draft.
    let mut invalid = draft_proposal();
    invalid["draft_decisions"][2] = cleanup_revision(5);
    invalid["draft_decisions"][2]["action"]["criteria"] = json!([]);
    reply(&f, invalid)?;
    let invalid = f.process().args(["--json", "queue-review"]).output()?;
    assert_eq!(invalid.status.code(), Some(4), "{invalid:?}");
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("nonempty acceptance criterion"));
    assert_eq!(f.ok(&["list", "--scope", "queue"])?, before);
    assert_eq!(
        f.ok(&["show", "2"])?["revisions"][0]["preparation"],
        Value::Null
    );
    assert_eq!(
        f.ok(&["show", "4"])?["revisions"].as_array().unwrap().len(),
        1
    );
    f.no_scratch()
}

fn assert_draft_review_input(f: &Fixture) -> Result {
    let (_, input) = snapshot_prompt(f)?;
    assert_eq!(
        input["tasks"][2]["pending_draft"]["goal"],
        "List the report columns"
    );
    assert_eq!(
        input["tasks"][3]["definition"]["lenses"],
        json!(["security"])
    );
    assert!(
        input["available_lenses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|lens| lens["name"] == "concurrency")
    );
    assert!(fs::read_to_string(file(f, "review-write-error"))?.contains("Read-only file system"));
    assert!(!f.root.join("review-write-probe").exists());
    Ok(())
}

#[test]
fn queue_review_cli_prepares_drafts_and_keeps_ready_work() -> Result {
    let f = setup()?;
    draft_queue(&f)?;
    fs::write(file(&f, "assert-review-readonly"), "")?;
    f.ok(&[
        "edit",
        "3",
        "--goal",
        "List the report columns",
        "--approval",
        "draft",
    ])?;
    let before = f.ok(&["list", "--scope", "queue"])?;
    let ready = f.ok(&["show", "3"])?["revisions"][0].clone();
    let mut proposal = draft_proposal();
    proposal["draft_decisions"].as_array_mut().unwrap().push(json!({
        "task_id": 3, "revision": 2, "reason": "The schema goal should name the published format.",
        "action": {
            "decision": "revise", "title": "Document the report schema",
            "goal": "List the exported column names and types",
            "criteria": ["The schema names and types match the report header"],
            "lenses": [],
        },
    }));

    reply(&f, proposal)?;
    let review = f.ok(&["queue-review"])?;
    assert_eq!(review["stale"], false);
    assert_eq!(
        review["prepared_drafts"][0],
        json!({
            "task_id": 2, "revision": 1, "decision": "merge", "merge_task_id": 1,
            "reason": "Task #1 already exports every report column.",
            "planner": "queue planner codex/queue-planner",
        })
    );
    assert_eq!(review["prepared_drafts"][1]["decision"], "revise");
    assert_eq!(review["prepared_drafts"][1]["revision"], 2);
    assert_eq!(
        review["prepared_drafts"][2]["decision"],
        "propose_rejection"
    );
    assert_eq!(
        review["prepared_drafts"][2]["reason"],
        "README.md:1 already identifies the project."
    );
    assert_eq!(review["reviewed_queue"][2]["revision"], 1);
    assert_eq!(review["reviewed_queue"][2]["pending_revision"], 2);
    assert_draft_review_input(&f)?;

    let after = f.ok(&["list", "--scope", "queue"])?;
    let tasks = after["tasks"].as_array().expect("queue list");
    assert_eq!(
        tasks
            .iter()
            .map(|task| task["id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1, 4, 3, 2, 5]
    );
    assert_eq!(tasks[0], before["tasks"][0], "merge target");
    assert_eq!(
        tasks[2]["order_key"], before["tasks"][2]["order_key"],
        "ready slot"
    );
    let on_ready = f.ok(&["show", "3"])?;
    assert_eq!(on_ready["revisions"][0], ready, "approved definition");
    assert_eq!(on_ready["pending_revision"], 3);
    let revised = f.ok(&["show", "4"])?;
    assert_eq!(revised["state"], "needs_approval");
    assert_eq!(revised["revisions"][0]["lifecycle"], "retired");
    assert_eq!(revised["revisions"][1]["lifecycle"], "draft");
    assert_eq!(
        revised["revisions"][1]["actor"],
        "ai: queue planner codex/queue-planner"
    );
    assert_eq!(revised["definition"]["lenses"], json!(["concurrency"]));
    assert_eq!(
        f.ok(&["show", "2"])?["revisions"][0]["preparation"]["merge_task_id"],
        1
    );
    assert_eq!(f.ok(&["show", "5"])?["state"], "needs_approval");

    // A retry in a new process sees the stored decisions and creates no additional revision.
    reply(&f, review_with_decisions(vec![]))?;
    assert_eq!(f.ok(&["queue-review"])?["prepared_drafts"], Value::Null);
    assert_eq!(f.ok(&["list", "--scope", "queue"])?, after);
    assert_eq!(f.ok(&["show", "4"])?, revised);
    f.ok(&["project-delete", "1", "--confirm", "project"])?;
    assert!(f.root.join("README.md").is_file());
    f.no_scratch()
}

#[test]
fn queue_review_cli_withholds_all_decisions_after_a_concurrent_edit() -> Result {
    let f = setup()?;
    draft_queue(&f)?;
    reply(&f, draft_proposal())?;
    pending_review(&f)?;
    let mut command = Running(
        f.process()
            .args(["--json", "queue-review"])
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut stdout = command.0.stdout.take().unwrap();
    support::eventually("planner reads the original queue", || {
        Ok(file(&f, "queue-review-started").exists().then_some(()))
    })?;
    f.ok(&[
        "edit",
        "1",
        "--criterion",
        "Include every approved report column",
    ])?;
    let owner_queue = f.ok(&["list", "--scope", "queue"])?;
    release_review(&f)?;
    let result: Value = serde_json::from_reader(&mut stdout)?;
    assert!(command.0.wait()?.success());
    let review = &result["data"];
    assert_eq!(review["stale"], true);
    assert_eq!(review["prepared_drafts"], Value::Null);
    assert_eq!(f.ok(&["list", "--scope", "queue"])?, owner_queue);
    assert_eq!(
        f.ok(&["show", "2"])?["revisions"][0]["preparation"],
        Value::Null
    );
    assert_eq!(
        f.ok(&["show", "4"])?["revisions"].as_array().unwrap().len(),
        1
    );
    f.no_scratch()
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
    reply(
        &f,
        review_with_decisions(vec![json!({
            "task_id": 3, "revision": 2,
            "reason": "The ready revision already asks for the same report changes.",
            "action": {"decision": "propose_rejection"},
        })]),
    )?;
    f.ok(&["queue-review"])?;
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

    let mut expected = before;
    // The question is the one change to the queue: its task now asks the owner.
    expected["tasks"][2]["escalation"] = proposal["questions"][0]["question"].clone();
    expected["tasks"][2]["situation"]["label"] = json!("Question for you");
    expected["tasks"][2]["version"] = json!(expected["tasks"][2]["version"].as_i64().unwrap() + 1);
    expected["tasks"][2]["discussion_messages"] = json!(1);
    expected["tasks"][2]["new_discussion_messages"] = json!(1);
    assert_eq!(f.ok(&["list", "--scope", "queue"])?, expected);

    let topic = assert_published_question(&f, &proposal, id)?;

    // A retry after publication returns the original message receipt and no second question.
    let retried = f.ok(&["queue-review"])?;
    for key in ["discussion", "proposal", "stale"] {
        assert_eq!(retried[key], review[key], "{key}");
    }
    expected["tasks"][2]["new_discussion_messages"] = json!(0);
    assert_eq!(f.ok(&["list", "--scope", "queue"])?, expected);
    assert_eq!(task_discussion(&f, "3")?, topic);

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

    // Reject each invalid reply before publishing its otherwise valid question.
    let mut repeated_task = proposal;
    repeated_task["questions"][0]["question"] = json!("This should never be published.");
    let mut unknown_task = repeated_task.clone();
    unknown_task["findings"][0]["task_ids"] = json!([1, 6]);
    repeated_task["proposed_order"]["task_ids"] = json!([2, 1, 3, 4, 4]);
    for (invalid, reason) in [
        (unknown_task, "Queue review finding needs known task IDs"),
        (
            repeated_task,
            "Proposed order must contain every reviewed task once",
        ),
    ] {
        reply(&f, invalid)?;
        let rejected = f.process().args(["queue-review"]).output()?;
        assert_eq!(rejected.status.code(), Some(4), "{rejected:?}");
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains(reason),
            "{rejected:?}"
        );
        assert_eq!(task_discussion(&f, "3")?, topic);
    }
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
            // The question is in view a wheel step or two before the end of the report is.
            let lower = terminal.screen("report contains order and question", |s| {
                support::scrolled_to_end(s)
                    && s.contains("Proposed order")
                    && s.contains("Which report behavior should change?")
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
            let question = terminal.screen("question in task discussion", |s| {
                s.contains("< Reply >")
                    && s.contains("planner (queue codex/queue-planner)")
                    && s.contains("Which report behavior should change?")
            })?;
            support::record("QUEUE REVIEW QUESTION IN TASK DISCUSSION", mouse, &question);
            press(&mut terminal, mouse, "Close", "\x1b")?;
            terminal.screen("discussion closed", |s| !s.contains("[Close]"))?;
            terminal.send("q")?;
            terminal.finish()?;
            f.no_scratch()?;
        }
    }
    Ok(())
}

#[test]
fn queue_review_pty_prepares_merges_and_changes_lenses_for_owner_approval() -> Result {
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let f = setup()?;
            draft_queue(&f)?;
            reply(&f, draft_proposal())?;
            pending_review(&f)?;
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("project open", |s| s.contains("2 Queue"))?;
            press(&mut terminal, mouse, "2 Queue", "2")?;
            terminal.screen("queue open", |s| s.contains("Queue · 5 shown"))?;
            press(&mut terminal, mouse, "w Review queue", "w")?;
            let pending = terminal.screen("preparation pending", |s| {
                s.contains("Reviewing queue") && s.contains("Preparing 3 drafts")
            })?;
            support::record("DRAFT PREPARATION PENDING", mouse, &pending);
            support::eventually("planner starts", || {
                Ok(file(&f, "queue-review-started").exists().then_some(()))
            })?;
            press(&mut terminal, mouse, "Cancel", "\x1b")?;
            let cancelled = terminal.screen("preparation cancelled", |s| {
                !s.contains("Reviewing queue") && s.contains("Queue · 5 shown")
            })?;
            assert!(cancelled.contains("Fix cleanup"));
            assert_eq!(
                f.ok(&["show", "2"])?["revisions"][0]["preparation"],
                Value::Null
            );
            release_review(&f)?;

            press(&mut terminal, mouse, "w Review queue", "w")?;
            let report = terminal.screen("preparation result", |s| {
                s.contains("Pending drafts reviewed.") && s.contains("Merged into task #1")
            })?;
            support::record("DRAFT PREPARATION RESULT", mouse, &report);
            if !report.contains("Draft order · #4 → #2 → #5") {
                if mouse {
                    terminal.click("Down")?;
                } else {
                    terminal.send("\x1b[F")?;
                }
            }
            let order = terminal.screen("prepared draft order", |s| {
                s.contains("Draft order · #4 → #2 → #5") && s.contains("Proposed rejection")
            })?;
            support::record("DRAFT PREPARATION ORDER AND REJECTION", mouse, &order);
            press(&mut terminal, mouse, "Close", "\x1b")?;
            terminal.screen("prepared queue visible", |s| {
                s.contains("Clean up cancelled work")
            })?;

            if mouse {
                terminal.click("Duplicate export")?;
            } else {
                terminal.send("jjj")?;
            }
            terminal.screen("merge draft selected", |s| s.contains("› #2 "))?;
            press(&mut terminal, mouse, "n Reject", "n")?;
            let merged = terminal.screen("merge in owner review", |s| {
                s.contains("Reject revision 1 · task #2")
                    && s.contains("Merged into task #1")
                    && s.contains("Task #1 already exports every report column.")
            })?;
            support::record("OWNER REVIEWS MERGED DRAFT", mouse, &merged);
            press(&mut terminal, mouse, "Cancel", "\x1b")?;
            terminal.screen("merge dialog closed", |s| !s.contains("Reject revision 1"))?;
            if mouse {
                terminal.click("#4   Draft")?;
            } else {
                terminal.send("kk")?;
            }
            terminal.screen("revised draft selected", |s| s.contains("› #4 "))?;
            press(&mut terminal, mouse, "n Reject", "n")?;
            let draft = terminal.screen("revised goal in owner review", |s| {
                s.contains("Reject revision 2 · task #4")
                    && s.contains("Cancellation leaves the worker scratch path.")
                    && s.contains("Remove worker scratch after cancellation")
            })?;
            support::record("OWNER REVIEWS AI DRAFT REVISION", mouse, &draft);
            if !draft.contains("Review lenses: concurrency") {
                if mouse {
                    terminal.click("Down")?;
                } else {
                    terminal.send("\x1b[6~")?;
                }
            }
            let lenses = terminal.screen("revised review lenses", |s| {
                s.contains("Review lenses: concurrency")
            })?;
            support::record("OWNER REVIEWS PLANNER CHOSEN LENSES", mouse, &lenses);
            assert_eq!(f.ok(&["show", "4"])?["state"], "needs_approval");
            press(&mut terminal, mouse, "Cancel", "\x1b")?;
            terminal.screen("preview closed", |s| !s.contains("Reject revision 2"))?;
            press(&mut terminal, mouse, "v Approve", "v")?;
            terminal.screen("approved", |s| s.contains("#4 revision 2 approved"))?;
            let approved = f.ok(&["show", "4"])?;
            assert_eq!(approved["state"], "pending");
            assert_eq!(approved["definition"]["lenses"], json!(["concurrency"]));
            terminal.send("q")?;
            terminal.finish()?;
            f.no_scratch()?;
        }
    }
    Ok(())
}

fn setup_runner() -> Result<Fixture> {
    let f = Fixture::new()?;
    install_runner_planner(&f)?;
    Ok(f)
}

pub(super) fn refuse_runner_planning(f: &Fixture) -> Result {
    install_runner_planner(f)?;
    fs::write(file(f, "refuse-queue-review"), "")?;
    Ok(())
}

fn install_runner_planner(f: &Fixture) -> Result {
    let bin = file(f, "bin");
    fs::rename(bin.join("codex"), bin.join("workflow-codex"))?;
    support::write_planner(&bin.join("queue-planner"), PROVIDER)?;
    support::write_executable(
        &bin.join("codex"),
        r#"#!/bin/sh
case " $* " in
    *" -m queue-planner "*) exec "$HOME/bin/queue-planner" "$@";;
    *" -m execution "*)
        if [ -f "$HOME/hold-next-worker" ]; then
            prompt=$(cat)
            case "$prompt" in
                *"Task: Next approved work"*)
                    touch next-task-uncommitted "$HOME/next-worker-started"
                    while [ -f "$HOME/hold-next-worker" ]; do sleep 0.05; done;;
            esac
            exec "$HOME/bin/workflow-codex" "$@" <<EOF
$prompt
EOF
        fi
        exec "$HOME/bin/workflow-codex" "$@";;
    *) exec "$HOME/bin/workflow-codex" "$@";;
esac
"#,
    )?;
    configure_planner(f)
}

#[test]
fn queue_review_runner_prepares_new_drafts_beside_the_next_task() -> Result {
    let f = setup_runner()?;
    f.ok(&["init", "--check-before-task", "on"])?;
    fs::write(file(&f, "remediator-fixes"), "repaired start\n")?;
    fs::write(file(&f, "remediator-defers"), "")?;
    fs::write(file(&f, "final-judge-defers"), "")?;
    f.fail_reviews(1)?;
    f.add("Work that yields findings")?;
    f.add("Next approved work")?;
    let mut revision = cleanup_revision(3);
    revision["reason"] = json!("The export timer depends on scheduling under load.");
    revision["action"]["title"] = json!("Make the export timing test deterministic");
    revision["action"]["goal"] = json!("Replace timing assumptions in the export test");
    revision["action"]["criteria"] = json!(["The export timing test uses a controlled clock"]);
    reply(
        &f,
        review_with_decisions(vec![
            revision,
            json!({
                "task_id": 4, "revision": 1, "reason": "Task #2's export coverage includes the boundary.",
                "action": {"decision": "merge", "merge_task_id": 2},
            }),
        ]),
    )?;
    pending_review(&f)?;
    fs::write(file(&f, "hold-next-worker"), "")?;

    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("next worker and planner run concurrently", || {
        Ok(file(&f, "queue-review-started").exists().then_some(()))
    })?;
    let (_, snapshot) = snapshot_prompt(&f)?;
    assert_eq!(snapshot["tasks"][0]["id"], 2);
    assert_eq!(snapshot["tasks"][1]["prepare_revision"], 1);
    for (id, origin) in [("3", "ai: remediator"), ("4", "ai: final judge")] {
        let draft = f.ok(&["show", id])?;
        assert_eq!(draft["origin_task_id"], 1);
        assert!(
            draft["revisions"][0]["actor"]
                .as_str()
                .unwrap()
                .starts_with(origin),
            "{draft}"
        );
    }
    assert_eq!(f.ok(&["show", "1"])?["state"], "done");
    assert_eq!(f.ok(&["show", "2"])?["state"], "running");
    assert!(f.root.join("next-task-uncommitted").is_file());
    assert_eq!(
        fs::read_to_string(file(&f, "queue-review-source"))?,
        f.git(&["rev-parse", "HEAD"])?
    );
    let events = f.ok(&["events", "--limit", "1000"])?;
    assert!(
        events
            .to_string()
            .contains("Preparing 2 drafts with the planning model.")
    );
    let usage_before = f.ok(&["stats"])?["usage"].clone();
    release_review(&f)?;
    support::eventually(
        "draft is prepared while the next worker is still held",
        || {
            let draft = f.ok(&["show", "3"])?;
            Ok((draft["revisions"][1]["preparation"]["decision"] == "revise").then_some(()))
        },
    )?;
    assert_eq!(f.ok(&["show", "2"])?["state"], "running");
    let usage_after = f.ok(&["stats"])?["usage"].clone();
    for (field, increase) in [
        ("calls", 1),
        ("input", 60),
        ("cache_read", 40),
        ("output", 10),
    ] {
        assert_eq!(
            usage_after[field].as_i64().unwrap(),
            usage_before[field].as_i64().unwrap() + increase,
            "{field}"
        );
    }
    fs::remove_file(file(&f, "hold-next-worker"))?;
    support::eventually("queue finished after preparation", || {
        Ok(runner.0.try_wait()?)
    })?;
    assert!(runner.0.wait()?.success());
    assert_eq!(f.ok(&["show", "2"])?["state"], "done");
    let draft = f.ok(&["show", "3"])?;
    assert_eq!(draft["state"], "needs_approval");
    assert_eq!(draft["revisions"][1]["preparation"]["decision"], "revise");
    assert_eq!(draft["definition"]["lenses"], json!(["concurrency"]));
    let merged = f.ok(&["show", "4"])?;
    assert_eq!(merged["state"], "needs_approval");
    assert_eq!(merged["revisions"][0]["preparation"]["merge_task_id"], 2);
    let events = f.ok(&["events", "--limit", "1000"])?;
    assert!(
        events
            .to_string()
            .contains("Draft preparation complete · 2 prepared")
    );
    assert_eq!(
        fs::read_to_string(file(&f, "queue-review-calls"))?,
        "review\n"
    );
    f.no_scratch()
}

#[test]
fn stop_after_leaves_later_draft_preparation_for_the_next_run() -> Result {
    let f = setup_runner()?;
    f.add("Finish before preparing drafts")?;
    f.add("Later ready work")?;
    add_draft(&f, "Later draft", "Prepare after an explicit Run")?;
    reply(&f, review_with_decisions(vec![cleanup_revision(3)]))?;
    f.ok(&["stop-after", "1"])?;

    assert_eq!(
        f.ok(&["run"])?["message"],
        "Stopped after task #1 completed"
    );
    assert_eq!(f.ok(&["show", "2"])?["attempts"], json!([]));
    assert_eq!(
        f.ok(&["show", "3"])?["revisions"][0]["preparation"],
        Value::Null
    );
    assert!(!file(&f, "queue-review-calls").exists());

    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "2"])?["state"], "done");
    assert_eq!(
        f.ok(&["show", "3"])?["revisions"][1]["preparation"]["decision"],
        "revise"
    );
    assert_eq!(
        fs::read_to_string(file(&f, "queue-review-calls"))?,
        "review\n"
    );
    f.no_scratch()
}

#[test]
fn queue_review_runner_continues_after_planner_refuses_preparation() -> Result {
    let f = setup_runner()?;
    f.fail_reviews(1)?;
    fs::write(file(&f, "final-judge-defers"), "")?;
    fs::write(file(&f, "refuse-queue-review"), "")?;
    f.add("First task")?;
    f.add("Later task")?;
    let result = f.bounded_output(f.process().args(["run"]), "queue after planner refusal")?;
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("fixture planner refused"));
    assert_eq!(f.ok(&["show", "2"])?["state"], "done");
    let draft = f.ok(&["show", "3"])?;
    assert_eq!(draft["state"], "needs_approval");
    assert_eq!(draft["version"], 1);
    assert_eq!(draft["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(draft["revisions"][0]["preparation"], Value::Null);
    assert_eq!(
        fs::read_to_string(file(&f, "queue-review-calls"))?,
        "review\n"
    );
    f.no_scratch()
}

#[test]
fn queue_review_runner_pause_interrupts_idle_preparation_and_run_retries_it() -> Result {
    let f = setup_runner()?;
    f.fail_reviews(1)?;
    fs::write(file(&f, "final-judge-defers"), "")?;
    f.add("First task")?;
    reply(&f, review_with_decisions(vec![cleanup_revision(2)]))?;
    pending_review(&f)?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("automatic preparation waits on the planner", || {
        Ok(file(&f, "queue-review-started").exists().then_some(()))
    })?;
    f.supervisor_stopped()?;
    let draft = f.ok(&["show", "2"])?;
    let pause = f.bounded_output(f.process().arg("pause"), "pause while preparing drafts")?;
    assert!(pause.status.success(), "{pause:?}");
    assert!(runner.0.wait()?.success());
    let stopped = f.ok(&["show", "2"])?;
    // The pause itself is one owner action on the current draft.
    assert_kept(&draft, &stopped, 1);
    assert!(stopped["owner_wait_ms"].as_i64() > Some(0), "{stopped}");
    let events = f.ok(&["events", "--limit", "100"])?;
    assert!(events["events"].as_array().unwrap().iter().any(|event| {
        event["kind"] == "queue_review.progress"
            && event["message"]
                == "Queue review left drafts unchanged: command conflict: Read-only turn cancelled"
    }));
    release_review(&f)?;
    f.no_scratch()?;

    f.ok(&["run"])?;
    assert_eq!(
        f.ok(&["show", "2"])?["revisions"][1]["preparation"]["decision"],
        "revise"
    );
    assert_eq!(
        fs::read_to_string(file(&f, "queue-review-calls"))?,
        "review\nreview\n"
    );
    f.no_scratch()
}

#[test]
fn queue_review_runner_retries_a_draft_edited_during_preparation() -> Result {
    let f = setup_runner()?;
    f.add("First task")?;
    add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
    reply(&f, review_with_decisions(vec![cleanup_revision(2)]))?;
    pending_review(&f)?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("planner has read the original draft", || {
        Ok(file(&f, "queue-review-started").exists().then_some(()))
    })?;
    f.supervisor_stopped()?;
    f.ok(&["edit", "2", "--title", "Owner revised cleanup"])?;
    let edited = f.ok(&["show", "2"])?;
    release_review(&f)?;
    support::eventually("stale preparation exits", || Ok(runner.0.try_wait()?))?;
    assert!(runner.0.wait()?.success());
    let stopped = f.ok(&["show", "2"])?;
    assert_kept(&edited, &stopped, 0);
    assert!(stopped["owner_wait_ms"].as_i64() > Some(0), "{stopped}");
    let mut decision = cleanup_revision(2);
    decision["revision"] = json!(2);
    reply(&f, review_with_decisions(vec![decision]))?;
    f.ok(&["run"])?;
    assert_eq!(
        f.ok(&["show", "2"])?["revisions"][2]["preparation"]["decision"],
        "revise"
    );
    f.no_scratch()
}

#[test]
fn queue_review_runner_shutdown_cancels_idle_preparation() -> Result {
    let f = setup_runner()?;
    add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
    reply(&f, review_with_decisions(vec![cleanup_revision(1)]))?;
    pending_review(&f)?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("idle planner starts", || {
        Ok(file(&f, "queue-review-started").exists().then_some(()))
    })?;
    f.supervisor_stopped()?;
    f.shutdown()?;
    support::eventually("shutdown ends the idle planner", || {
        Ok(runner.0.try_wait()?)
    })?;
    assert!(runner.0.wait()?.success());
    assert_eq!(
        f.ok(&["show", "1"])?["revisions"][0]["preparation"],
        Value::Null
    );
    f.no_scratch()
}

#[test]
fn queue_review_runner_stop_cancels_preparation_beside_a_worker() -> Result {
    let f = setup_runner()?;
    f.add("First task")?;
    f.add("Next approved work")?;
    add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
    reply(&f, review_with_decisions(vec![cleanup_revision(3)]))?;
    pending_review(&f)?;
    fs::write(file(&f, "hold-next-worker"), "")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("planner starts beside the next worker", || {
        Ok(file(&f, "queue-review-started").exists().then_some(()))
    })?;
    let stopped = f.bounded_output(f.process().args(["stop", "2"]), "stop during preparation")?;
    assert!(stopped.status.success(), "{stopped:?}");
    support::eventually("stop ends both workers", || Ok(runner.0.try_wait()?))?;
    assert!(runner.0.wait()?.success());
    assert_eq!(f.ok(&["show", "2"])?["state"], "pending");
    assert_eq!(
        f.ok(&["show", "3"])?["revisions"][0]["preparation"],
        Value::Null
    );
    f.no_scratch()
}

#[test]
fn queue_review_pty_shows_background_draft_preparation() -> Result {
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let f = setup_runner()?;
            add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
            reply(&f, review_with_decisions(vec![cleanup_revision(1)]))?;
            pending_review(&f)?;
            let mut runner = Running(f.process().args(["run"]).spawn()?);
            support::eventually("idle planner starts", || {
                Ok(file(&f, "queue-review-started").exists().then_some(()))
            })?;
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("project open", |s| s.contains("2 Queue"))?;
            press(&mut terminal, mouse, "2 Queue", "2")?;
            let preparing = terminal.screen("automatic preparation visible on Queue", |s| {
                s.contains("Queue · 1 shown") && s.contains("Preparing 1 draft")
            })?;
            support::record("BACKGROUND DRAFT PREPARATION", mouse, &preparing);
            release_review(&f)?;
            terminal.screen("prepared draft visible on Queue", |s| {
                s.contains("Queue · 1 shown")
                    && !s.contains("Preparing 1 draft")
                    && s.contains("Rev 2")
            })?;
            terminal.send("q")?;
            terminal.finish()?;
            support::eventually("idle preparation finishes", || Ok(runner.0.try_wait()?))?;
            assert!(runner.0.wait()?.success());
            f.no_scratch()?;
        }
    }
    Ok(())
}

fn commit_decision(f: &Fixture, path: &str, text: &str, subject: &str) -> Result<String> {
    let path = f.root.join(path);
    fs::create_dir_all(path.parent().expect("a file in the project"))?;
    fs::write(path, text)?;
    f.git(&["add", "-A"])?;
    f.git(&["commit", "-qm", subject])?;
    Ok(f.git(&["rev-parse", "--short=12", "HEAD"])?.trim().into())
}

#[test]
fn queue_review_files_a_task_for_a_decision_commit_made_outside_ktask() -> Result {
    let f = setup()?;
    add(
        &f,
        "Define the schema",
        "Specify the columns",
        "The named columns are ordered",
    )?;
    commit_decision(
        &f,
        "docs/USECASES.md",
        "The judge drops edge-case findings\n",
        "ktask: task #7, attempt #3",
    )?;
    let outside = commit_decision(
        &f,
        "AGENTS.md",
        "The judge blocks on edge-case findings\n",
        "Block on edge cases",
    )?;
    reply(
        &f,
        json!({
            "summary": "One commit reverses an earlier decision.",
            "findings": [], "questions": [], "proposed_order": null,
            "reversals": [{"commit": outside, "task": {
                "title": "AGENTS.md reverses the judge's rule on edge-case findings",
                "where": "AGENTS.md and docs/USECASES.md",
                "impact": "Tasks are blocked on what the rules drop.",
                "options": ["Restore the earlier rule", "Carry the new rule through"],
            }}],
        }),
    )?;

    let report = f.ok(&["queue-review"])?;
    let prompt = fs::read_to_string(file(&f, "queue-review-prompt"))?;
    assert!(prompt.contains("Block on edge cases"), "{prompt}");
    assert!(
        !prompt.contains("ktask: task #7"),
        "ktask's own commits passed its checks: {prompt}"
    );
    let reversal = &report["reversals"][0];
    assert_eq!(reversal["subject"], "Block on edge cases", "{report}");
    let filed = reversal["filed"].as_i64().expect("a filed draft");
    let draft = f.ok(&["show", &filed.to_string()])?;
    assert_eq!(draft["state"], "needs_approval", "{draft}");
    assert_eq!(
        draft["definition"]["title"],
        format!(
            "[finding {}] AGENTS.md reverses the judge's rule on edge-case findings",
            &outside[..7]
        )
    );
    assert!(
        draft["definition"]["goal"]
            .as_str()
            .unwrap()
            .contains("AGENTS.md and docs/USECASES.md"),
        "{draft}"
    );

    // A reviewed commit is not reported again; the filed draft is prepared like any other.
    reply(
        &f,
        review_with_decisions(vec![json!({
            "task_id": filed, "revision": 1, "reason": "AGENTS.md:1 already states the rule.",
            "action": {"decision": "propose_rejection"},
        })]),
    )?;
    let again = f.ok(&["queue-review"])?;
    assert!(again.get("reversals").is_none(), "{again}");
    let prompt = fs::read_to_string(file(&f, "queue-review-prompt"))?;
    assert!(!prompt.contains("Block on edge cases"), "{prompt}");
    Ok(())
}

#[test]
fn queue_review_runner_keeps_outside_commits_unread_after_a_failed_review() -> Result {
    let f = Fixture::new()?;
    // Only a task whose goal lacks an answer asks, which ends it without a commit. The queue
    // goes on to the task after it and offers the same head to the reviewer again.
    f.provider("question")?;
    install_runner_planner(&f)?;
    commit_decision(
        &f,
        "AGENTS.md",
        "The judge blocks on edge-case findings\n",
        "Block on edge cases",
    )?;
    f.add_answered("Answered work")?;
    f.add("Next approved work")?;
    f.add("Work after the question")?;
    // No draft exists when the first review starts, so it refuses this reply; the review of
    // the later draft, at the same commit, accepts it.
    reply(&f, review_with_decisions(vec![cleanup_revision(4)]))?;
    pending_review(&f)?;
    fs::write(file(&f, "hold-next-worker"), "")?;

    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("the first review reads the outside commit", || {
        Ok(file(&f, "queue-review-started").exists().then_some(()))
    })?;
    let prompt = fs::read_to_string(file(&f, "queue-review-prompt"))?;
    assert!(prompt.contains("Block on edge cases"), "{prompt}");
    fs::remove_file(file(&f, "hold-next-worker"))?;
    f.supervisor_stopped()?;
    assert_eq!(
        fs::read_to_string(file(&f, "queue-review-source"))?,
        f.git(&["rev-parse", "HEAD"])?,
        "the later tasks left the head where the review reads it"
    );
    add_draft(&f, "Later draft", "Make cleanup reliable")?;
    release_review(&f)?;
    support::eventually("both reviews end", || Ok(runner.0.try_wait()?))?;
    assert!(runner.0.wait()?.success());
    assert_eq!(
        fs::read_to_string(file(&f, "queue-review-calls"))?,
        "review\nreview\n"
    );
    assert_eq!(
        f.ok(&["show", "4"])?["revisions"][1]["preparation"]["decision"],
        "revise"
    );

    // No published answer judged the commit, so the next review is still given it.
    reply(&f, review_with_decisions(vec![]))?;
    f.ok(&["queue-review"])?;
    let prompt = fs::read_to_string(file(&f, "queue-review-prompt"))?;
    assert!(prompt.contains("Block on edge cases"), "{prompt}");
    f.no_scratch()
}
