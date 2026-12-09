//! The factory report, written by a fake planning provider from records the test seeds: what it
//! stores, files and measures, and that a failed one never holds anything up. Every figure the
//! tests expect is added up from the records as they are written.
use super::*;
use rusqlite::{Connection, params};
use serde_json::json;

const PLANNER: &str = r#"#!/bin/sh
set -eu
cat > "$HOME/report-prompt"
if ! grep -q 'writing the factory report' "$HOME/report-prompt"; then
    echo "fixture planner answers reports only" >&2
    exit 23
fi
printf 'report\n' >> "$HOME/report-calls"
touch "$HOME/report-started"
while [ -f "$HOME/hold-report" ]; do sleep 0.05; done
if [ -f "$HOME/refuse-report" ]; then
    echo "fixture planner refused" >&2
    exit 23
fi
cat "$HOME/report-reply"
"#;

const HARNESS: &str = "harness";
/// Delivered times of the seeded batches, long before any real clock reading.
const FIRST: i64 = 1_000_000_000_000;
const SECOND: i64 = 1_200_000_000_000;
const THIRD: i64 = 1_400_000_000_000;
const CLOSED: i64 = 1_100_000_000_000;

/// What one delivered task spent.
#[derive(Clone, Copy)]
struct Spend {
    work: i64,
    check: i64,
    review: i64,
    cost: i64,
}

const USUAL: Spend = Spend {
    work: 600_000,
    check: 120_000,
    review: 240_000,
    cost: 150_000,
};

fn definition(title: &str) -> Definition {
    Definition {
        title: title.into(),
        goal: "Be counted by the factory report".into(),
        criteria: vec!["Counted".into()],
        kind: Kind::Ai,
        category: None,
        lenses: None,
        models: std::array::from_fn(|_| None),
        attempt_limit: Some(3),
        timeout_ms: Some(600_000),
        stage_timeout_ms: None,
        check_runs: 1,
    }
}

struct World {
    f: Fixture,
    alpha: PathBuf,
    harness: PathBuf,
    sequence: std::cell::Cell<i64>,
}

fn world() -> Result<World> {
    let f = Fixture::new()?;
    support::write_planner(&f.scratch.path().join("bin/codex"), PLANNER)?;
    f.planner()?;
    world_of(f)
}

fn world_of(f: Fixture) -> Result<World> {
    let harness = f.second_project(HARNESS)?;
    // The project that holds ktask's own source: where a problem of the harness belongs.
    fs::write(
        harness.join("Cargo.toml"),
        "[package]\nname = \"ktask-rs-mk3\"\n",
    )?;
    let alpha = f.root.clone();
    Ok(World {
        f,
        alpha,
        harness,
        sequence: std::cell::Cell::new(0),
    })
}

impl World {
    fn service(&self, root: &Path) -> Result<Service> {
        Ok(Service::find(self.f.db()?, root)?.ok_or("project missing")?)
    }

    /// `count` tasks of the project at `root`, delivered at `at` with `spend`.
    fn deliver(&self, root: &Path, count: usize, at: i64, spend: Spend) -> Result<Vec<i64>> {
        let mut service = self.service(root)?;
        let titles: Vec<_> = (0..count)
            .map(|_| {
                self.sequence.set(self.sequence.get() + 1);
                definition(&format!("Delivered work {}", self.sequence.get()))
            })
            .collect();
        let tasks = service.create(&titles, None, true)?;
        let db = self.f.db()?;
        let c = db.connection();
        let project = service.project_id;
        for (index, &task) in tasks.iter().enumerate() {
            deliver_one(c, project, task, at + index as i64 * 1_000, spend)?;
        }
        Ok(tasks)
    }

    fn open_task(&self, root: &Path, title: &str) -> Result<i64> {
        Ok(self
            .service(root)?
            .create(&[definition(title)], None, true)?[0])
    }

