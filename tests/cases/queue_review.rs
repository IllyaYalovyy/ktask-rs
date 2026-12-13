use super::*;
use ktask_rs_mk3::application::preferences::PlannerApproval;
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
if [ -f "$HOME/queue-review-next-reply" ]; then
    mv "$HOME/queue-review-next-reply" "$HOME/queue-review-reply"
fi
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

/// The project's own policy: the planner approves nothing, so its revisions wait.
fn reserve_approval(f: &Fixture) -> Result {
    let config = file(f, "config/ktask-dev");
    let service = Service::find(f.db()?, &f.root)?.unwrap();
    let before = service.preferences(&config)?;
    let mut reserved = before.clone();
    reserved.planner_approval = PlannerApproval::ReviewRequired;
    service.save_preferences(&config, &before, &reserved)?;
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

fn outcome(task: i64, revision: i64, decision: &str, reason: &str) -> Value {
    json!({"task_id": task, "revision": revision, "reason": reason,
        "action": {"decision": decision}})
}

fn kept(task: i64, revision: i64) -> Value {
    outcome(
        task,
        revision,
        "keep",
        "It is clear and verifiable as written.",
    )
}

/// Task #3 is returned to draft by its question while its ready revision is the newest,
/// and kept when it already is a draft.
fn recommendations(revision: i64) -> Value {
    let third = if revision == 1 {
        outcome(
            3,
            1,
            "return",
            "Only the owner can say which reports matter.",
        )
    } else {
        kept(3, revision)
    };
    json!({
        "summary": "Three changes would make this queue executable.",
        "findings": [
            {"task_ids":[1,4], "description":"Both tasks request the same CSV export. Their acceptance criteria also check the same schema columns.", "recommendation":"Keep the export in #1. Ask the owner whether #4 covers any distinct consumer before removing the duplicate."},
            {"task_ids":[3], "description":"Better reports is not measurable. The goal and its acceptance check leave the intended change open.", "recommendation":"Name one report behavior to change and specify an observable result the owner can verify."},
            {"task_ids":[1,2], "description":"The export depends on the later schema. Task #1 names task #2 as the source of its CSV columns.", "recommendation":"Define the schema before the export so the column names and order are known when work begins."}
        ],
        "questions": [{"task_id":3,"revision":revision,"concern":"Only the owner knows who reads the reports.","question":"Which report behavior should change?"}],
        "outcomes": [kept(1, 1), kept(2, 1), third, kept(4, 1)],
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

fn review_with(outcomes: Vec<Value>) -> Value {
    json!({
        "summary": "The tasks under review were read.",
        "findings": [],
        "questions": [],
        "proposed_order": null,
        "outcomes": outcomes,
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
    let mut proposal = review_with(vec![
        kept(1, 1),
        kept(3, 1),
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
    invalid["outcomes"][4] = cleanup_revision(5);
    invalid["outcomes"][4]["action"]["criteria"] = json!([]);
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

#[test]
fn show_refuses_an_unknown_stored_queue_review_decision() -> Result {
    let f = setup()?;
    add_draft(
        &f,
        "Review stored outcomes",
        "Read a saved planner decision",
    )?;
    database(&f)?.execute_batch(
        "PRAGMA ignore_check_constraints=ON;
         INSERT INTO draft_preparations(task_id,revision,decision,reason,planner)
         VALUES (1,1,'unknown','fixture outcome','fixture planner');",
    )?;

    let refused = f.process().args(["--json", "show", "1"]).output()?;
    assert_eq!(refused.status.code(), Some(4), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Unknown stored review outcome"));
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
fn queue_review_cli_leaves_revisions_to_an_owner_who_reserved_approval() -> Result {
    let f = setup()?;
    reserve_approval(&f)?;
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
    proposal["outcomes"].as_array_mut().unwrap().remove(1);
    proposal["outcomes"].as_array_mut().unwrap().push(json!({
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
        review["outcomes"][1],
        json!({
            "task_id": 2, "revision": 1, "decision": "merge", "merge_task_id": 1,
            "version": before["tasks"][1]["version"].as_i64().unwrap() + 1,
            "reason": "Task #1 already exports every report column.",
            "planner": "queue planner codex/queue-planner",
        })
    );
    assert_eq!(review["outcomes"][2]["decision"], "revise");
    assert_eq!(review["outcomes"][2]["revision"], 2);
    assert_eq!(review["outcomes"][3]["decision"], "propose_rejection");
    assert_eq!(
        review["outcomes"][3]["reason"],
        "README.md:1 already identifies the project."
    );
    assert_eq!(review["reviewed_queue"][2]["revision"], 1);
    assert_eq!(review["reviewed_queue"][2]["pending_revision"], 2);
    assert_draft_review_input(&f)?;

    let stored = database(&f)?
        .prepare(
            "SELECT decision FROM draft_preparations WHERE task_id IN (2,4,5) ORDER BY task_id",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(stored, ["merge", "revise", "propose_rejection"]);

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
    let merged = f.ok(&["show", "2"])?;
    assert_eq!(merged["revisions"][0]["preparation"]["decision"], "merge");
    assert_eq!(merged["revisions"][0]["preparation"]["merge_task_id"], 1);
    let rejection = f.ok(&["show", "5"])?;
    assert_eq!(rejection["state"], "needs_approval");
    assert_eq!(
        rejection["revisions"][0]["preparation"]["decision"],
        "propose_rejection"
    );

    assert_prepared_draft_is_editable_after_review_retry(&f, &before, &after, &review)?;
    f.ok(&["project-delete", "1", "--confirm", "project"])?;
    assert!(f.root.join("README.md").is_file());
    f.no_scratch()
}

fn assert_prepared_draft_is_editable_after_review_retry(
    f: &Fixture,
    before: &Value,
    after: &Value,
    review: &Value,
) -> Result {
    let revised = f.ok(&["show", "4"])?;
    let reviewed_version = review["reviewed_queue"][3]["version"].as_i64().unwrap();
    assert_eq!(
        review["reviewed_queue"][3]["version"],
        before["tasks"][3]["version"]
    );
    assert_eq!(revised["version"], reviewed_version + 1);
    let prepared = &review["outcomes"][2];
    assert_eq!(prepared["task_id"], 4);
    assert_eq!(prepared["version"], revised["version"]);
    assert_eq!(revised["state"], "needs_approval");
    assert_eq!(revised["revisions"][0]["lifecycle"], "retired");
    assert_eq!(revised["revisions"][1]["lifecycle"], "draft");
    assert_eq!(revised["revisions"][1]["preparation"]["decision"], "revise");
    assert_eq!(
        revised["revisions"][1]["actor"],
        "ai: queue planner codex/queue-planner"
    );
    assert_eq!(revised["definition"]["lenses"], json!(["concurrency"]));

    // The owner's next request keeps what it already decided and adds no revision.
    reply(
        f,
        review_with(vec![
            kept(1, 1),
            kept(2, 1),
            kept(3, 3),
            kept(4, 2),
            kept(5, 1),
        ]),
    )?;
    let retried = f.ok(&["queue-review"])?;
    let outcomes = retried["outcomes"].as_array().unwrap();
    assert_eq!(outcomes.len(), 5);
    assert_eq!(outcomes[3]["task_id"], 4);
    assert_eq!(outcomes[3]["version"], prepared["version"]);
    assert_eq!(&f.ok(&["list", "--scope", "queue"])?, after);
    assert_eq!(
        f.ok(&["show", "4"])?["revisions"][1]["preparation"]["decision"],
        "keep"
    );
    let prepared_version = prepared["version"].as_i64().unwrap();
    let version = prepared_version.to_string();
    let edit = [
        "edit",
        "4",
        "--if-version",
        &version,
        "--goal",
        "Remove scratch after cancellation",
    ];
    let edited = f.ok(&edit)?;
    assert_eq!(edited["version"], prepared_version + 1);
    let conflict = f.process().args(edit).output()?;
    assert_eq!(conflict.status.code(), Some(4), "{conflict:?}");
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("read it again before retrying"));
    Ok(())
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
    assert_eq!(review["outcomes"], Value::Null);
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
        review_with(vec![
            kept(1, 1),
            kept(2, 1),
            outcome(
                3,
                2,
                "propose_rejection",
                "The ready revision already asks for the same report changes.",
            ),
            kept(4, 1),
        ]),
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
        "outcomes": (1..=205).map(|task| kept(task, 1)).collect::<Vec<_>>(),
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
            let mut again = recommendations(1);
            again["outcomes"][3] = kept(4, 2);
            reply(&f, again)?;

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
                s.contains("Task #3 · Discussion") && s.contains("[Send]")
            })?;
            let thread = super::question_thread(&question);
            assert!(
                question.contains("planner (queue codex/queue-planner)")
                    || thread.contains("planner (queue codex/queue-planner)"),
                "{question}"
            );
            assert!(
                thread.contains("Which report behavior should change?"),
                "{question}"
            );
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
            reserve_approval(&f)?;
            reply(&f, draft_proposal())?;
            pending_review(&f)?;
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("project open", |s| s.contains("2 Queue"))?;
            press(&mut terminal, mouse, "2 Queue", "2")?;
            terminal.screen("queue open", |s| s.contains("Queue · 5 shown"))?;
            press(&mut terminal, mouse, "w Review queue", "w")?;
            let pending = terminal.screen("preparation pending", |s| {
                s.contains("Reviewing queue") && s.contains("Reviewing 5 tasks")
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
                s.contains("The tasks under review were read.") && s.contains("Merged into task #1")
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

/// A project whose instance observer runs as it does for a user. Tasks added before the
/// planner is installed are left reviewed, so a test chooses what is due.
fn observed(titles: &[&str]) -> Result<Fixture> {
    let f = Fixture::with_observer()?;
    for title in titles {
        f.add(title)?;
    }
    settled(&f)?;
    install_planner_beside_workers(&f)?;
    Ok(f)
}

fn database(f: &Fixture) -> Result<rusqlite::Connection> {
    Ok(rusqlite::Connection::open(file(
        f,
        "state/ktask-dev/ktask.sqlite3",
    ))?)
}

fn settled(f: &Fixture) -> Result {
    database(f)?.execute("UPDATE tasks SET planner_review=0", [])?;
    Ok(())
}

fn review_flag(f: &Fixture, task: i64) -> Result<i64> {
    Ok(database(f)?.query_row(
        "SELECT planner_review FROM tasks WHERE id=?1",
        [task],
        |row| row.get(0),
    )?)
}

fn install_planner_beside_workers(f: &Fixture) -> Result {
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

/// The task once the planner's outcome is recorded on this revision.
fn recorded(f: &Fixture, task: &str, revision: usize) -> Result<Value> {
    support::eventually("the planner records its outcome", || {
        let shown = f.ok(&["show", task])?;
        let outcome = &shown["revisions"][revision - 1]["preparation"];
        Ok((!outcome.is_null()).then(|| shown.clone()))
    })
}

fn review_started(f: &Fixture) -> Result {
    support::eventually("the background planner starts", || {
        Ok(file(f, "queue-review-started").exists().then_some(()))
    })
}

fn planner_calls(f: &Fixture) -> usize {
    fs::read_to_string(file(f, "queue-review-calls"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn event_messages(f: &Fixture) -> Result<String> {
    Ok(f.ok(&["events", "--limit", "1000"])?.to_string())
}

/// No review is running and none left its scratch behind.
fn finish_observed(f: &Fixture) -> Result {
    f.shutdown()?;
    f.no_scratch()
}

const PLANNER_ACTOR: &str = "ai: queue planner codex/queue-planner";

/// The prompt up to the line that names the snapshot under review.
fn criteria(instruction: &str) -> &str {
    instruction.rsplit_once("\nQueue snapshot ").unwrap().0
}

fn assert_activity(f: &Fixture, lines: &[&str]) -> Result {
    let activity = event_messages(f)?;
    for line in lines {
        assert!(activity.contains(line), "missing {line}: {activity}");
    }
    Ok(())
}

#[test]
fn planner_review_approves_an_added_draft_and_keeps_its_edit() -> Result {
    let f = observed(&[])?;
    reply(
        &f,
        review_with(vec![outcome(
            1,
            1,
            "approve",
            "One problem with a\nverifiable check.",
        )]),
    )?;
    add_draft(&f, "Fix cleanup", "Cancellation leaves temporary files")?;
    let approved = recorded(&f, "1", 1)?;
    assert_eq!(approved["state"], "pending");
    assert_eq!(
        approved["revisions"][0]["preparation"],
        json!({"decision": "approve", "merge_task_id": null,
            "reason": "One problem with a verifiable check.",
            "planner": "queue planner codex/queue-planner"})
    );
    let (instruction, input) = snapshot_prompt(&f)?;
    for criterion in [
        "1. Sound",
        "2. In scope",
        "3. One problem",
        "4. Not a duplicate",
        "5. Consistent with recorded decisions",
    ] {
        assert!(instruction.contains(criterion), "missing {criterion}");
    }
    assert_eq!(
        input["tasks"][0]["outcomes"],
        json!(["keep", "revise", "merge", "propose_rejection", "approve"])
    );

    // The owner's edit is reviewed under the same instructions.
    reply(&f, review_with(vec![kept(1, 2)]))?;
    f.ok(&[
        "edit",
        "1",
        "--goal",
        "Cancellation removes temporary files",
    ])?;
    let edited = recorded(&f, "1", 2)?;
    assert_eq!(edited["state"], "pending");
    assert_eq!(edited["revisions"][1]["preparation"]["decision"], "keep");
    assert_eq!(criteria(&snapshot_prompt(&f)?.0), criteria(&instruction));
    assert_eq!(task_discussion(&f, "1")?, json!([]));
    assert_activity(
        &f,
        &[
            "#1 revision 1 · Approved by AI planner · One problem with a verifiable check.",
            "#1 revision 2 · Kept as it is by AI planner",
        ],
    )?;
    assert_eq!(planner_calls(&f), 2);
    finish_observed(&f)
}

#[test]
fn planner_review_revises_a_task_or_returns_it_with_a_question_for_the_owner() -> Result {
    let f = observed(&[])?;
    let mut revision = cleanup_revision(1);
    revision["reason"] = json!("The goal named no observable result.");
    reply(&f, review_with(vec![revision]))?;
    add(
        &f,
        "Improve reports",
        "Improve reports",
        "Reports are better",
    )?;
    let revised = recorded(&f, "1", 2)?;
    assert_eq!(revised["state"], "pending");
    assert_eq!(revised["definition"]["title"], "Clean up cancelled work");
    assert_eq!(revised["revisions"][1]["lifecycle"], "ready");
    assert_eq!(revised["revisions"][1]["actor"], PLANNER_ACTOR);
    assert_eq!(revised["revisions"][1]["preparation"]["decision"], "revise");
    assert_eq!(task_discussion(&f, "1")?, json!([]));

    let mut question = review_with(vec![outcome(
        2,
        1,
        "return",
        "Only the owner can pick the audience.",
    )]);
    question["questions"] = json!([{"task_id": 2, "revision": 1,
        "concern": "Nothing recorded says who reads the export.",
        "question": "Who reads the export?"}]);
    reply(&f, question)?;
    add(
        &f,
        "Export report",
        "Export the report",
        "The export exists",
    )?;
    let returned = recorded(&f, "2", 2)?;
    assert_eq!(returned["state"], "needs_approval");
    assert_eq!(returned["revisions"][1]["lifecycle"], "draft");
    assert_eq!(returned["revisions"][1]["actor"], PLANNER_ACTOR);
    assert_eq!(
        returned["revisions"][1]["preparation"]["decision"],
        "return"
    );
    assert_eq!(f.question(2)?, "Who reads the export?");
    let topic = task_discussion(&f, "2")?;
    assert_eq!(topic.as_array().unwrap().len(), 1, "{topic}");
    assert_eq!(topic[0]["messages"][0]["role"], "planner");
    assert_eq!(topic[0]["messages"][0]["author_kind"], "ai");
    assert_activity(
        &f,
        &[
            "#1 revision 2 · Revised by AI planner · The goal named no observable result.",
            "#2 revision 2 · Returned to draft by AI planner · Only the owner can pick the audience.",
        ],
    )?;
    assert_eq!(planner_calls(&f), 2);
    finish_observed(&f)
}

#[test]
fn queue_review_cli_refuses_outcomes_the_task_or_policy_does_not_allow() -> Result {
    let f = setup()?;
    add(&f, "Ready work", "Do the work", "The work is done")?;
    add_draft(&f, "Draft work", "Do more work")?;
    let before = f.ok(&["list", "--scope", "queue"])?;
    let refused = |proposal: Value, reason: &str| -> Result {
        reply(&f, proposal)?;
        let output = f.process().arg("queue-review").output()?;
        assert_eq!(output.status.code(), Some(4), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
        assert_eq!(f.ok(&["list", "--scope", "queue"])?, before);
        Ok(())
    };
    refused(
        review_with(vec![kept(1, 1)]),
        "each task under review exactly one outcome",
    )?;
    refused(
        review_with(vec![outcome(1, 1, "approve", "Fine."), kept(2, 1)]),
        "cannot approve task #1 in its state",
    )?;
    refused(
        review_with(vec![outcome(1, 1, "return", "Doubtful."), kept(2, 1)]),
        "only with the question that needs the owner",
    )?;
    refused(
        review_with(vec![kept(1, 1), outcome(2, 1, "return", "Doubtful.")]),
        "cannot return task #2 in its state",
    )?;
    // A question returns ready work to draft, so calling that outcome "keep" is refused.
    let mut kept_with_question = review_with(vec![kept(1, 1), kept(2, 1)]);
    kept_with_question["questions"] = json!([{"task_id": 1, "revision": 1,
        "concern": "Nothing recorded says who reads it.",
        "question": "Who reads it?"}]);
    refused(
        kept_with_question,
        "returned to draft when it is ready and kept otherwise",
    )?;
    reserve_approval(&f)?;
    refused(
        review_with(vec![kept(1, 1), outcome(2, 1, "approve", "Fine.")]),
        "cannot approve task #2 in its state",
    )?;
    f.no_scratch()
}

#[test]
fn planner_review_covers_filed_findings_beside_the_next_task() -> Result {
    let f = observed(&["Work that yields findings", "Next approved work"])?;
    f.ok(&["init", "--check-before-task", "on"])?;
    fs::write(file(&f, "remediator-fixes"), "repaired start\n")?;
    fs::write(file(&f, "remediator-defers"), "")?;
    fs::write(file(&f, "final-judge-defers"), "")?;
    f.fail_reviews(1)?;
    reply(
        &f,
        review_with(vec![
            outcome(3, 1, "approve", "The finding is one verifiable problem."),
            json!({
                "task_id": 4, "revision": 1, "reason": "Task #2's export coverage includes it.",
                "action": {"decision": "merge", "merge_task_id": 2},
            }),
        ]),
    )?;
    pending_review(&f)?;
    fs::write(file(&f, "hold-next-worker"), "")?;

    let mut runner = Running(f.process().args(["run"]).spawn()?);
    review_started(&f)?;
    let (_, snapshot) = snapshot_prompt(&f)?;
    assert_eq!(snapshot["tasks"][0]["id"], 2);
    assert_eq!(snapshot["tasks"][0]["review_revision"], Value::Null);
    assert_eq!(snapshot["tasks"][1]["review_revision"], 1);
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
    assert_eq!(f.ok(&["show", "2"])?["state"], "running");
    assert!(f.root.join("next-task-uncommitted").is_file());
    assert_eq!(
        fs::read_to_string(file(&f, "queue-review-source"))?,
        f.git(&["rev-parse", "HEAD"])?
    );
    assert!(event_messages(&f)?.contains("Reviewing 2 tasks with the planning model."));
    let usage_before = f.ok(&["stats"])?["usage"].clone();
    release_review(&f)?;
    assert_eq!(recorded(&f, "3", 1)?["state"], "pending");
    let merged = recorded(&f, "4", 1)?;
    assert_eq!(merged["state"], "needs_approval");
    assert_eq!(merged["revisions"][0]["preparation"]["merge_task_id"], 2);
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
    f.ok(&["stop-after", "2"])?;
    fs::remove_file(file(&f, "hold-next-worker"))?;
    support::eventually("the running task finishes", || Ok(runner.0.try_wait()?))?;
    assert!(runner.0.wait()?.success());
    assert_eq!(f.ok(&["show", "2"])?["state"], "done");
    assert_eq!(planner_calls(&f), 1);
    finish_observed(&f)
}

#[test]
fn planner_approval_continues_a_queue_that_waits_on_the_draft() -> Result {
    let f = observed(&[])?;
    reply(
        &f,
        review_with(vec![outcome(1, 1, "approve", "The draft is sound.")]),
    )?;
    pending_review(&f)?;
    f.ok(&[
        "add",
        "--title",
        "Draft at the front",
        "--goal",
        "Create result.txt containing verified",
        "--criterion",
        "result.txt contains verified",
        "--approval",
        "draft",
    ])?;
    review_started(&f)?;
    f.bounded_output(f.process().arg("run"), "run that finds only a draft")?;
    assert_eq!(f.ok(&["show", "1"])?["state"], "needs_approval");
    release_review(&f)?;
    f.wait_task_state("done")?;
    f.supervisor_stopped()?;
    finish_observed(&f)
}

#[test]
#[ignore = "Flaky: Activity can be read before the planner refusal is logged; see #671"]
fn a_refused_review_is_not_repeated_until_the_owners_next_run() -> Result {
    let f = observed(&[])?;
    fs::write(file(&f, "refuse-queue-review"), "")?;
    add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
    support::eventually("the refusal is recorded", || {
        Ok((review_flag(&f, 1)? == 2).then_some(()))
    })?;
    assert!(event_messages(&f)?.contains("fixture planner refused"));
    let draft = f.ok(&["show", "1"])?;
    assert_eq!(draft["state"], "needs_approval");
    assert_eq!(draft["version"], 1);
    assert_eq!(draft["revisions"][0]["preparation"], Value::Null);
    assert_eq!(planner_calls(&f), 1);

    fs::remove_file(file(&f, "refuse-queue-review"))?;
    let mut revision = cleanup_revision(1);
    revision["reason"] = json!("The goal named no observable result.");
    reply(&f, review_with(vec![revision]))?;
    f.bounded_output(f.process().arg("run"), "run that retries the review")?;
    support::eventually("the retried review is recorded", || {
        Ok((review_flag(&f, 1)? == 0).then_some(()))
    })?;
    assert_eq!(planner_calls(&f), 2);
    f.supervisor_stopped()?;
    finish_observed(&f)
}

#[test]
fn a_task_edited_during_its_review_is_reviewed_again() -> Result {
    let f = observed(&[])?;
    reply(&f, review_with(vec![kept(1, 1)]))?;
    pending_review(&f)?;
    add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
    review_started(&f)?;
    f.ok(&["edit", "1", "--title", "Owner revised cleanup"])?;
    // The held turn answers for what it read; the next one reads the owner's edit.
    let held = fs::read(file(&f, "queue-review-reply"))?;
    reply(&f, review_with(vec![kept(1, 2)]))?;
    fs::rename(
        file(&f, "queue-review-reply"),
        file(&f, "queue-review-next-reply"),
    )?;
    fs::write(file(&f, "queue-review-reply"), held)?;
    release_review(&f)?;
    let shown = recorded(&f, "1", 2)?;
    assert_eq!(shown["revisions"][0]["preparation"], Value::Null);
    assert_eq!(shown["definition"]["title"], "Owner revised cleanup");
    assert!(event_messages(&f)?.contains("because the queue changed"));
    assert_eq!(planner_calls(&f), 2);
    finish_observed(&f)
}

#[test]
fn a_draft_moved_during_its_review_is_reviewed_again() -> Result {
    let f = observed(&["Existing ready task"])?;
    reply(&f, review_with(vec![kept(2, 1)]))?;
    pending_review(&f)?;
    add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
    review_started(&f)?;
    assert_eq!(snapshot_prompt(&f)?.1["tasks"][0]["id"], 1);

    f.ok(&["move", "2", "--before", "1"])?;
    release_review(&f)?;
    let shown = recorded(&f, "2", 1)?;
    assert_eq!(shown["revisions"][0]["preparation"]["decision"], "keep");
    assert_eq!(snapshot_prompt(&f)?.1["tasks"][0]["id"], 2);
    assert!(event_messages(&f)?.contains("because the queue changed"));
    assert_eq!(planner_calls(&f), 2);
    finish_observed(&f)
}

#[test]
fn shutdown_cancels_a_background_review_and_leaves_it_due() -> Result {
    let f = observed(&[])?;
    reply(&f, review_with(vec![kept(1, 1)]))?;
    pending_review(&f)?;
    add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
    review_started(&f)?;
    f.shutdown()?;
    release_review(&f)?;
    assert_eq!(review_flag(&f, 1)?, 1);
    let outcomes: i64 =
        database(&f)?.query_row("SELECT COUNT(*) FROM draft_preparations", [], |row| {
            row.get(0)
        })?;
    assert_eq!(outcomes, 0);
    f.no_scratch()
}

#[test]
fn queue_review_pty_shows_background_review_and_its_outcome() -> Result {
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let f = observed(&[])?;
            reply(
                &f,
                review_with(vec![outcome(
                    1,
                    1,
                    "approve",
                    "One problem with a verifiable check.",
                )]),
            )?;
            pending_review(&f)?;
            add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
            review_started(&f)?;
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("project open", |s| s.contains("2 Queue"))?;
            press(&mut terminal, mouse, "2 Queue", "2")?;
            let reviewing = terminal.screen("background review visible on Queue", |s| {
                s.contains("Queue · 1 shown") && s.contains("Reviewing 1 task")
            })?;
            support::record("BACKGROUND PLANNER REVIEW", mouse, &reviewing);
            release_review(&f)?;
            let approved = terminal.screen("approved draft is pending on Queue", |s| {
                s.contains("Queue · 1 shown")
                    && !s.contains("Reviewing 1 task")
                    && s.contains("#1   Pending")
            })?;
            support::record("PLANNER APPROVED DRAFT", mouse, &approved);
            press(&mut terminal, mouse, "Enter Details", "\r")?;
            let details = terminal.screen("outcome in task details", |s| {
                s.contains("Approved · queue planner codex/queue-planner")
            })?;
            support::record("TASK DETAILS PLANNER APPROVAL", mouse, &details);
            press(&mut terminal, mouse, "Close", "\x1b")?;
            terminal.screen("details closed", |s| !s.contains("[Close]"))?;
            press(&mut terminal, mouse, "1 Current", "1")?;
            let activity = terminal.screen("approval in Activity", |s| {
                // Activity wraps the event at 70 columns: "Approved by" / "AI planner".
                s.contains("Activity") && s.contains("Approved by") && s.contains("AI planner")
            })?;
            support::record("ACTIVITY PLANNER APPROVAL", mouse, &activity);
            terminal.send("q")?;
            terminal.finish()?;
            finish_observed(&f)?;
        }
    }
    Ok(())
}

#[test]
#[ignore = "Flaky: Queue Details can record before the discussion brief update; see #679"]
fn queue_review_pty_shows_a_ready_task_returned_to_draft_with_its_question() -> Result {
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let f = observed(&[])?;
            let mut returned = review_with(vec![outcome(
                1,
                1,
                "return",
                "Only the owner can pick the audience.",
            )]);
            returned["questions"] = json!([{"task_id": 1, "revision": 1,
                "concern": "Nothing recorded says who reads the export.",
                "question": "Who reads the export?"}]);
            reply(&f, returned)?;
            add(
                &f,
                "Export report",
                "Export the report",
                "The export exists",
            )?;
            recorded(&f, "1", 2)?;
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("project open", |s| s.contains("2 Queue"))?;
            press(&mut terminal, mouse, "2 Queue", "2")?;
            let queue = terminal.screen("returned task waits as a draft on Queue", |s| {
                s.contains("Queue · 1 shown")
                    && !s.contains("Reviewing 1 task")
                    && s.contains("#1   Draft")
            })?;
            support::record("PLANNER RETURNED TASK TO DRAFT", mouse, &queue);
            press(&mut terminal, mouse, "Enter Details", "\r")?;
            let outcome = "Returned to draft · queue planner codex/queue-planner";
            let mut details = terminal.screen("task details open", |s| {
                s.contains("Task details / attempts")
            })?;
            while !details.contains(outcome) {
                let above = details.clone();
                press(&mut terminal, mouse, "Down", "\x1b[6~")?;
                details = terminal.screen("details scroll to the outcome", |s| s != above)?;
            }
            support::record("TASK DETAILS PLANNER RETURN", mouse, &details);
            press(&mut terminal, mouse, "Close", "\x1b")?;
            terminal.screen("details closed", |s| !s.contains("[Close]"))?;
            press(&mut terminal, mouse, "1 Current", "1")?;
            let activity = terminal.screen("return in Activity", |s| {
                s.contains("Activity")
                    // Activity wraps the event at 70 columns: "Returned to" / "draft by …".
                    && s.contains("Returned to")
                    && s.contains("draft by AI planner")
                    && s.contains("Queue review complete")
            })?;
            support::record("ACTIVITY PLANNER RETURN", mouse, &activity);
            terminal.send("q")?;
            terminal.finish()?;
            finish_observed(&f)?;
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
    let mut proposal = review_with(vec![kept(1, 1)]);
    proposal["summary"] = json!("One commit reverses an earlier decision.");
    proposal["reversals"] = json!([{"commit": outside, "task": {
        "title": "AGENTS.md reverses the judge's rule on edge-case findings",
        "where": "AGENTS.md and docs/USECASES.md",
        "impact": "Tasks are blocked on what the rules drop.",
        "options": ["Restore the earlier rule", "Carry the new rule through"],
    }}]);
    reply(&f, proposal)?;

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

    // A reviewed commit is not reported again; the filed draft is reviewed like any task.
    reply(
        &f,
        review_with(vec![
            kept(1, 1),
            json!({
                "task_id": filed, "revision": 1, "reason": "AGENTS.md:1 already states the rule.",
                "action": {"decision": "propose_rejection"},
            }),
        ]),
    )?;
    let again = f.ok(&["queue-review"])?;
    assert!(again.get("reversals").is_none(), "{again}");
    let prompt = fs::read_to_string(file(&f, "queue-review-prompt"))?;
    assert!(!prompt.contains("Block on edge cases"), "{prompt}");
    Ok(())
}

#[test]
fn a_refused_planner_review_leaves_outside_commits_unread() -> Result {
    let f = observed(&[])?;
    commit_decision(
        &f,
        "AGENTS.md",
        "The judge blocks on edge-case findings\n",
        "Block on edge cases",
    )?;
    fs::write(file(&f, "refuse-queue-review"), "")?;
    add_draft(&f, "Draft cleanup", "Make cleanup reliable")?;
    support::eventually("the refusal is recorded", || {
        Ok((review_flag(&f, 1)? == 2).then_some(()))
    })?;
    let prompt = fs::read_to_string(file(&f, "queue-review-prompt"))?;
    assert!(prompt.contains("Block on edge cases"), "{prompt}");

    // No published answer judged the commit, so the next review is still given it.
    fs::remove_file(file(&f, "refuse-queue-review"))?;
    reply(&f, review_with(vec![kept(1, 1)]))?;
    f.ok(&["queue-review"])?;
    let prompt = fs::read_to_string(file(&f, "queue-review-prompt"))?;
    assert!(prompt.contains("Block on edge cases"), "{prompt}");
    finish_observed(&f)
}
