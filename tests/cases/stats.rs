//! Stats: where time and money go, across every project of an instance or for one. The seeded
//! instance has four projects and 220 tasks; every figure the tests expect is added up from the
//! records as they are written, never read back from ktask.
use crate::support::{self, Result, Terminal};
use ktask_rs_mk3::{
    application::{Definition, Kind, Service},
    storage::Database,
};
use rusqlite::params;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const DEV: &str = env!("CARGO_BIN_EXE_ktask-dev");
const PROJECTS: [&str; 4] = ["alpha", "beta", "gamma", "delta"];
const PER_PROJECT: usize = 55;
/// Monday 2026-10-05 00:00 UTC; delivery weeks count from it.
const BASE_MS: i64 = 1_791_158_400_000;
const WEEK_MS: i64 = 7 * 24 * 3_600_000;

fn state(root: &Path) -> PathBuf {
    root.join("state/ktask-dev")
}

fn definition(title: &str) -> Definition {
    Definition {
        title: title.into(),
        goal: "Be counted by Stats".into(),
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

/// What the seeded records add up to, counted while they are written.
#[derive(Default, Debug)]
struct Expected {
    delivered: i64,
    delivered_per_project: [i64; 4],
    cost_microusd: i64,
    unreported_calls: i64,
    work_ms: i64,
    checks_ms: i64,
    review_ms: i64,
    waits_ms: i64,
    interventions: i64,
    owner_wait_ms: i64,
    remediated: i64,
    repair_rounds: i64,
    reached_3: i64,
    reached_5: i64,
    escaped: i64,
    tasks: i64,
    improving: i64,
    redirects: i64,
}

fn folder(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}

/// Four projects of 55 tasks each. Four in five tasks are delivered by one attempt of
/// execution, check, review and sometimes validation and remediation steps with model calls;
/// the rest fail a check once and stay queued.
fn seed(root: &Path) -> Result<Expected> {
    let mut expected = Expected::default();
    for name in PROJECTS {
        fs::create_dir_all(folder(root, name))?;
        let mut service =
            Service::open(Database::open_in(&state(root))?, &folder(root, name), None)?;
        let definitions: Vec<_> = (0..PER_PROJECT)
            .map(|n| definition(&format!("{name} task {n}")))
            .collect();
        service.create(&definitions, None, true)?;
    }
    let db = Database::open_in(&state(root))?;
    let c = db.connection();
    c.execute_batch("BEGIN")?;
    let tasks: Vec<(i64, i64)> = c
        .prepare("SELECT id, project_id FROM tasks ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    expected.tasks = tasks.len() as i64;
    for (digest, name) in [("a", "feature"), ("b", "bugfix")] {
        c.execute(
            "INSERT INTO category_snapshots(digest,name,scope,run_checks,execution_template,review_template,validation_template,remediation_template,created_at_ms)
             VALUES (?1,?2,'user',1,'e','r','v','m',1)",
            params![digest.repeat(64), name],
        )?;
    }
    let snapshots: Vec<i64> = ["a", "b"]
        .into_iter()
        .map(|digest| {
            c.query_row(
                "SELECT id FROM category_snapshots WHERE digest=?1",
                [digest.repeat(64)],
                |r| r.get(0),
            )
        })
        .collect::<rusqlite::Result<_>>()?;
    let mut attempts = Vec::new();
    for (index, &(task, project)) in tasks.iter().enumerate() {
        let delivered = index % 5 != 4;
        let slot = (project - 1) as usize;
        let finished = BASE_MS + (index as i64 % 6) * WEEK_MS + 3_600_000 + index as i64 * 1_000;
        let execution_ms = 600_000 + 30_000 * (index as i64 % 4);
        let (check_ms, review_ms) = (120_000, 240_000);
        let wait_ms = if index % 10 == 0 { 60_000 } else { 0 };
        let idle_ms = (index as i64 % 3) * 30_000;
        let wall = execution_ms + check_ms + review_ms + wait_ms + idle_ms;
        let started = finished - wall;
        c.execute(
            "INSERT INTO attempts(project_id,task_id,revision,number,state,execution_token,started_at_ms,finished_at_ms,active_ms,outcome,failure_category)
             VALUES (?1,?2,1,1,?3,?4,?5,?6,?7,?8,?9)",
            params![
                project,
                task,
                if delivered { "succeeded" } else { "failed" },
                format!("token-{task}"),
                started,
                finished,
                wall - wait_ms,
                if delivered { "Delivered" } else { "Failed: check" },
                (!delivered).then_some("check"),
            ],
        )?;
        let attempt = c.last_insert_rowid();
        attempts.push((task, attempt));
        let rounds = if index % 25 == 7 {
            5
        } else if index % 9 == 0 {
            3
        } else {
            i64::from(index % 4 == 0)
        };
        c.execute(
            "INSERT INTO attempt_progress(attempt_id,repair_round,phase) VALUES (?1,?2,'complete')",
            params![attempt, rounds],
        )?;
        let version = if index < 100 { "0.90.0" } else { "0.91.0" };
        let prompt = format!("{:02x}", 0xa0 + index % 3).repeat(32);
        let model = if index % 2 == 0 { "m-fast" } else { "m-deep" };
        let provider = if index % 2 == 0 { "codex" } else { "claude" };
        let mut ordinal = 0;
        let at = std::cell::Cell::new(started);
        let mut ai = |role: &str,
                      scope: &str,
                      who: (&str, &str),
                      ms: i64,
                      cost: Option<i64>|
         -> Result<i64> {
            ordinal += 1;
            c.execute(
                "INSERT INTO ai_sessions(project_id,task_id,role,provider,provider_scope,state,created_at_ms,last_used_at_ms)
                 VALUES (?1,?2,?3,?4,?5,'closed',1,1)",
                params![project, task, role, who.0, scope],
            )?;
            let session = c.last_insert_rowid();
            c.execute(
                "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,session_id,provider,model,invocation,started_at_ms,finished_at_ms,ktask_version,prompt_hash)
                 VALUES (?1,?2,?3,1,?4,?5,'succeeded',?6,?7,?8,'start',?9,?10,?11,?12)",
                params![attempt, project, task, ordinal, role, session, who.0, who.1, at.get(), at.get() + ms, version, prompt],
            )?;
            let step = c.last_insert_rowid();
            c.execute(
                "INSERT INTO model_calls(project_id,task_id,revision,step_id,session_id,role,provider,model,request_key,state,started_at_ms,finished_at_ms,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,cost_microusd)
                 VALUES (?1,?2,1,?3,?4,?5,?6,?7,?8,'succeeded',?9,?10,1000,0,0,200,?11)",
                params![project, task, step, session, role, who.0, who.1, format!("call-{step}"), at.get(), at.get() + ms, cost],
            )?;
            at.set(at.get() + ms);
            Ok(step)
        };
        let execution_cost = (index % 11 != 0).then_some(100_000 + 1_000 * (index as i64 % 7));
        ai(
            "execution",
            "run#execution",
            (provider, model),
            execution_ms,
            execution_cost,
        )?;
        let check = |ms: i64, passed: bool| -> Result<i64> {
            c.execute(
                "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,check_name,command,working_directory,timeout_ms,exit_code,started_at_ms,finished_at_ms,workflow_phase,ktask_version)
                 VALUES (?1,?2,?3,1,?4,'check',?5,'full','make check','.',600000,?6,?7,?8,'check',?9)",
                params![attempt, project, task, 100, if passed { "succeeded" } else { "failed" }, i64::from(!passed), at.get(), at.get() + ms, version],
            )?;
            Ok(c.last_insert_rowid())
        };
        let failed_check = check(check_ms, delivered)?;
        at.set(at.get() + check_ms);
        if delivered {
            ai(
                "review",
                "run#review",
                ("claude", "m-review"),
                review_ms,
                Some(50_000),
            )?;
            expected.delivered += 1;
            expected.delivered_per_project[slot] += 1;
            expected.work_ms += execution_ms;
            expected.checks_ms += check_ms;
            expected.review_ms += review_ms;
            expected.waits_ms += wait_ms;
            expected.cost_microusd += execution_cost.unwrap_or(0) + 50_000;
            expected.unreported_calls += i64::from(execution_cost.is_none());
            expected.repair_rounds += rounds;
            c.execute(
                "UPDATE tasks SET lifecycle='succeeded',created_at_ms=1,updated_at_ms=?2,closed_at_ms=?2 WHERE id=?1",
                params![task, finished],
            )?;
            if index % 9 == 0 || index % 25 == 7 {
                let step = ai(
                    "validation",
                    "run#validation",
                    ("claude", "m-review"),
                    30_000,
                    Some(10_000),
                )?;
                let redirect = index % 25 == 7;
                c.execute(
                    "INSERT INTO direction_calls(step_id,attempt_id,task_id,repair_round,call,evidence,plan,recorded_at_ms)
                     VALUES (?1,?2,?3,?4,?5,'seeded',?6,1)",
                    params![step, attempt, task, rounds, if redirect { "redirect" } else { "improving" }, redirect.then_some("Follow the plan")],
                )?;
                expected.improving += i64::from(!redirect);
                expected.redirects += i64::from(redirect);
                expected.cost_microusd += 10_000;
                expected.review_ms += 30_000;
            }
            if index % 13 == 0 {
                ai(
                    "remediation",
                    "run#remediator",
                    ("claude", "m-remediate"),
                    60_000,
                    Some(20_000),
                )?;
                expected.remediated += 1;
                expected.cost_microusd += 20_000;
                expected.work_ms += 60_000;
            }
            if index % 3 == 2 {
                c.execute("DELETE FROM revision_categories WHERE task_id=?1", [task])?;
            } else {
                c.execute(
                    "UPDATE revision_categories SET snapshot_id=?2 WHERE task_id=?1",
                    params![task, snapshots[index % 2]],
                )?;
            }
        } else {
            let causes = ["task_defect", "flaky_test", "environment"];
            c.execute(
                "INSERT INTO failure_causes(project_id,task_id,source,attempt_id,step_id,cause,reason,author,recorded_at_ms)
                 VALUES (?1,?2,'check',?3,?4,?5,'seeded','ops/test',1)",
                params![project, task, attempt, failed_check, causes[index / 5 % 3]],
            )?;
        }
        expected.reached_3 += i64::from(rounds >= 3);
        expected.reached_5 += i64::from(rounds >= 5);
        if wait_ms > 0 {
            for (kind, offset) in [("attempt.waiting", 0), ("attempt.resumed", wait_ms)] {
                c.execute(
                    "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
                     VALUES (?1,?2,?3,?4,?5,'info','seeded')",
                    params![project, task, attempt, started + offset, kind],
                )?;
            }
        }
        if index % 6 == 0 && delivered {
            for action in ["run", "approve"] {
                c.execute(
                    "INSERT INTO owner_interventions(task_id,attempt_id,action,actor,occurred_at_ms) VALUES (?1,?2,?3,'owner',?4)",
                    params![task, attempt, action, started],
                )?;
            }
            c.execute(
                "INSERT INTO owner_waits(task_id,attempt_id,started_at_ms,ended_at_ms) VALUES (?1,?2,?3,?4)",
                params![task, attempt, started, started + 90_000],
            )?;
            expected.interventions += 2;
            expected.owner_wait_ms += 90_000;
        }
    }
    // Escaped: one delivered task is named by a revert filed after its delivery. Its id is the
    // delivered task at this index.
    let named = |index: usize| tasks[index].0;
    let revert = tasks[9];
    c.execute(
        "UPDATE task_revisions SET title=?2 WHERE task_id=?1",
        params![revert.0, format!("Revert #{}", named(20))],
    )?;
    c.execute(
        "UPDATE tasks SET created_at_ms=?2,updated_at_ms=?2 WHERE id=?1",
        params![revert.0, BASE_MS + 10 * WEEK_MS],
    )?;
    expected.escaped = 1;
    c.execute_batch("COMMIT")?;
    Ok(expected)
}

/// `ktask-dev` on `project` of the instance under `root`, with nothing of the host's environment.
fn stats_command(root: &Path, project: &str, args: &[&str]) -> Command {
    let mut command = Command::new(DEV);
    command
        .arg("--project")
        .arg(folder(root, project))
        .args(args)
        .env_clear()
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("TMPDIR", root)
        .current_dir(root);
    command
}

/// The JSON reply of a command.
fn cli(root: &Path, project: &str, args: &[&str]) -> Result<Value> {
    let output = stats_command(root, project, args).arg("--json").output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn group<'a>(report: &'a Value, dimension: &str, key: &str) -> &'a Value {
    report["breakdowns"]
        .as_array()
        .and_then(|all| all.iter().find(|b| b["dimension"] == dimension))
        .and_then(|b| b["groups"].as_array())
        .and_then(|groups| groups.iter().find(|g| g["key"] == key))
        .unwrap_or_else(|| panic!("no {dimension} group {key}: {report}"))
}

/// The totals of the delivered tasks equal what the seeded records add up to.
fn check_totals(report: &Value, expected: &Expected) {
    let total = &report["total"];
    assert_eq!(total["tasks"], expected.delivered, "{total}");
    let sum = &total["total"];
    assert_eq!(sum["cost_microusd"], expected.cost_microusd, "{sum}");
    assert_eq!(total["unreported_cost_calls"], expected.unreported_calls);
    for (name, value) in [
        ("work_ms", expected.work_ms),
        ("checks_ms", expected.checks_ms),
        ("review_ms", expected.review_ms),
        ("waits_ms", expected.waits_ms),
        ("interventions", expected.interventions),
        ("owner_wait_ms", expected.owner_wait_ms),
        ("remediated", expected.remediated),
        ("repair_rounds", expected.repair_rounds),
        ("escaped", expected.escaped),
    ] {
        assert_eq!(sum[name], value, "{name}");
    }
    for (kind, count) in [("tasks", 1), ("reverted", 1)] {
        assert_eq!(report["escaped"][kind], count, "{kind}");
    }
    // Per delivered task is the total over the delivered tasks, rounded down.
    assert_eq!(
        total["per_task"]["cost_microusd"],
        expected.cost_microusd / expected.delivered
    );
    assert_eq!(
        total["per_task"]["owner_wait_ms"],
        expected.owner_wait_ms / expected.delivered
    );
}

/// One group per project, each equal to that project's own report; the other dimensions cover
/// the same delivered tasks.
fn check_breakdowns(root: &Path, report: &Value, expected: &Expected) -> Result {
    let mut tasks = 0;
    for (slot, name) in PROJECTS.into_iter().enumerate() {
        let part = group(report, "project", name);
        assert_eq!(
            part["tasks"], expected.delivered_per_project[slot],
            "{name}"
        );
        tasks += part["tasks"].as_i64().unwrap();
        let own = cli(root, name, &["stats"])?;
        assert_eq!(own["data"]["scope"], name);
        let own = &own["data"]["report"]["total"];
        assert_eq!(
            (&own["total"], &own["tasks"]),
            (&part["total"], &part["tasks"])
        );
    }
    assert_eq!(tasks, expected.delivered);
    let weeks: i64 = report["breakdowns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["dimension"] == "week")
        .unwrap()["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["tasks"].as_i64().unwrap())
        .sum();
    assert_eq!(weeks, expected.delivered);
    assert_eq!(group(report, "version", "0.90.0")["tasks"], 80);
    let fast = group(report, "model", "execution · codex/m-fast");
    assert_eq!(fast["calls"], 88);
    assert!(
        group(report, "category", "(no category)")["tasks"]
            .as_i64()
            .unwrap()
            > 0
    );
    // A step-level group counts the steps of its own value: checks have no prompt.
    assert_eq!(group(report, "prompt", "none")["total"]["work_ms"], 0);
    Ok(())
}

/// Repair-round payoff, the ranked lists and what the records cannot give.
fn check_payoff_and_rankings(report: &Value, expected: &Expected) {
    let payoff = &report["payoff"];
    assert_eq!(payoff["reached_round_3"], expected.reached_3);
    assert_eq!(payoff["reached_round_5"], expected.reached_5);
    assert!(payoff["stops_paying_off_at"].is_number(), "{payoff}");
    assert_eq!(payoff["decisions"]["improving"], expected.improving);
    assert_eq!(payoff["decisions"]["redirect"], expected.redirects);
    assert!(
        payoff["verdict"]
            .as_str()
            .unwrap()
            .contains("stops paying off")
    );
    assert_eq!(payoff["after_first_pass"]["tasks"], expected.delivered);
    let sinks = report["time_sinks"].as_array().unwrap();
    assert_eq!(sinks.len(), 5);
    assert!(
        sinks
            .windows(2)
            .all(|w| w[0]["ms"].as_i64() >= w[1]["ms"].as_i64())
    );
    assert_eq!(sinks[0]["name"], "execution turns");
    let causes = report["failure_causes"].as_array().unwrap();
    assert_eq!(causes.len(), 3);
    assert_eq!(causes[0]["records"], 15);
    let missing = report["missing"].to_string();
    assert!(missing.contains("reported no cost"), "{missing}");
    assert!(missing.contains("Lines added and removed"), "{missing}");
}

#[test]
fn stats_all_adds_up_every_project_and_each_project_matches_its_share() -> Result {
    let sandbox = support::sandbox()?;
    // No observer writes the factory report that the seeded deliveries make due.
    sandbox.hold_observer()?;
    let root = sandbox.path();
    let expected = seed(root)?;
    assert_eq!(expected.tasks, 220);
    let all = cli(root, "alpha", &["stats", "--all"])?;
    assert_eq!(all["data"]["scope"], "all projects");
    assert_eq!(all["data"]["projects"], 4);
    let report = &all["data"]["report"];
    check_totals(report, &expected);
    check_breakdowns(root, report, &expected)?;
    check_payoff_and_rankings(report, &expected);
    // The text carries the same figures as the JSON.
    let text = stats_command(root, "alpha", &["stats", "--all"]).output()?;
    let text = String::from_utf8(text.stdout)?;
    assert!(
        text.contains(&format!("Delivered: {} task(s)", expected.delivered)),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_delivered_task_with_no_recorded_data_is_reported_without_guesses() -> Result {
    let sandbox = support::sandbox()?;
    // No observer writes the factory report that the seeded deliveries make due.
    sandbox.hold_observer()?;
    let root = sandbox.path();
    fs::create_dir_all(folder(root, "solo"))?;
    let mut service = Service::open(
        Database::open_in(&state(root))?,
        &folder(root, "solo"),
        None,
    )?;
    let ids = service.create(&[definition("Quiet")], None, true)?;
    drop(service);
    let empty = cli(root, "solo", &["stats", "--all"])?;
    let report = &empty["data"]["report"];
    assert_eq!(report["total"]["tasks"], 0);
    assert!(report["total"]["per_task"]["cost_microusd"].is_null());
    assert!(
        report["missing"]
            .to_string()
            .contains("No task has been delivered")
    );
    assert!(
        report["payoff"]["verdict"]
            .as_str()
            .unwrap()
            .contains("Not enough data")
    );
    // A delivered task whose steps never ended, and whose calls report no cost, says so.
    let db = Database::open_in(&state(root))?;
    let c = db.connection();
    c.execute(
        "INSERT INTO attempts(project_id,task_id,revision,number,state,execution_token,started_at_ms,finished_at_ms,active_ms,outcome)
         VALUES (1,?1,1,1,'succeeded','t',1000,2000,1000,'Delivered')",
        [ids[0]],
    )?;
    let attempt = c.last_insert_rowid();
    c.execute(
        "INSERT INTO ai_sessions(project_id,task_id,role,provider,provider_scope,state,created_at_ms,last_used_at_ms) VALUES (1,?1,'execution','codex','s','closed',1,1)",
        [ids[0]],
    )?;
    c.execute(
        "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,session_id,provider,model,invocation,started_at_ms)
         VALUES (?1,1,?2,1,1,'execution','interrupted',1,'codex','m','start',1000)",
        params![attempt, ids[0]],
    )?;
    c.execute(
        "INSERT INTO model_calls(project_id,task_id,revision,step_id,session_id,role,provider,model,request_key,state,started_at_ms,finished_at_ms)
         VALUES (1,?1,1,1,1,'execution','codex','m','k','succeeded',1000,1500)",
        [ids[0]],
    )?;
    c.execute(
        "UPDATE tasks SET lifecycle='succeeded',created_at_ms=1,updated_at_ms=2000,closed_at_ms=2000 WHERE id=?1",
        [ids[0]],
    )?;
    let one = cli(root, "solo", &["stats"])?;
    let total = &one["data"]["report"]["total"];
    assert_eq!(total["tasks"], 1);
    assert!(total["total"]["cost_microusd"].is_null(), "{total}");
    assert_eq!(total["unreported_cost_calls"], 1);
    assert_eq!(total["unfinished_steps"], 1);
    let missing = one["data"]["report"]["missing"].to_string();
    assert!(
        missing.contains("no end time") && missing.contains("reported no cost"),
        "{missing}"
    );
    let text = one["data"]["report"]["total"].clone();
    assert!(text["per_task"]["cost_microusd"].is_null());
    Ok(())
}

const SIZES: [(u16, u16); 2] = [(70, 22), (100, 30)];

fn open(root: &Path, project: &str, cols: u16, rows: u16) -> Result<Terminal> {
    Terminal::open_project(DEV, root, &folder(root, project), cols, rows)
}

/// Opens Stats from the current screen the way the owner does.
fn open_stats(t: &mut Terminal, mouse: bool) -> Result<String> {
    if mouse {
        t.click_action("S Stats")?;
    } else {
        t.send("S")?;
    }
    t.screen("Stats opens", |s| {
        s.contains("Scope:") && s.contains("Totals")
    })
}

#[test]
fn stats_opens_from_every_screen_and_keeps_its_place_by_keyboard_and_mouse() -> Result {
    let sandbox = support::sandbox()?;
    // No observer writes the factory report that the seeded deliveries make due.
    sandbox.hold_observer()?;
    let root = sandbox.path();
    seed(root)?;
    for (cols, rows) in SIZES {
        for mouse in [false, true] {
            let mut t = open(root, "alpha", cols, rows)?;
            t.screen("Current", |s| s.contains(" alpha : "))?;
            // Every project screen reaches Stats with its own figures; Esc returns to it.
            for (screen, key, label, marker) in [
                ("Current", "", "", "Task brief"),
                ("Queue", "2", "2 Queue", " Queue ·"),
                ("History", "3", "3 History", " History ·"),
                ("Config", "9", "9 Config", "╭ Config "),
            ] {
                if !key.is_empty() {
                    if mouse {
                        t.click(label)?;
                    } else {
                        t.send(key)?;
                    }
                }
                t.screen(screen, |s| s.contains(marker))?;
                let stats = open_stats(&mut t, mouse)?;
                assert!(stats.contains("alpha"), "{screen}: {stats}");
                t.send("\x1b")?;
                t.screen("returned", |s| !s.contains("Scope:") && s.contains(marker))?;
            }
            // Page and scope.
            t.send("2")?;
            t.screen("Queue again", |s| s.contains(" Queue ·"))?;
            open_stats(&mut t, mouse)?;
            if mouse {
                t.click("Project Model")?;
            } else {
                t.send("\x1b[C")?;
            }
            let by_project = t.screen("project page", |s| s.contains("╭ Project · 1 /"))?;
            // The breakdown by project lists the open project only in the project scope.
            assert!(by_project.contains("alpha") && !by_project.contains("beta"));
            if mouse {
                t.click("All projects")?;
            } else {
                t.send("s")?;
            }
            let all_projects = t.screen("all projects", |s| {
                s.contains("beta") && s.contains("gamma") && s.contains("delta")
            })?;
            crate::support::record("STATS BY PROJECT", mouse, &all_projects);
            // Select a later row, go to another page and back: the selection is kept.
            let (row, position) = if mouse {
                t.click("gamma")?;
                ("› gamma", "Project · 5 / 5")
            } else {
                t.send("jjj")?;
                ("› delta", "Project · 4 / 5")
            };
            t.screen("a later row is selected", |s| s.contains(row))?;
            let selected = t.current_screen();
            if mouse {
                t.click("Week Sinks")?;
            } else {
                t.send("\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C")?;
            }
            t.screen("week page", |s| s.contains("2026-W41"))?;
            if mouse {
                // The wheel scrolls the list as the keys do.
                t.wheel(true, 5, 10)?;
                t.screen("week row", |s| {
                    s.contains("› 2026-W4") && s.contains("Week · 4 /")
                })?;
                t.click("Project Model")?;
            } else {
                t.send("\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D")?;
            }
            let back = t.screen("project page again", |s| s.contains(position))?;
            assert_eq!(back, selected, "the project page lost its selection");
            // Leaving Stats and coming back keeps the scope, the page and the selection.
            t.send("\x1b")?;
            t.screen("left", |s| !s.contains("Scope:"))?;
            open_stats(&mut t, mouse)?;
            let again = t.current_screen();
            assert_eq!(again, selected, "Stats reopened elsewhere");
            // Projects opens the instance's figures.
            t.send("\x1b")?;
            t.screen("left again", |s| !s.contains("Scope:"))?;
            if mouse {
                t.click("0 Projects")?;
            } else {
                t.send("0")?;
            }
            t.screen("Projects", |s| s.contains(" Projects ·"))?;
            let from_projects = open_stats(&mut t, mouse)?;
            assert!(from_projects.contains("all projects"), "{from_projects}");
            t.send("q")?;
        }
    }
    Ok(())
}

/// Dollars to the cent, as the screen writes them.
fn dollars(microusd: i64) -> String {
    let cents = (microusd + 5_000).div_euclid(10_000);
    format!("${}.{:02}", cents / 100, cents % 100)
}

#[test]
fn every_stats_page_shows_the_figures_the_json_reports_at_both_sizes_by_both_input_paths() -> Result
{
    let sandbox = support::sandbox()?;
    // No observer writes the factory report that the seeded deliveries make due.
    sandbox.hold_observer()?;
    let root = sandbox.path();
    let expected = seed(root)?;
    let json = cli(root, "alpha", &["stats", "--all"])?;
    let report = &json["data"]["report"];
    let total = &report["total"];
    let per_task = format!(
        "{}× {}",
        total["tasks"],
        dollars(total["per_task"]["cost_microusd"].as_i64().unwrap())
    );
    let cost = format!(
        "Cost: {} · {}/task",
        dollars(total["total"]["cost_microusd"].as_i64().unwrap()),
        dollars(total["per_task"]["cost_microusd"].as_i64().unwrap())
    );
    let usage = format!(
        "Instance usage: {} calls",
        report["summary"]["usage"]["calls"]
    );
    assert_eq!(total["tasks"], expected.delivered);
    let stops = report["payoff"]["stops_paying_off_at"].as_i64().unwrap();
    // The page, a figure it must show, and a second one.
    let pages: [(&str, &[&str]); 10] = [
        (
            "Totals",
            &[
                &usage,
                &format!("all projects · {} delivered", expected.delivered),
            ],
        ),
        ("Project", &[&per_task, &cost, "alpha", "delta"]),
        ("Model", &["execution · c", "review · clau"]),
        ("Category", &["feature", "bugfix", "(no category)"]),
        ("Version", &["0.90.0", "0.91.0"]),
        ("Prompt", &["a0a0a0a0a0a0", "a1a1a1a1a1a1", "none"]),
        ("Week", &["2026-W41", "2026-W46"]),
        ("Sinks", &["execution turns", "check full", "owner wait"]),
        (
            "Causes",
            &[
                "task_defect · check",
                "flaky_test · check",
                "environment · check",
            ],
        ),
        ("Rounds", &["Payoff", &format!("stops at {stops}")]),
    ];
    for (cols, rows) in SIZES {
        for mouse in [false, true] {
            let mut t = open(root, "beta", cols, rows)?;
            t.screen("Current", |s| s.contains("Task brief"))?;
            // Projects opens the figures of every project.
            if mouse {
                t.click("0 Projects")?;
            } else {
                t.send("0")?;
            }
            t.screen("Projects", |s| s.contains(" Projects ·"))?;
            open_stats(&mut t, mouse)?;
            for (index, (label, figures)) in pages.iter().enumerate() {
                if index > 0 {
                    if mouse {
                        let next = pages.get(index + 1).map_or("", |next| next.0);
                        t.click(format!("{label} {next}").trim_end())?;
                    } else {
                        t.send("\x1b[C")?;
                    }
                }
                let screen = t.screen(label, |s| s.contains(&format!("╭ {label} · 1 /")))?;
                for figure in *figures {
                    assert!(
                        screen.contains(figure),
                        "{label} page lacks {figure:?}:\n{screen}"
                    );
                }
                crate::support::record(&format!("STATS {}", label.to_uppercase()), mouse, &screen);
            }
            t.send("q")?;
        }
    }
    Ok(())
}

/// Two reports of the factory as the planner and ktask record them: one written, with a trap,
/// a filed improvement and a measured effect, and one that failed.
fn seed_reports(root: &Path) -> Result {
    let db = Database::open_in(&state(root))?;
    let c = db.connection();
    // A task of beta that is still open becomes the improvement the report filed.
    let (task, project): (i64, i64) = c.query_row(
        "SELECT id, project_id FROM tasks WHERE lifecycle='ready' AND project_id=2 ORDER BY id LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    c.execute(
        "UPDATE task_revisions SET title='[factory report #1] Checks rerun unchanged work' WHERE task_id=?1",
        [task],
    )?;
    c.execute(
        "INSERT INTO factory_reports(id,state,delivered,created_at_ms,planner,summary,changes,omitted)
         VALUES (1,'ready',150,?1,'codex/planning','Checks dominate: 20m of every task goes to them.','First report: nothing to compare with.','Not filed, no measured figure: Invented problem')",
        [BASE_MS],
    )?;
    c.execute(
        "INSERT INTO factory_reports(id,state,delivered,created_at_ms,error) VALUES (2,'failed',175,?1,'factory report provider failed: fixture planner refused')",
        [BASE_MS + WEEK_MS],
    )?;
    c.execute(
        "INSERT INTO factory_report_traps(report_id,rank,source,title,lost_ms,cost_microusd,evidence)
         VALUES (1,1,'sink:check full','Checks dominate',1200000,NULL,'check full is the biggest sink')",
        [],
    )?;
    c.execute(
        "INSERT INTO factory_improvements(task_id,report_id,project_id,metric,baseline,baseline_tasks,expected,target)
         VALUES (?1,1,?2,'checks',120000,44,'checks fall',60000)",
        params![task, project],
    )?;
    c.execute(
        "INSERT INTO factory_report_effects(report_id,task_id,verdict,measured,measured_tasks,note,proposal)
         VALUES (1,?1,'not_moved',118000,5,'Task #1 check time per task: 2m 00s before, 1m 58s over the 5 tasks since: did not move.','Revert the change of task #1, or replace it with another: it left check time where it was.')",
        [task],
    )?;
    Ok(())
}

#[test]
fn factory_reports_are_listed_and_readable_on_the_totals_page_by_both_input_paths() -> Result {
    let sandbox = support::sandbox()?;
    // No observer writes the factory report that the seeded deliveries make due.
    sandbox.hold_observer()?;
    let root = sandbox.path();
    seed(root)?;
    seed_reports(root)?;
    // The CLI lists the same two reports, newest first.
    let list = cli(root, "alpha", &["report", "list"])?;
    assert_eq!(list["data"]["reports"].as_array().unwrap().len(), 2);
    assert_eq!(list["data"]["reports"][0]["state"], "failed");
    assert_eq!(list["data"]["next_at"], 200);
    let shown = cli(root, "alpha", &["report", "show", "1"])?;
    assert_eq!(
        shown["data"]["report"]["traps"][0]["title"],
        "Checks dominate"
    );
    for (cols, rows) in SIZES {
        for mouse in [false, true] {
            let mut t = open(root, "alpha", cols, rows)?;
            t.screen("Current", |s| s.contains(" alpha : "))?;
            open_stats(&mut t, mouse)?;
            // The last row of the list is the newest report's last part; the rows above it
            // are read in turn, by keys or by clicking them.
            let rows_down = [
                ("Report #2", "failed report"),
                ("Report #1", "report"),
                ("#1 traps", "traps"),
                ("#1 filed", "filed"),
                ("#1 payoff", "payoff"),
            ];
            if mouse {
                t.click("Factory repo")?;
            } else {
                t.send("\x1b[F")?;
                t.send("kkkkk")?;
            }
            let overview = t.screen("factory reports", |s| s.contains("╭ Factory reports "))?;
            assert!(overview.contains("1 + 1 failed"), "{overview}");
            crate::support::record("STATS FACTORY REPORTS", mouse, &overview);
            for (name, part) in rows_down {
                if mouse {
                    t.click(name)?;
                } else {
                    t.send("j")?;
                }
                let screen = t.screen(part, |s| s.contains(&format!("╭ {} ", name.trim())))?;
                let wanted = match part {
                    "failed report" => "refused",
                    "report" => "First report",
                    "traps" => "Checks dominate",
                    "filed" => "Checks rerun",
                    _ => "did not move",
                };
                assert!(
                    screen.contains(wanted),
                    "{name} lacks {wanted:?}:\n{screen}"
                );
                crate::support::record(
                    &format!("STATS FACTORY {}", part.to_uppercase()),
                    mouse,
                    &screen,
                );
            }
            t.send("q")?;
        }
    }
    Ok(())
}
