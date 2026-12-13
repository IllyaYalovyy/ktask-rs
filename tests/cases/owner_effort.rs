//! Owner interventions and owner wait time, as `show` and `stats` report them after the
//! owner acts through the real CLI and TUI.
use super::*;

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

/// Open owner waits of task `id`: the wait advances while one is open and is fixed once none is.
fn open_waits(f: &Fixture, id: &str) -> Result<i64> {
    Ok(f.db()?.connection().query_row(
        "SELECT count(*) FROM owner_waits WHERE task_id=?1 AND ended_at_ms IS NULL",
        [id.parse::<i64>()?],
        |row| row.get(0),
    )?)
}

/// Task `id` after its owner wait ended: no wait is open, so the value cannot advance.
fn settled(f: &Fixture, id: &str) -> Result<Value> {
    assert_eq!(open_waits(f, id)?, 0, "an owner wait is still open");
    f.ok(&["show", id])
}

/// Task `id` while its owner wait is open and advancing. The wait is dated back by a known
/// time, so that the value the report shows no longer depends on how long the test took.
fn waiting(f: &Fixture, id: &str) -> Result<Value> {
    let waiting = open_waits(f, id)?;
    assert_eq!(waiting, 1, "the owner wait is not open");
    f.db()?.connection().execute(
        "UPDATE owner_waits SET started_at_ms=started_at_ms-?2 WHERE task_id=?1 AND ended_at_ms IS NULL",
        [id.parse::<i64>()?, BACKDATED_MS],
    )?;
    let shown = f.ok(&["show", id])?;
    assert!(owner_wait(&shown) >= BACKDATED_MS, "{shown}");
    Ok(shown)
}

/// How far `waiting` dates an open wait back.
const BACKDATED_MS: i64 = 10_000;

#[test]
fn cli_actions_are_counted_for_the_owner_only_and_a_question_wait_ends_with_the_reply() -> Result {
    let f = Fixture::new()?;
    f.provider("question")?;
    f.add("Question")?;
    let new = settled(&f, "1")?;
    assert_eq!(new["interventions"], 0, "{new}");
    assert_eq!(owner_wait(&new), 0);

    f.ok(&["run"])?;
    f.question(1)?;
    let asked = waiting(&f, "1")?;
    assert_eq!(asked["interventions"], 1, "{asked}");
    assert!(owner_wait(&asked["attempts"][0]) > 0, "{asked}");

    // An AI actor's action is no intervention; the owner's, which answers nothing, is one
    // and leaves the question waiting.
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

    f.reply(1, "Human answer: verified")?;
    let answered = f.wait_task_state("done")?;
    let after = settled(&f, "1")?;
    assert_eq!(
        actions(&f, 1)?,
        ["run", "stop_after", "reply"],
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
    assert_eq!(open_waits(&f, "1")?, 1);
    let paused = f.ok(&["show", "1"])?;
    assert_eq!(actions(&f, 1)?, ["run", "pause"]);
    // The provider wait began before the owner's.
    assert!(
        paused["attempts"][0]["waiting_ms"].as_i64().unwrap() >= owner_wait(&paused),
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
    f.planner()?;
    f.ok(&["run"])?;
    f.question(1)?;
    let asked = f.scratch.snapshot()?;
    for mouse in [false, true] {
        asked.restore()?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 100, 30)?;
        t.screen("question", |s| s.contains("[w Reply]"))?;
        press(&mut t, mouse, "w Reply", "w")?;
        t.screen("reply form", |s| s.contains("[Send]"))?;
        // The planner answers the reply in the background; held until Close is clicked, it
        // cannot move the dialog's buttons between the frame that finds Close and the click.
        let hold = f.scratch.path().join("hold-planner");
        std::fs::write(&hold, "")?;
        t.send("Human answer: verified")?;
        t.screen("reply typed", |s| s.contains("Human answer: verified"))?;
        press(&mut t, mouse, "Send", "\x13")?;
        t.screen("replied", |s| {
            s.contains("· owner ·") && s.contains("Human answer: verified")
        })?;
        press(&mut t, mouse, "Close", "\x1b")?;
        std::fs::remove_file(hold)?;
        t.screen("replied and finished", |s| {
            support::finished(s) && s.contains("No current task")
        })?;
        t.send("q")?;
        t.finish()?;
        let done = f.wait_task_state("done")?;
        assert_eq!(actions(&f, 1)?, ["run", "reply"], "mouse={mouse}");
        assert_eq!(done["interventions"], 2, "{done}");
        assert!(owner_wait(&done["attempts"][0]) > 0, "{done}");
    }

    for mouse in [false, true] {
        asked.restore()?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 100, 30)?;
        t.screen("question", |s| s.contains("[w Reply]"))?;
        press(&mut t, mouse, "D Mark done", "D")?;
        t.screen("mark done form", |s| s.contains("Mark done #1 Ask owner"))?;
        press(&mut t, mouse, "Apply", "\r")?;
        t.screen("done by hand", |s| s.contains("Queue complete."))?;
        t.send("q")?;
        t.finish()?;
        assert_eq!(actions(&f, 1)?, ["run", "mark_done"], "mouse={mouse}");
    }
    Ok(())
}

#[test]
fn tui_restart_is_one_intervention_and_so_is_approval_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let f = Fixture::new()?;
        f.provider("fail")?;
        f.add("Ask owner")?;
        f.process().arg("run").output()?;
        f.state("failed")?;
        f.provider("normal")?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 100, 30)?;
        t.screen("failed", |s| s.contains("[r Retry]"))?;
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
fn a_dependency_question_waits_for_the_reply_and_counts_it_once() -> Result {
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
    f.question(1)?;
    let blocked = waiting(&f, "1")?;

    f.provider("normal")?;
    f.reply(1, "Continue without it")?;
    let done = f.wait_task_state("done")?;
    f.guardian_finished()?;
    let settled = settled(&f, "1")?;
    assert_eq!(actions(&f, 1)?, ["require", "run", "reply"], "{done}");
    assert!(owner_wait(&settled) >= owner_wait(&blocked), "{settled}");
    Ok(())
}
