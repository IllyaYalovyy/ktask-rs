//! The planner checks a task against earlier decisions before it runs: an intended change of
//! direction gains a criterion to carry it through, a mistake is revised away, only what
//! cannot be told is asked, and an unrelated task passes unnoticed.
use super::*;
use serde_json::{Value, json};

/// What the planner answers to every check from now on.
fn planner_says(f: &Fixture, decision: Value) -> Result {
    let message = json!({"decision": decision}).to_string();
    let event = json!({"type":"item.completed","item":{"type":"agent_message","text":message}});
    Ok(fs::write(
        f.scratch.path().join("reversal-reply"),
        format!("{event}\n"),
    )?)
}

fn checks(f: &Fixture) -> usize {
    fs::read_to_string(f.scratch.path().join("reversal-checks"))
        .map_or(0, |calls| calls.lines().count())
}

fn checking() -> Result<Fixture> {
    let f = Fixture::new()?;
    f.planner()?;
    Ok(f)
}

/// The revision a task runs, or would run.
fn newest(task: &Value) -> &Value {
    task["revisions"]
        .as_array()
        .and_then(|revisions| revisions.last())
        .expect("a revision")
}

fn reversal_events(f: &Fixture) -> Result<i64> {
    Ok(f.db()?.connection().query_row(
        "SELECT count(*) FROM events WHERE kind LIKE 'reversal.%'",
        [],
        |row| row.get(0),
    )?)
}

fn mistake() -> Value {
    json!({
        "verdict": "mistake",
        "evidence": "README.md still promises the initial text and nothing asks to drop it.",
        "title": "Write the result",
        "goal": "Create result.txt containing verified",
        "criteria": ["result.txt contains verified"],
    })
}

fn add_reversing(f: &Fixture) -> Result<Value> {
    f.ok(&[
        "add",
        "--title",
        "Write the result",
        "--goal",
        "Create result.txt containing verified and delete the README",
        "--criterion",
        "result.txt contains verified",
    ])
}

#[test]
fn an_unrelated_task_passes_with_no_note_and_is_not_checked_again() -> Result {
    let f = checking()?;
    f.add("Add the export")?;
    assert_eq!(checks(&f), 1, "checked when added");
    let prompt = fs::read_to_string(f.scratch.path().join("prompt-reversal"))?;
    for material in [
        "Task #1: Add the export",
        "Recent commits:",
        "baseline",
        "Done work, newest first:",
        "Active knowledge entries:",
        "The task's discussion:",
        "AGENTS.md and docs/USECASES.md",
    ] {
        assert!(prompt.contains(material), "{material}: {prompt}");
    }
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["version"], 1, "{task}");
    assert_eq!(task["revisions"].as_array().unwrap().len(), 1, "{task}");
    assert!(newest(&task).get("reversal").is_none(), "{task}");
    assert_eq!(task["discussion_messages"], 0);
    assert_eq!(reversal_events(&f)?, 0);

    f.ok(&["run"])?;
    f.wait_task_state("done")?;
    assert_eq!(checks(&f), 1, "an unchanged task is checked once");

    // A bug fix on top of done work is given that work and passes the same way.
    f.add("Fix the export")?;
    let prompt = fs::read_to_string(f.scratch.path().join("prompt-reversal"))?;
    assert!(prompt.contains("#1 Add the export · commit "), "{prompt}");
    assert!(
        prompt.contains("  - result.txt contains verified"),
        "{prompt}"
    );
    assert_eq!(reversal_events(&f)?, 0);
    Ok(())
}