    fn reply(&self, proposal: Value) -> Result {
        let events = [
            json!({"type":"thread.started","thread_id":"fixture"}),
            json!({"type":"item.completed","item":{"type":"agent_message","text":proposal.to_string()}}),
            json!({"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":10}}),
        ];
        let output = events.map(|event| event.to_string()).join("\n") + "\n";
        fs::write(self.f.scratch.path().join("report-reply"), output)?;
        Ok(())
    }

    fn run(&self) -> Result<Value> {
        self.f.ok(&["report", "run"])
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.f.scratch.path().join("report-calls"))
            .map_or(0, |calls| calls.lines().count())
    }

    /// Ends an improvement task the way an owner marks it done.
    fn close(&self, task: i64, at: i64) -> Result {
        self.f.db()?.connection().execute(
            "UPDATE tasks SET lifecycle='succeeded',created_at_ms=1,updated_at_ms=?2,closed_at_ms=?2 WHERE id=?1",
            params![task, at],
        )?;
        Ok(())
    }
}

fn deliver_one(c: &Connection, project: i64, task: i64, finished: i64, spend: Spend) -> Result {
    let wall = spend.work + spend.check + spend.review;
    let started = finished - wall;
    c.execute(
        "INSERT INTO attempts(project_id,task_id,revision,number,state,execution_token,started_at_ms,finished_at_ms,active_ms,outcome)
         VALUES (?1,?2,1,1,'succeeded',?3,?4,?5,?6,'Delivered')",
        params![project, task, format!("token-{task}"), started, finished, wall],
    )?;
    let attempt = c.last_insert_rowid();
    let mut at = started;
    for (ordinal, (role, ms, cost)) in [
        ("execution", spend.work, spend.cost - 50_000),
        ("review", spend.review, 50_000),
    ]
    .into_iter()
    .enumerate()
    {
        c.execute(
            "INSERT INTO ai_sessions(project_id,task_id,role,provider,provider_scope,state,created_at_ms,last_used_at_ms)
             VALUES (?1,?2,?3,'codex',?4,'closed',1,1)",
            params![project, task, role, format!("run#{role}")],
        )?;
        let session = c.last_insert_rowid();
        c.execute(
            "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,session_id,provider,model,invocation,started_at_ms,finished_at_ms,ktask_version,prompt_hash)
             VALUES (?1,?2,?3,1,?4,?5,'succeeded',?6,'codex','seeded','start',?7,?8,'0.1.0',?9)",
            params![attempt, project, task, ordinal as i64 + 1, role, session, at, at + ms, "a".repeat(64)],
        )?;
        let step = c.last_insert_rowid();
        c.execute(
            "INSERT INTO model_calls(project_id,task_id,revision,step_id,session_id,role,provider,model,request_key,state,started_at_ms,finished_at_ms,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,cost_microusd)
             VALUES (?1,?2,1,?3,?4,?5,'codex','seeded',?6,'succeeded',?7,?8,1000,0,0,200,?9)",
            params![project, task, step, session, role, format!("call-{step}"), at, at + ms, cost],
        )?;
        at += ms;
    }
    c.execute(
        "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,check_name,command,working_directory,timeout_ms,exit_code,started_at_ms,finished_at_ms,workflow_phase,ktask_version)
         VALUES (?1,?2,?3,1,100,'check','succeeded','full','make check','.',600000,0,?4,?5,'check','0.1.0')",
        params![attempt, project, task, at, at + spend.check],
    )?;
    c.execute(
        "UPDATE tasks SET lifecycle='succeeded',created_at_ms=1,updated_at_ms=?2,closed_at_ms=?2 WHERE id=?1",
        params![task, finished],
    )?;
    Ok(())
}

fn follow_up(title: &str) -> Value {
    json!({"title": title, "where": "the check step of every task", "impact": "Every task waits for it",
        "options": ["Cache the build", "Run fewer checks"]})
}

fn improvement(
    trap: &str,
    owner: &str,
    project: Option<&str>,
    title: &str,
    metric: &str,
    target: f64,
) -> Value {
    json!({"trap": trap, "owner": owner, "project": project, "task": follow_up(title),
        "metric": metric, "expected": format!("{metric} falls"), "target": target})
}

fn proposal(improvements: Vec<Value>) -> Value {
    json!({
        "summary": "The factory delivered ten tasks; checks dominate the time.",
        "changes": "First report: nothing to compare with.",
        "traps": [
            {"source": "sink:check full", "title": "Checks dominate", "evidence": "check full is the biggest sink"},
            {"source": "sink:execution turns", "title": "Execution is slow", "evidence": "execution turns come second"},
            {"source": "sink:made up by the planner", "title": "Invented", "evidence": "no such figure"},
        ],
        "improvements": improvements,
    })
}

