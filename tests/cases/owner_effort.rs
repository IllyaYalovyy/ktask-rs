//! Owner interventions and owner wait time, as `show` and `stats` report them after the
//! owner acts through the real CLI and TUI.
use super::*;

const PAUSE: Duration = Duration::from_millis(120);

/// Actions the owner took on task `id`, oldest first.
fn actions(f: &Fixture, id: i64) -> Result<Vec<String>> {
    let db = f.db()?;
    let mut query = db.connection().prepare(
        "SELECT action FROM owner_interventions WHERE task_id=?1 AND actor='owner' ORDER BY id",
    )?;
    let rows = query.query_map([id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn owner_wait(value: &Value) -> i64 {
    value["owner_wait_ms"].as_i64().expect("owner wait")
}

/// Task `id` after its owner wait stopped advancing.
fn settled(f: &Fixture, id: &str) -> Result<Value> {
    let first = f.ok(&["show", id])?;
    thread::sleep(PAUSE);
    let second = f.ok(&["show", id])?;
    assert_eq!(owner_wait(&first), owner_wait(&second), "{second}");
    Ok(second)
}

/// Task `id` while its owner wait is still advancing.
fn waiting(f: &Fixture, id: &str) -> Result<Value> {
    let first = f.ok(&["show", id])?;
    thread::sleep(PAUSE);
    let second = f.ok(&["show", id])?;
    assert!(owner_wait(&second) > owner_wait(&first), "{second}");
    Ok(second)
}

#[test]
fn cli_actions_are_counted_for_the_owner_only_and_a_question_wait_ends_with_the_answer() -> Result {
    let f = Fixture::new()?;
    f.provider("question")?;
    f.add("Question")?;
    let new = settled(&f, "1")?;
    assert_eq!(new["interventions"], 0, "{new}");
    assert_eq!(owner_wait(&new), 0);

    f.ok(&["run"])?;
    f.state("waiting")?;
    let asked = waiting(&f, "1")?;
    assert_eq!(asked["interventions"], 1, "{asked}");
    assert!(owner_wait(&asked["attempts"][0]) > 0, "{asked}");

    // An AI actor's action is no intervention; the owner's, which answers nothing, is one
    // and leaves the work waiting.
    f.ok(&[
        "--actor-kind",
        "ai",
        "--actor",
        "assistant",
        "stop-after",
        "1",
    ])?;
    f.ok(&["stop-after", "1", "--clear"])?;
    let still = waiting(&f, "1")?;
    assert_eq!(still["interventions"], 2, "{still}");
    assert_eq!(still["attempts"][0]["interventions"], 1, "{still}");

    f.ok(&["answer", "1", "--text", "Human answer: verified"])?;
    let answered = f.wait_task_state("done")?;
    let after = settled(&f, "1")?;
    assert_eq!(
        actions(&f, 1)?,
        ["run", "stop_after", "answer"],
        "{answered}"
    );
    assert_eq!(after["interventions"], 3);
    assert!(owner_wait(&after) >= owner_wait(&still), "{after}");
    // The wait is not the attempt's active time.
    assert_eq!(owner_wait(&after["attempts"][0]), owner_wait(&after));

    let stats = f.ok(&["stats"])?;
    assert_eq!(stats["interventions"], 3, "{stats}");
    assert_eq!(owner_wait(&stats), owner_wait(&after), "{stats}");
    let delivered = &stats["owner_effort_per_delivered_task"];
    assert_eq!(delivered["tasks"], 1, "{stats}");
    assert_eq!(delivered["interventions"], 3.0, "{stats}");
    assert_eq!(owner_wait(delivered), owner_wait(&after), "{stats}");
    Ok(())
}

#[test]
fn every_cli_task_command_is_one_intervention_and_an_ai_actor_adds_none() -> Result {
    let f = Fixture::new()?;
    f.add("First")?;
    f.add("Second")?;
    let commands: [&[&str]; 8] = [
        &["edit", "2", "--title", "Draft title", "--approval", "draft"],
        &["reject", "2", "--reason", "Not this wording"],
        &["edit", "2", "--title", "Next title", "--approval", "draft"],
        &["approve", "2"],
        &["move", "2", "--before", "1"],
        &["discussion", "2", "topic", "Note", "Seen"],
        &["done", "2", "--reason", "By hand"],
        &["copy", "2"],
    ];
    for command in commands {
        f.ok(command)?;
    }
    assert_eq!(
        actions(&f, 2)?,
        [
            "edit",
            "reject",
            "edit",
            "approve",
            "move",
            "reply",
            "mark_done",
            "copy"
        ]
    );
    f.ok(&["cancel", "1"])?;
    assert_eq!(actions(&f, 1)?, ["cancel"]);

    let ai = ["--actor-kind", "ai", "--actor", "planner"];
    let ai_commands: [&[&str]; 3] = [
        &["edit", "3", "--title", "AI wording", "--approval", "draft"],
        &["approve", "3"],
        &["done", "3"],
    ];
    for command in ai_commands {
        f.ok(&[&ai, command].concat())?;
    }
    assert_eq!(f.ok(&["show", "3"])?["interventions"], 0);
    assert_eq!(f.ok(&["stats"])?["interventions"], 9);
    Ok(())
}

#[test]
fn automatic_recovery_is_no_owner_wait_and_a_stopped_failure_waits_for_retry() -> Result {
    let recovered = Fixture::new()?;
    recovered.provider("fail-first-attempt")?;
    recovered.add("Recovers by itself")?;
    recovered.ok(&["run"])?;
    let task = recovered.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert!(task["attempts"].as_array().unwrap().len() > 1, "{task}");
    assert_eq!(owner_wait(&task), 0, "{task}");
    assert_eq!(actions(&recovered, 1)?, ["run"]);

    let f = Fixture::new()?;
    f.provider("fail")?;
    f.add("Always fails")?;
    f.process().arg("run").output()?;
    f.state("failed")?;
    let failed = waiting(&f, "1")?;
    let last = failed["attempts"].as_array().unwrap().last().unwrap();
    assert!(owner_wait(last) > 0, "{failed}");

    f.provider("normal")?;
    f.ok(&["retry"])?;
    let done = settled(&f, "1")?;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert!(owner_wait(&done) >= owner_wait(&failed), "{done}");
    assert_eq!(actions(&f, 1)?, ["run", "retry"]);
    Ok(())
}

#[test]
fn a_provider_limit_wait_is_not_an_owner_wait_until_the_owner_pauses_it() -> Result {
    let f = Fixture::new()?;
    f.provider("rate")?;
    f.add("Limited")?;
    let run = f.limit_wait()?;
    let limited = settled(&f, "1")?;
    assert_eq!(limited["attempts"][0]["wait_reason"], "rate_limit");
    assert_eq!(owner_wait(&limited), 0, "{limited}");

    f.pause_runner(run)?;
    let paused = waiting(&f, "1")?;
    assert_eq!(actions(&f, 1)?, ["run", "pause"]);
    assert!(
        paused["attempts"][0]["waiting_ms"].as_i64().unwrap() > owner_wait(&paused),
        "{paused}"
    );

    f.ok(&["stop", "1"])?;
    let stopped = settled(&f, "1")?;
    assert_eq!(stopped["state"], "pending", "{stopped}");
    assert_eq!(actions(&f, 1)?, ["run", "pause", "stop"]);
    Ok(())
}

#[test]
fn a_queue_stopped_at_a_draft_waits_for_the_approval() -> Result {
    let f = Fixture::new()?;
    f.add("First")?;
    f.add("Draft next")?;
    f.ok(&[
        "edit",
        "2",
        "--title",
        "Needs approval",
        "--approval",
        "draft",
    ])?;
    assert_eq!(owner_wait(&settled(&f, "2")?), 0, "not reached yet");

    f.ok(&["run"])?;
    waiting(&f, "2")?;
    f.ok(&[
        "--actor-kind",
        "ai",
        "--actor",
        "assistant",
        "stop-after",
        "2",
    ])?;
    waiting(&f, "2")?;
    f.ok(&["reject", "2", "--reason", "Keep the first wording"])?;
    let decided = settled(&f, "2")?;
    assert!(owner_wait(&decided) > 0, "{decided}");
    assert_eq!(decided["interventions"], 2, "edit and reject: {decided}");
    Ok(())
}

#[test]
fn tui_actions_are_counted_by_keyboard_and_mouse() -> Result {
    let f = Fixture::new()?;
    f.provider("question")?;
    f.add("Ask owner")?;
    f.ok(&["run"])?;
    f.state("waiting")?;
    let asked = f.scratch.snapshot()?;
    for mouse in [false, true] {
        asked.restore()?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 100, 30)?;
        t.screen("question", |s| s.contains("[r Answer]"))?;
        press(&mut t, mouse, "r Answer", "r")?;
        t.screen("answer form", |s| s.contains("Answer AI question"))?;
        t.send("Human answer: verified")?;
        t.screen("answer typed", |s| s.contains("Human answer: verified"))?;
        press(&mut t, mouse, "Apply", "\r")?;
        t.screen("answered and finished", |s| {
            support::finished(s) && s.contains("No current task")
        })?;
        t.send("q")?;
        t.finish()?;
        let done = f.wait_task_state("done")?;
        assert_eq!(actions(&f, 1)?, ["run", "answer"], "mouse={mouse}");
        assert_eq!(done["interventions"], 2, "{done}");
        assert!(owner_wait(&done["attempts"][0]) > 0, "{done}");
    }

    for mouse in [false, true] {
        asked.restore()?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 100, 30)?;
        t.screen("question", |s| s.contains("[r Answer]"))?;
        press(&mut t, mouse, "s Stop", "s")?;
        t.screen("stop form", |s| s.contains("Stop #1 Ask owner"))?;
        press(&mut t, mouse, "Apply", "\r")?;
        t.screen("stopped", |s| {
            s.contains(" : ○ #1 ") && s.contains("[r Run]")
        })?;
        f.provider("normal")?;
        press(&mut t, mouse, "r Run", "r")?;
        t.screen("finished", |s| {
            support::finished(s) && s.contains("No current task")
        })?;
        t.send("q")?;
        t.finish()?;
        f.wait_task_state("done")?;
        assert_eq!(actions(&f, 1)?, ["run", "stop", "run"], "mouse={mouse}");
        f.provider("question")?;
    }
    Ok(())
}

#[test]
fn tui_restart_is_one_intervention_and_so_is_approval_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let f = Fixture::new()?;
        f.provider("question")?;
        f.add("Ask owner")?;
        f.ok(&["run"])?;
        f.state("waiting")?;
        f.provider("normal")?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 100, 30)?;
        t.screen("question", |s| s.contains("[r Answer]"))?;
        press(&mut t, mouse, "T Restart", "T")?;
        t.screen("restart form", |s| s.contains("Restart #1 Ask owner"))?;
        press(&mut t, mouse, "Apply", "\r")?;
        t.screen("restarted and finished", |s| {
            support::finished(s) && s.contains("No current task")
        })?;
        t.send("q")?;
        t.finish()?;
        f.wait_task_state("done")?;
        assert_eq!(actions(&f, 1)?, ["run", "restart"], "mouse={mouse}");

        f.add("Approve me")?;
        f.ok(&[
            "edit",
            "2",
            "--title",
            "Draft wording",
            "--approval",
            "draft",
        ])?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 100, 30)?;
        t.screen("draft", |s| s.contains(" : ! #2 "))?;
        press(&mut t, mouse, "v Approve", "v")?;
        t.screen("approved", |s| s.contains(" : ○ #2 "))?;
        t.send("q")?;
        t.finish()?;
        assert_eq!(actions(&f, 2)?, ["edit", "approve"], "mouse={mouse}");
    }
    Ok(())
}