#[test]
fn an_intended_reversal_gains_the_propagation_criterion_and_runs() -> Result {
    let f = checking()?;
    let entry = super::knowledge::propose(&f, "file", "README.md", "Keep the initial text")?;
    super::knowledge::approve(&f, &entry)?;
    // The worker reports the added criterion too.
    let codex = f.scratch.path().join("bin/codex");
    let script = fs::read_to_string(&codex)?;
    let first = r#"{\"ordinal\":1,\"passed\":true,\"evidence\":\"Inspected result.txt\"}"#;
    assert!(script.contains(first));
    let both = format!(r#"{first},{{\"ordinal\":2,\"passed\":true,\"evidence\":\"Updated\"}}"#);
    support::write_executable(&codex, script.replace(first, &both))?;
    planner_says(
        &f,
        json!({
            "verdict": "intended",
            "evidence": "The goal says the initial text is to change.",
            "documents": ["README.md"],
            "knowledge": [entry],
            "code": ["src/export.rs"],
        }),
    )?;

    let added = f.ok(&[
        "add",
        "--title",
        "Replace the text",
        "--goal",
        "Create result.txt containing verified instead of the initial text",
        "--criterion",
        "result.txt contains verified",
    ])?;
    assert_eq!(added["reversals"][0]["verdict"], "intended", "{added}");
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["state"], "pending", "{task}");
    let revision = newest(&task);
    assert_eq!(revision["number"], 2, "{task}");
    assert_eq!(revision["actor"], "ai: planner codex/planning");
    assert_eq!(
        revision["reversal"],
        json!({
            "verdict": "intended",
            "evidence": "The goal says the initial text is to change.",
            "planner": "planner codex/planning",
        })
    );
    let criterion = task["definition"]["criteria"][1].as_str().unwrap();
    for named in [
        "Carry this change of direction through",
        "Documents: README.md.",
        "Code: src/export.rs.",
        &entry,
    ] {
        assert!(criterion.contains(named), "{named}: {criterion}");
    }
    assert_eq!(
        f.ok(&["knowledge", "get", &entry])?["status"],
        "active",
        "the old behaviour stands until the change is accepted"
    );

    f.ok(&["run"])?;
    f.wait_task_state("done")?;
    assert_eq!(checks(&f), 1, "the planner's own revision is not rechecked");
    let worker = fs::read_to_string(f.scratch.path().join("prompt-execution"))?;
    assert!(
        worker.contains("Carry this change of direction through"),
        "{worker}"
    );
    let (status, reason): (String, String) = f.db()?.connection().query_row(
        "SELECT status, reason FROM knowledge_entries WHERE id=?1",
        [&entry],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(
        (status.as_str(), reason.as_str()),
        ("archived", "Task #1 changed this direction on purpose")
    );
    Ok(())
}

#[test]
fn a_mistaken_reversal_is_revised_and_the_task_runs() -> Result {
    let f = checking()?;
    planner_says(&f, mistake())?;
    let added = add_reversing(&f)?;
    assert_eq!(added["reversals"][0]["verdict"], "mistake", "{added}");

    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["state"], "pending", "{task}");
    assert_eq!(
        task["definition"]["goal"],
        "Create result.txt containing verified"
    );
    let revision = newest(&task);
    assert_eq!(revision["reversal"]["verdict"], "mistake", "{task}");
    assert!(
        revision["reversal"]["evidence"]
            .as_str()
            .unwrap()
            .starts_with("README.md still promises"),
        "{task}"
    );
    assert_eq!(task["discussion_messages"], 0, "nothing asks the owner");

    f.ok(&["run"])?;
    f.wait_task_state("done")?;
    assert_eq!(checks(&f), 1);
    Ok(())
}

#[test]
fn only_an_undecidable_conflict_asks_and_the_reply_is_all_it_takes() -> Result {
    let f = checking()?;
    let undecidable = json!({
        "verdict": "undecidable",
        "evidence": "README.md and the goal disagree and no commit or message says which holds.",
        "concern": "The task drops the initial text that the README promises.",
        "question": "Should the initial text go?",
    });
    planner_says(&f, undecidable.clone())?;
    add_reversing(&f)?;
    planner_says(&f, json!({"verdict": "clear"}))?;
    f.add("Unrelated work")?;

    assert_eq!(f.question(1)?, "Should the initial text go?");
    let topic = f.question_topic(1)?;
    assert_eq!(topic["messages"].as_array().unwrap().len(), 1, "{topic}");
    assert!(
        topic["messages"][0]
            .to_string()
            .contains("planner codex/planning"),
        "{topic}"
    );
    let asked = f.ok(&["show", "1"])?;
    assert_eq!(newest(&asked)["reversal"]["verdict"], "undecidable");

    // The queue goes on past the question.
    f.ok(&["run"])?;
    f.wait_task_state_of(2, "done")?;
    f.question(1)?;

    // The reply is checked, and a planner that still cannot tell does not ask again.
    planner_says(&f, undecidable)?;
    let before = checks(&f);
    f.reply(1, "Keep it, only add the result")?;
    let done = f.wait_task_state("done")?;
    assert_eq!(checks(&f), before + 1, "{done}");
    assert!(done["escalation"].is_null(), "{done}");
    assert!(
        newest(&done)["reversal"]["evidence"]
            .as_str()
            .unwrap()
            .starts_with("Still unclear after your reply"),
        "{done}"
    );
    Ok(())
}