fn project_name(root: &Path) -> String {
    root.file_name().unwrap().to_string_lossy().into_owned()
}

fn titles(f: &Fixture, root: &Path) -> Result<Vec<String>> {
    let service = Service::find(f.db()?, root)?.ok_or("project missing")?;
    let db = f.db()?;
    let mut query = db.connection().prepare(
        "SELECT title FROM task_details WHERE project_id=?1 AND title LIKE '[factory report%' ORDER BY id",
    )?;
    Ok(query
        .query_map([service.project_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Four proposals worth filing, two that are not, one that repeats an open task and one that
/// repeats an improvement of its own report, in this order.
fn first_proposal(alpha: &Path) -> Value {
    let alpha = project_name(alpha);
    proposal(vec![
        improvement(
            "sink:check full",
            "project",
            Some(&alpha),
            "Checks rerun unchanged work",
            "checks",
            60_000.0,
        ),
        improvement(
            "sink:made up by the planner",
            "project",
            Some(&alpha),
            "Invented problem",
            "work",
            1.0,
        ),
        improvement(
            "sink:check full",
            "project",
            Some(&alpha),
            "Cache the build",
            "review",
            1.0,
        ),
        improvement(
            "sink:execution turns",
            "harness",
            None,
            "The runner restarts agents needlessly",
            "work",
            300_000.0,
        ),
        improvement(
            "sink:check full",
            "project",
            Some(&alpha),
            "Checks wait for a cold cache",
            "checks",
            50_000.0,
        ),
        improvement(
            "sink:check full",
            "project",
            Some(&alpha),
            "Reviews reread the whole tree",
            "review",
            100_000.0,
        ),
        improvement(
            "sink:execution turns",
            "project",
            Some(&alpha),
            "Turns resend the whole task",
            "work",
            200_000.0,
        ),
    ])
}

/// A trap's cost is the recorded figure's, never the planner's, and an invented figure is not
/// ranked: ten tasks spent 120 s on checks each.
fn assert_traps(report: &Value) {
    let traps = report["traps"].as_array().unwrap();
    assert_eq!(traps.len(), 2, "{report}");
    assert_eq!(traps[0]["source"], "sink:check full");
    assert_eq!(traps[0]["lost_ms"], 10 * USUAL.check);
    assert_eq!(traps[0]["cost_microusd"], Value::Null);
    assert_eq!(traps[1]["lost_ms"], 10 * USUAL.work);
    assert_eq!(traps[1]["cost_microusd"], 10 * (USUAL.cost - 50_000));
}

/// Three tasks of seven proposals are filed: the first valid ones, each in the project that
/// owns the problem and with the baseline ktask measured.
fn assert_filed(w: &World, report: &Value) -> Result {
    let filed = report["filed"].as_array().unwrap();
    assert_eq!(filed.len(), 3, "{report}");
    let wanted = [
        ("Checks rerun unchanged work", "checks", 120_000.0),
        ("The runner restarts agents needlessly", "work", 600_000.0),
        ("Reviews reread the whole tree", "review", 240_000.0),
    ];
    for (task, (title, metric, baseline)) in filed.iter().zip(wanted) {
        assert!(task["title"].as_str().unwrap().ends_with(title), "{task}");
        assert_eq!(task["metric"], metric);
        assert_eq!(task["baseline"], baseline);
    }
    assert_eq!(filed[0]["project"], project_name(&w.alpha));
    assert_eq!(filed[1]["project"], HARNESS);
    assert_eq!(titles(&w.f, &w.alpha)?.len(), 2);
    assert_eq!(titles(&w.f, &w.harness)?.len(), 1);
    Ok(())
}

/// The rest says why it was not filed: no measured cost, an open task, the same metric already
/// being improved, the cap. The open task is not duplicated.
fn assert_omitted(w: &World, report: &Value) -> Result {
    let omitted = report["omitted"].to_string();
    for reason in [
        "Trap not ranked",
        "no ranked trap with a measured cost",
        "open task #1 already states the problem",
        "already improves check time of",
        "Over the limit of 3 tasks: Turns resend the whole task",
    ] {
        assert!(omitted.contains(reason), "{reason}: {omitted}");
    }
    let open: i64 = w.f.db()?.connection().query_row(
        "SELECT count(*) FROM task_details WHERE title='Cache the build'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(open, 1);
    Ok(())
}

/// The filed tasks are ordinary drafts the planner's review decides on, and each task names
/// its metric, baseline and expected result.
fn assert_drafts(w: &World) -> Result {
    let db = w.f.db()?;
    let (origin, lifecycle, review, goal): (String, String, i64, String) =
        db.connection().query_row(
            "SELECT t.origin, t.lifecycle, t.planner_review, d.goal FROM tasks t JOIN task_details d ON d.id=t.id
             WHERE d.title LIKE '[factory report #1] Checks rerun%'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    assert_eq!(
        (origin.as_str(), lifecycle.as_str(), review),
        ("planner", "new", 1)
    );
    let measured =
        "Metric: check time per delivered task. Baseline: 2m 00s over 6 delivered task(s)";
    assert!(goal.contains(measured), "{goal}");
    assert!(
        goal.contains("Expected: checks falls (target 1m 00s)"),
        "{goal}"
    );
    Ok(())
}

#[test]
fn a_report_is_stored_listed_and_files_at_most_three_measured_improvements_without_repeats()
-> Result {
    let w = world()?;
    w.open_task(&w.alpha, "Cache the build")?;
    w.deliver(&w.alpha, 6, FIRST, USUAL)?;
    w.deliver(&w.harness, 4, FIRST + 100_000, USUAL)?;
    w.f.ok(&["report", "interval", "10"])?;
    w.reply(first_proposal(&w.alpha))?;

    let written = w.run()?;
    assert_eq!(written["outcome"], "written", "{written}");
    assert_eq!(w.calls(), 1);
    let prompt = fs::read_to_string(w.f.scratch.path().join("report-prompt"))?;
    assert!(
        prompt.contains("sink:check full") && prompt.contains("ktask_source"),
        "{prompt}"
    );

    // Stored, listed and readable whole.
    let list = w.f.ok(&["report", "list"])?;
    assert_eq!(list["every"], 10);
    assert_eq!(list["reports"].as_array().unwrap().len(), 1, "{list}");
    let shown = w.f.ok(&["report", "show"])?;
    let report = &shown["report"];
    assert_eq!(report["state"], "ready");
    assert_eq!(report["delivered"], 10);
    assert_eq!(report["planner"], "codex/planning");
    assert_traps(report);
    assert_filed(&w, report)?;
    assert_omitted(&w, report)?;
    assert_drafts(&w)?;
    let text = w.f.process().args(["report", "show", "1"]).output()?;
    let text = String::from_utf8(text.stdout)?;
    for line in [
        "Factory report #1",
        "Costliest traps",
        "Checks dominate — 20m 00s lost",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }

    // Nothing more is due until another ten tasks are delivered.
    assert_eq!(w.run()?["outcome"], "idle");
    assert_eq!(w.calls(), 1);
    Ok(())
}

#[test]
fn a_later_report_measures_each_improvement_and_proposes_reverting_what_did_not_pay() -> Result {
    let w = world()?;
    w.deliver(&w.alpha, 6, FIRST, USUAL)?;
    w.deliver(&w.harness, 4, FIRST + 100_000, USUAL)?;
    w.f.ok(&["report", "interval", "10"])?;
    let alpha = project_name(&w.alpha);
    w.reply(proposal(vec![
        improvement(
            "sink:check full",
            "project",
            Some(&alpha),
            "Checks rerun unchanged work",
            "checks",
            60_000.0,
        ),
        improvement(
            "sink:execution turns",
            "harness",
            None,
            "The runner restarts agents needlessly",
            "work",
            300_000.0,
        ),
        improvement(
            "sink:check full",
            "project",
            Some(&alpha),
            "Reviews reread the whole tree",
            "review",
            100_000.0,
        ),
    ]))?;
    assert_eq!(w.run()?["outcome"], "written");
    let tasks: Vec<i64> = {
        let db = w.f.db()?;
        let mut query = db
            .connection()
            .prepare("SELECT task_id FROM factory_improvements ORDER BY task_id")?;
        query
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let [checks, work, review] = tasks[..] else {
        panic!("three improvements: {tasks:?}")
    };

    // All three are delivered. Afterwards alpha's checks halve, its reviews take longer and
    // the harness delivers two tasks only.
    for task in [checks, work, review] {
        w.close(task, CLOSED)?;
    }
    w.deliver(
        &w.alpha,
        3,
        SECOND,
        Spend {
            check: 60_000,
            review: 300_000,
            ..USUAL
        },
    )?;
    w.deliver(&w.harness, 2, SECOND + 100_000, USUAL)?;
    w.f.ok(&["report", "interval", "5"])?;
    w.reply(proposal(vec![]))?;
    assert_eq!(w.run()?["outcome"], "written");
    let second = w.f.ok(&["report", "show", "2"])?;
    let effects = second["report"]["effects"].as_array().unwrap();
    let verdict = |task: i64| {
        effects
            .iter()
            .find(|e| e["task"] == task)
            .map(|e| e["verdict"].clone())
            .unwrap()
    };
    assert_eq!(verdict(checks), "moved", "{second}");
    assert_eq!(verdict(review), "worse");
    assert_eq!(verdict(work), "pending");
    let find = |task: i64| effects.iter().find(|e| e["task"] == task).unwrap();
    assert_eq!(find(checks)["measured"], 60_000.0);
    assert_eq!(find(checks)["proposal"], Value::Null);
    assert!(
        find(review)["proposal"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Revert the change of task #{review}"))
    );
    assert!(
        find(work)["note"]
            .as_str()
            .unwrap()
            .contains("only 2 of 3 tasks since")
    );
    let text = String::from_utf8(w.f.process().args(["report", "show", "2"]).output()?.stdout)?;
    assert!(
        text.contains("Earlier improvements") && text.contains("Proposal: Revert the change"),
        "{text}"
    );

    // The harness delivers three more, with the same work as before: it did not move. The
    // two settled ones are not checked again.
    w.deliver(&w.harness, 5, THIRD, USUAL)?;
    w.reply(proposal(vec![]))?;
    assert_eq!(w.run()?["outcome"], "written");
    let third = w.f.ok(&["report", "show", "3"])?;
    let effects = third["report"]["effects"].as_array().unwrap();
    assert_eq!(effects.len(), 1, "{third}");
    assert_eq!(effects[0]["task"], work);
    assert_eq!(effects[0]["verdict"], "not_moved");
    assert!(
        effects[0]["proposal"]
            .as_str()
            .unwrap()
            .contains("where it was")
    );

    // Deleting a project removes the improvements it owns with their effects; the reports,
    // which belong to the instance, stay readable.
    w.f.ok(&["project-delete", "2", "--confirm", HARNESS])?;
    let first = w.f.ok(&["report", "show", "1"])?;
    assert_eq!(
        first["report"]["filed"].as_array().unwrap().len(),
        2,
        "{first}"
    );
    let remaining: i64 = w.f.db()?.connection().query_row(
        "SELECT count(*) FROM factory_improvements WHERE project_id=2",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(remaining, 0);
    assert_eq!(
        w.f.ok(&["report", "list"])?["reports"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    Ok(())
}

#[test]
fn a_failed_report_is_noted_and_the_next_one_waits_for_the_next_threshold() -> Result {
    let w = world()?;
    w.deliver(&w.alpha, 6, FIRST, USUAL)?;
    w.deliver(&w.harness, 4, FIRST + 100_000, USUAL)?;
    w.f.ok(&["report", "interval", "10"])?;
    fs::write(w.f.scratch.path().join("refuse-report"), "")?;
    let failed = w.run()?;
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert_eq!(w.calls(), 1);
    let list = w.f.ok(&["report", "list"])?;
    assert_eq!(list["reports"][0]["state"], "failed");
    assert!(
        list["reports"][0]["error"]
            .as_str()
            .unwrap()
            .contains("fixture planner refused")
    );
    // Noted, not retried by itself, and no task was filed.
    assert_eq!(w.run()?["outcome"], "idle");
    assert_eq!(w.calls(), 1);
    let none: i64 =
        w.f.db()?
            .connection()
            .query_row("SELECT count(*) FROM factory_improvements", [], |r| {
                r.get(0)
            })?;
    assert_eq!(none, 0);
    // Ten tasks later it is retried and written.
    fs::remove_file(w.f.scratch.path().join("refuse-report"))?;
    w.deliver(&w.alpha, 10, SECOND, USUAL)?;
    w.reply(proposal(vec![]))?;
    assert_eq!(w.run()?["outcome"], "written");
    let list = w.f.ok(&["report", "list"])?;
    assert_eq!(list["reports"].as_array().unwrap().len(), 2);
    assert_eq!(list["reports"][0]["state"], "ready");
    assert_eq!(list["reports"][0]["delivered"], 20);
    assert_eq!(list["reports"][1]["state"], "failed");
    Ok(())
}

#[test]
fn an_unusable_answer_or_a_missing_planner_fails_the_report_without_filing() -> Result {
    let w = world()?;
    w.deliver(&w.alpha, 10, FIRST, USUAL)?;
    w.f.ok(&["report", "interval", "10"])?;
    fs::write(
        w.f.scratch.path().join("report-reply"),
        format!(
            "{}\n{}\n",
            json!({"type":"item.completed","item":{"type":"agent_message","text":"not json"}}),
            json!({"type":"turn.completed","usage":{}})
        ),
    )?;
    let failed = w.run()?;
    assert_eq!(failed["outcome"], "failed");
    assert!(failed["report"].is_null());
    let list = w.f.ok(&["report", "list"])?;
    assert!(
        list["reports"][0]["error"]
            .as_str()
            .unwrap()
            .contains("Invalid factory report"),
        "{list}"
    );

    // Without an installed planner the next threshold fails as well, without a turn.
    w.f.no_planner()?;
    w.deliver(&w.alpha, 10, SECOND, USUAL)?;
    assert_eq!(w.run()?["outcome"], "failed");
    assert_eq!(w.calls(), 1);
    Ok(())
}

/// The report planner beside the workers: only its own model reaches it.
fn install_report_planner(f: &Fixture) -> Result {
    let bin = f.scratch.path().join("bin");
    fs::rename(bin.join("codex"), bin.join("workflow-codex"))?;
    support::write_planner(&bin.join("report-planner"), PLANNER)?;
    support::write_executable(
        &bin.join("codex"),
        r#"#!/bin/sh
case " $* " in
    *" -m report-planner "*) exec "$HOME/bin/report-planner" "$@";;
    *) exec "$HOME/bin/workflow-codex" "$@";;
esac
"#,
    )?;
    f.ok(&[
        "model-default",
        "planning",
        "--provider",
        "codex",
        "--model",
        "report-planner",
    ])?;
    Ok(())
}

#[test]
fn the_observer_writes_a_due_report_while_a_task_runs_and_never_holds_it_up() -> Result {
    let f = Fixture::with_observer()?;
    // Added before the planner exists, so no review of it is due.
    f.add("Next approved work")?;
    install_report_planner(&f)?;
    let w = world_of(f)?;
    let scratch = w.f.scratch.path().to_owned();
    // The ten delivered tasks come after the one that is to run: it is #1.
    w.deliver(&w.alpha, 10, FIRST, USUAL)?;
    w.f.ok(&["report", "interval", "10"])?;
    w.reply(proposal(vec![]))?;
    fs::write(scratch.join("hold-report"), "")?;

    w.f.ok(&["run"])?;
    // The observer starts the report; the planner's turn is held ...
    support::eventually("the observer starts the report", || {
        Ok(scratch.join("report-started").exists().then_some(()))
    })?;
    // ... and the task is delivered meanwhile, with the report still unwritten.
    let done = w.f.wait_task_state_of(1, "done")?;
    assert_eq!(done["state"], "done", "{done}");
    assert!(scratch.join("hold-report").exists());
    assert!(
        w.f.ok(&["report", "list"])?["reports"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    fs::remove_file(scratch.join("hold-report"))?;
    support::eventually("the report is written", || {
        let list = w.f.ok(&["report", "list"])?;
        Ok((!list["reports"].as_array().unwrap().is_empty()).then_some(list))
    })?;
    let shown = w.f.ok(&["report", "show"])?;
    assert_eq!(shown["report"]["state"], "ready", "{shown}");
    assert_eq!(shown["report"]["planner"], "codex/report-planner");
    assert_eq!(w.calls(), 1);
    w.f.shutdown()?;
    w.f.no_scratch()
}