#[test]
fn dependency_decisions_are_interventions_and_declining_ends_the_prerequisite_wait() -> Result {
    let f = Fixture::new()?;
    f.provider("dependency-request")?;
    f.add("Needs a tool")?;
    f.ok(&[
        "require",
        "1",
        "--kind",
        "executable",
        "--item",
        "/bin/sh",
        "--scope",
        "project",
        "--stage",
        "baseline",
        "--reproduction",
        "The task needs a shell",
    ])?;
    f.ok(&["run"])?;
    let blocked = waiting(&f, "1")?;
    assert_eq!(blocked["state"], "needs_dependency", "{blocked}");
    let unmet = blocked["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dependency| dependency["state"] == "waiting")
        .expect("unmet prerequisite")["id"]
        .to_string();

    f.ok(&["dependency-recheck", "1"])?;
    f.guardian_finished()?;
    let rechecked = waiting(&f, "1")?;
    assert!(owner_wait(&rechecked) > owner_wait(&blocked), "{rechecked}");

    f.provider("normal")?;
    f.ok(&[
        "dependency-decline",
        "1",
        "--requirement",
        &unmet,
        "--reason",
        "It will not be provided",
    ])?;
    support::eventually("declined prerequisite finishes", || {
        Ok((f.ok(&["show", "1"])?["status"] == "succeeded").then_some(()))
    })?;
    f.guardian_finished()?;
    let done = settled(&f, "1")?;
    assert_eq!(
        actions(&f, 1)?,
        ["require", "run", "recheck", "decline_dependency"],
        "{done}"
    );
    assert!(owner_wait(&done) >= owner_wait(&rechecked), "{done}");
    Ok(())
}