#[test]
fn an_unchecked_task_is_checked_before_its_baseline() -> Result {
    let f = Fixture::new()?;
    add_reversing(&f)?;
    assert_eq!(checks(&f), 0, "no planning model yet");
    f.planner()?;
    planner_says(&f, mistake())?;

    f.ok(&["run"])?;
    let done = f.wait_task_state("done")?;
    assert_eq!(checks(&f), 1);
    assert_eq!(done["attempts"].as_array().unwrap().len(), 1, "{done}");
    assert_eq!(done["attempts"][0]["revision"], 2, "{done}");
    assert_eq!(newest(&done)["reversal"]["verdict"], "mistake", "{done}");
    Ok(())
}

#[test]
fn a_planner_that_cannot_answer_holds_no_work() -> Result {
    let f = checking()?;
    planner_says(&f, json!({"verdict": "no such verdict"}))?;
    f.add("Add the export")?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["state"], "pending", "{task}");
    assert_eq!(
        newest(&task)["reversal"]["verdict"],
        "unavailable",
        "{task}"
    );

    f.ok(&["run"])?;
    f.wait_task_state("done")?;
    assert_eq!(checks(&f), 2, "the start tries once more");
    assert_eq!(reversal_events(&f)?, 1, "and says so once");
    Ok(())
}

#[test]
fn an_edit_is_checked_when_it_changes_what_the_task_asks() -> Result {
    let f = checking()?;
    f.add("Add the export")?;
    f.ok(&["edit", "1", "--model", "execution=codex/execution"])?;
    assert_eq!(checks(&f), 1, "the same text keeps its verdict");
    planner_says(&f, mistake())?;
    f.ok(&[
        "edit",
        "1",
        "--goal",
        "Create result.txt containing verified and delete the README",
    ])?;
    assert_eq!(checks(&f), 2);
    let task = f.ok(&["show", "1"])?;
    assert_eq!(
        task["definition"]["goal"],
        "Create result.txt containing verified"
    );
    Ok(())
}

#[test]
fn every_task_of_a_breakdown_is_checked() -> Result {
    let f = checking()?;
    f.add("Add the export")?;
    let proposal = json!({"tasks":[
        {"title":"Write the export","goal":"Write it","criteria":["It is written"]},
        {"title":"Verify the export","goal":"Verify it","criteria":["It is verified"]}
    ],"reason":"Two verifiable steps."});
    let events = json!({"type":"item.completed","item":{"type":"agent_message","text":proposal.to_string()}});
    support::write_planner(
        &f.scratch.path().join("bin/codex"),
        format!(
            "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' '{events}' '{{\"type\":\"turn.completed\",\"usage\":{{}}}}'\n"
        ),
    )?;
    f.ok(&["breakdown", "1", "--apply"])?;
    assert_eq!(checks(&f), 3, "the parent and both of its parts");
    let titles = fs::read_to_string(f.scratch.path().join("prompt-reversal"))?;
    assert!(titles.contains(": Verify the export"), "{titles}");
    Ok(())
}

#[test]
fn task_details_show_the_decision_and_its_evidence() -> Result {
    let f = checking()?;
    planner_says(&f, mistake())?;
    add_reversing(&f)?;
    for (cols, rows) in [(70, 22), (120, 30)] {
        for mouse in [false, true] {
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            t.screen("project open", |s| s.contains("2 Queue"))?;
            press(&mut t, mouse, "2 Queue", "2")?;
            t.screen("queue open", |s| s.contains("Queue · 1 shown"))?;
            press(&mut t, mouse, "Enter Details", "\r")?;
            let details = t.screen("the planner's decision", |s| {
                s.contains("Reversal by mistake, revised · planner codex/planning")
                    && s.contains("Evidence: README.md still promises")
            })?;
            support::record("REVERSAL DECISION DETAILS", mouse, &details);
            press(&mut t, mouse, "Close", "\x1b")?;
            t.screen("details closed", |s| !s.contains("Evidence:"))?;
            t.send("q\r")?;
            t.finish()?;
        }
    }
    Ok(())
}
