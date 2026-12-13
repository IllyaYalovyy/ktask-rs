//! The ops role through the real binary: a fake `claude`, the default ops model, beside the
//! fake `codex` of every other role.
use super::*;

const SENTENCE: &str =
    "The remediator could not check missing-runtime-tool: resume when it answers.";
const OUTAGE: &str = "The provider answered 503 three times; ktask starts a fresh attempt.";
/// The fault itself: the raw text behind the sentence.
const RAW: &str = "remediator transport lost";

const OPS: &str = r#"#!/bin/sh
prompt=$(cat)
printf '%s\n--- end ---\n' "$prompt" >> "$HOME/ops-prompts"
printf '{"type":"system","subtype":"init","session_id":"ops-%s"}\n' "$$"
reply() {
 printf '{"type":"result","subtype":"success","is_error":false,"result":"","structured_output":%s,"total_cost_usd":0.0001,"usage":{"input_tokens":10,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":5}}\n' "$1"
 exit 0
}
case "$prompt" in
 *"Tag each record below"*)
  # One cause for each record, chosen by the kind of record the prompt names.
  items=$(printf '%s\n' "$prompt" | sed -n 's/^Record \([0-9]*\) \[\([a-z]*\)\]$/\1 \2/p' | {
   sep=""
   while read -r number source; do
    case "$source" in
     check) cause=flaky_test;;
     blocker) cause=scope;;
     remediation) cause=prerequisite;;
     attempt) cause=task_defect;;
     *) cause=environment;;
    esac
    printf '%s{"record":%s,"cause":"%s","reason":"Ops read the %s evidence."}' "$sep" "$number" "$cause" "$source"
    sep=","
   done
  })
  reply "{\"causes\":[$items]}";;
 *"Say in one plain sentence"*"upstream connect error"*)
  reply '{"sentence":"OUTAGE"}';;
 *"Say in one plain sentence"*) reply '{"sentence":"SENTENCE"}';;
 *"A routine case is about to go to a stronger model"*)
  if [ -f "$HOME/ops-settles" ]; then
   rm -f "$HOME/provider-is-down" "$HOME/hook-is-down"
   reply '{"settle":true,"evidence":"The output shows the cause is gone","reading":"Nothing in the work caused this."}'
  fi
  reply '{"settle":false,"evidence":"","reading":"The output does not settle it."}';;
 *"Halt this one"*) reply '{"action":"stop","sentence":"The owner wants the task stopped."}';;
esac
reply '{"action":"none","sentence":"That is not something ops does."}'
"#;

/// The fixture's `codex`, keeping every prompt it is given and failing the executor while the
/// provider is down.
const CODEX: &str = r#"#!/bin/sh
case "$*" in
 *"-m execution"*)
  if [ -f "$HOME/provider-is-down" ]; then echo 'upstream connect error: 503' >&2; exit 1; fi;;
 *"-m remediation"*)
  if [ -f "$HOME/remediator-is-down" ]; then echo 'remediator transport lost' >&2; exit 1; fi;;
esac
tee -a "$HOME/codex-prompts" | "$(dirname "$0")/codex-fixture" "$@"
"#;

fn project(mode: &str) -> Result<Fixture> {
    let f = Fixture::new()?;
    f.provider(mode)?;
    let bin = f.scratch.path().join("bin");
    fs::rename(bin.join("codex"), bin.join("codex-fixture"))?;
    support::write_executable(&bin.join("codex"), CODEX)?;
    support::write_executable(
        &bin.join("claude"),
        OPS.replace("SENTENCE", SENTENCE).replace("OUTAGE", OUTAGE),
    )?;
    f.no_planner()?;
    Ok(f)
}

fn install_tool(f: &Fixture) -> Result {
    support::write_executable(
        &f.scratch.path().join("bin/missing-runtime-tool"),
        b"#!/bin/sh\necho 'runtime-tool 1.2.3'\n",
    )?;
    Ok(())
}

fn mark(f: &Fixture, name: &str) -> Result {
    Ok(fs::write(f.scratch.path().join(name), "")?)
}

fn read(f: &Fixture, name: &str) -> String {
    fs::read_to_string(f.scratch.path().join(name)).unwrap_or_default()
}

fn text(f: &Fixture, args: &[&str]) -> Result<String> {
    let output = f.process().args(args).output()?;
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn remediator_turns(f: &Fixture) -> usize {
    read(f, "provider-network")
        .lines()
        .filter(|line| line.starts_with("remediation "))
        .count()
}

/// What ops recorded besides summaries, as Activity shows it.
fn activity(f: &Fixture) -> Result<Vec<String>> {
    let db = f.db()?;
    let mut query = db
        .connection()
        .prepare("SELECT message FROM events WHERE kind GLOB 'ops.*' ORDER BY id")?;
    let rows = query.query_map([], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A task paused on a fault: nothing could check the tool it asked for.
fn paused() -> Result<Fixture> {
    let f = project("dependency-request")?;
    mark(&f, "remediator-is-down")?;
    f.add("Wait for a runtime tool")?;
    f.ok(&["run"])?;
    Ok(f)
}

#[test]
fn ops_is_configured_like_any_role_and_starts_on_the_cheapest_model() -> Result {
    let f = Fixture::new()?;
    let ops = |f: &Fixture| -> Result<Value> {
        let effective = f.ok(&["profile", "effective"])?;
        let roles = effective["roles"].as_array().ok_or("no roles")?;
        let ops = roles.iter().find(|role| role["role"] == "ops");
        Ok(ops.ok_or("no ops role")?.clone())
    };
    let built_in = ops(&f)?;
    assert_eq!(built_in["model"]["provider"], "claude", "{built_in}");
    assert_eq!(built_in["model"]["model"], "haiku", "{built_in}");
    assert_eq!(built_in["source"]["layer"], "user_defaults");

    f.ok(&[
        "profile",
        "create",
        "Local",
        "--model",
        "ops=opencode/vendor/small",
    ])?;
    f.ok(&["profile", "select", "Local"])?;
    assert_eq!(ops(&f)?["model"]["provider"], "opencode");
    // Any provider and model name is taken as given.
    f.ok(&[
        "model-default",
        "ops",
        "--provider",
        "codex",
        "--model",
        "any-name",
    ])?;
    let own = ops(&f)?;
    assert_eq!(own["model"]["model"], "any-name", "{own}");
    assert_eq!(own["source"]["layer"], "project");
    Ok(())
}

#[test]
fn what_needs_the_owner_reads_as_one_sentence_with_the_raw_text_one_flag_away() -> Result {
    let f = paused()?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["state"], "paused", "{task}");
    assert_eq!(task["attempts"][0]["summary"], SENTENCE);

    for args in [&["show", "1"][..], &["current"]] {
        let shown = text(&f, args)?;
        assert!(shown.contains(SENTENCE), "{shown}");
        assert!(shown.contains("(ops summary)"), "{shown}");
        assert!(shown.contains("ktask show 1 --raw"), "{shown}");
    }
    assert!(text(&f, &["list"])?.contains(SENTENCE));
    for args in [&["show", "1", "--raw"][..], &["current", "--raw"]] {
        let raw = text(&f, args)?;
        assert!(raw.contains(RAW), "{raw}");
    }
    // Ops is asked about the missing tool only once, and its call is counted.
    f.process().args(["run"]).output()?;
    assert_eq!(
        read(&f, "ops-prompts")
            .matches("Say in one plain sentence")
            .count(),
        1
    );
    let calls: i64 = f.db()?.connection().query_row(
        "SELECT count(*) FROM model_calls WHERE role='ops' AND state='succeeded' AND input_tokens=10",
        [],
        |row| row.get(0),
    )?;
    // One summary, and a call per batch of records tagged with a cause.
    let tagging = read(&f, "ops-prompts")
        .matches("Tag each record below")
        .count();
    assert_eq!(calls, 1 + i64::try_from(tagging)?);
    // A missing tool leaves ops nothing to settle.
    assert!(!read(&f, "ops-prompts").contains("A routine case"));
    Ok(())
}

#[test]
fn ops_settles_a_routine_case_on_stated_evidence_instead_of_the_remediator() -> Result {
    let f = project("dependency-request")?;
    install_tool(&f)?;
    mark(&f, "ops-settles")?;
    f.add("Use a tool that is already installed")?;
    f.ok(&["run"])?;

    assert_eq!(f.ok(&["show", "1"])?["state"], "done");
    assert_eq!(remediator_turns(&f), 0);
    let activity = activity(&f)?;
    assert_eq!(
        activity,
        [
            "Ops settled: Nothing in the work caused this. · Evidence: The output shows the cause is gone · AI claude/haiku"
        ]
    );
    Ok(())
}

#[test]
fn an_uncertain_case_goes_to_the_remediator_unchanged_with_the_ops_reading() -> Result {
    let f = project("dependency-request")?;
    install_tool(&f)?;
    f.add("Use a tool that ops is unsure of")?;
    f.ok(&["run"])?;

    assert_eq!(f.ok(&["show", "1"])?["state"], "done");
    assert_eq!(remediator_turns(&f), 1);
    let prompts = read(&f, "codex-prompts");
    let remediator = prompts
        .split("Resolve this execution blocker as the task's remediator")
        .nth(1)
        .ok_or("no remediator prompt")?;
    assert!(
        remediator.contains("Current probe output: OK:"),
        "{remediator}"
    );
    assert!(
        remediator.contains(
            "Ops reading (a small model's first look; verify it): The output does not settle it."
        ),
        "{remediator}"
    );
    assert_eq!(
        activity(&f)?,
        ["Ops passed on: The output does not settle it. · AI claude/haiku"]
    );
    Ok(())
}

#[test]
fn a_failure_outside_the_work_is_retried_once_on_ops_evidence() -> Result {
    let f = project("normal")?;
    mark(&f, "provider-is-down")?;
    mark(&f, "ops-settles")?;
    f.add("Survive a provider outage")?;
    f.process().args(["run"]).output()?;

    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["state"], "done", "{task}");
    // The failed attempt keeps its record; the next one repeats the work without the
    // remediator it would have opened with.
    assert_eq!(task["attempts"][0]["state"], "failed");
    assert_eq!(task["attempts"][1]["state"], "succeeded");
    assert_eq!(remediator_turns(&f), 0);
    assert!(activity(&f)?[0].starts_with("Ops settled: "));
    Ok(())
}

#[test]
fn a_delivery_stop_ops_can_retry_never_reaches_the_remediator() -> Result {
    let f = project("normal")?;
    mark(&f, "hook-is-down")?;
    mark(&f, "ops-settles")?;
    support::write_executable(
        &f.root.join(".git/hooks/pre-commit"),
        b"#!/bin/sh\nif [ -f \"$HOME/hook-is-down\" ]; then echo 'network is unreachable'; exit 1; fi\n",
    )?;
    f.add("Commit past a hook outage")?;
    f.process().args(["run"]).output()?;

    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["state"], "done", "{task}");
    assert_eq!(remediator_turns(&f), 0);
    assert!(!read(&f, "codex-prompts").contains("Can the supervisor reasonably resolve"));
    assert!(activity(&f)?[0].starts_with("Ops settled: "));
    Ok(())
}

#[test]
fn a_retry_that_did_not_help_goes_to_the_remediator() -> Result {
    let f = project("normal")?;
    mark(&f, "ops-settles")?;
    // Unlike an outage, this hook keeps failing.
    support::write_executable(
        &f.root.join(".git/hooks/pre-commit"),
        b"#!/bin/sh\necho 'release manifest rejected'\nexit 1\n",
    )?;
    f.add("Commit past a hook that always fails")?;
    f.process().args(["run"]).output()?;

    assert!(read(&f, "codex-prompts").contains("Can the supervisor reasonably resolve"));
    let settled: i64 = f.db()?.connection().query_row(
        "SELECT count(*) FROM ops_records WHERE kind='settled' AND subject GLOB 'retry:recovery:*'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(settled, 1);
    Ok(())
}

#[test]
fn ops_grants_a_progressing_check_its_one_bounded_raise() -> Result {
    let f = project("check-timeout")?;
    mark(&f, "ops-settles")?;
    f.add("Finish a progressing verification")?;
    // The first run of the suite reports progress, then has run for longer than its limit
    // on the guardian's fixture clock; the run after the raise finishes at once.
    let suite = format!(
        "/usr/bin/printf 'suite started\\n'; if [ ! -f \"$HOME/suite-slow\" ]; then : > \"$HOME/suite-slow\"; {}; exec sleep infinity; fi; test -f result.txt",
        check_ran(1300)
    );
    f.ok(&[
        "check-set",
        "build",
        "--command",
        &suite,
        "--timeout-ms",
        "1000",
    ])?;
    f.process()
        .env(CHECK_CLOCK.0, CHECK_CLOCK.1)
        .args(["run"])
        .output()?;

    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["state"], "done", "{task}");
    assert_eq!(remediator_turns(&f), 0);
    let activity = activity(&f)?;
    assert!(
        activity
            .iter()
            .any(|line| line.starts_with("Ops settled: ")),
        "{activity:?}"
    );
    Ok(())
}

#[test]
fn an_owner_stop_request_is_carried_out_as_ops_and_nothing_else_is() -> Result {
    let f = paused()?;
    let refused = f
        .process()
        .args(["ops", "Make the result prettier"])
        .output()?;
    assert_eq!(refused.status.code(), Some(4), "{refused:?}");
    assert_eq!(f.ok(&["show", "1"])?["state"], "paused");

    let done = f.ok(&["ops", "Halt this one, please"])?;
    assert_eq!(done["action"], "stop", "{done}");
    assert_eq!(done["id"], 1);
    assert_eq!(f.ok(&["show", "1"])?["state"], "pending");
    // The command ran with the owner's words, attributed to an AI, not to the owner.
    let task = f.ok(&["show", "1"])?;
    let ended = task["attempts"][0]["outcome"].as_str().unwrap_or_default();
    assert!(
        ended.contains("Owner request: Halt this one, please"),
        "{task}"
    );
    let as_owner: i64 = f.db()?.connection().query_row(
        "SELECT count(*) FROM owner_interventions WHERE action='stop'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(as_owner, 0);
    let activity = activity(&f)?;
    assert!(
        activity[0].starts_with("Ops declined: That is not something ops does."),
        "{activity:?}"
    );
    assert!(
        activity[1].starts_with("Ops acted: Stop task #1. ")
            && activity[1].contains("Evidence: Owner request: Halt this one, please"),
        "{activity:?}"
    );

    // The state machine, not ops, says what the stopped task allows.
    let again = f.process().args(["ops", "Halt this one"]).output()?;
    assert_eq!(again.status.code(), Some(4), "{again:?}");
    Ok(())
}

/// Both sizes by both input paths, each on its own project.
fn terminals(
    project: fn() -> Result<Fixture>,
    mut inspect: impl FnMut(&mut Terminal, bool, bool) -> Result,
) -> Result {
    for (cols, rows) in [(70, 22), (140, 40)] {
        for mouse in [false, true] {
            let f = project()?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            t.screen("navigation ready", |s| s.contains("2 Queue"))?;
            inspect(&mut t, mouse, cols >= 100)?;
            t.send("q\r")?;
            t.finish()?;
        }
    }
    Ok(())
}

fn open_view(t: &mut Terminal, mouse: bool, tab: &str) -> Result {
    if mouse {
        t.click(tab)
    } else {
        t.send(&tab[..1])
    }
}

#[test]
fn current_and_queue_show_the_sentence_and_ask_ops_stops_the_task() -> Result {
    terminals(paused, |t, mouse, wide| {
        let screen = t.screen("summary on Current", |s| s.contains("(ops summary)"))?;
        let (_, activity) = screen.split_once("╭ Activity ").unwrap();
        for text in ["execution:", "fixture tool:", "command not found"] {
            assert!(activity.contains(text), "{screen}");
        }
        support::record("OPS SUMMARY ON CURRENT", mouse, &screen);
        press(t, mouse, "! Full text", "!")?;
        let screen = t.screen("full text", |s| {
            s.contains("Full text · #1") && s.contains("transport lost")
        })?;
        support::record("OPS FULL TEXT", mouse, &screen);
        press(t, mouse, "Close", "\x1b")?;
        t.screen("full text closed", |s| !s.contains("Full text · #1"))?;

        open_view(t, mouse, "2 Queue")?;
        t.screen("Queue", |s| s.contains("execution order"))?;
        if !wide {
            press(t, mouse, "Enter Details", "\r")?;
        }
        let screen = t.screen("summary in Queue details", |s| s.contains("(ops summary)"))?;
        support::record("OPS SUMMARY IN QUEUE DETAILS", mouse, &screen);
        if !wide {
            press(t, mouse, "Close", "\x1b")?;
            t.screen("details closed", |s| !s.contains("(ops summary)"))?;
        }
        open_view(t, mouse, "1 Current")?;
        t.screen("back on Current", |s| {
            s.contains("Workflow") && s.contains("(ops summary)")
        })?;

        press(t, mouse, "O Ask ops", "O")?;
        t.screen("request form", |s| s.contains("Ask ops · #1"))?;
        t.send("Halt this one")?;
        let screen = t.screen("request typed", |s| s.contains("Halt this one"))?;
        support::record("OPS REQUEST", mouse, &screen);
        press(t, mouse, "Ask", "\r")?;
        let screen = t.screen("ops stopped the task", |s| {
            s.contains("Ops: ") && s.contains("back to Pending")
        })?;
        support::record("OPS STOPPED THE TASK", mouse, &screen);
        Ok(())
    })
}

/// A finished task whose first attempt failed outside the work.
fn recovered() -> Result<Fixture> {
    let f = project("normal")?;
    mark(&f, "provider-is-down")?;
    mark(&f, "ops-settles")?;
    f.add("Survive a provider outage")?;
    f.process().args(["run"]).output()?;
    Ok(f)
}

#[test]
fn history_shows_the_sentence_with_the_raw_text_one_key_away() -> Result {
    terminals(recovered, |t, mouse, wide| {
        open_view(t, mouse, "3 History")?;
        t.screen("History", |s| {
            s.contains("closed tasks") && s.contains("Survive a")
        })?;
        if !wide {
            press(t, mouse, "Enter Details", "\r")?;
        }
        // The narrow details wrap the sentence wherever the width falls.
        let screen = t.screen("summary in History", |s| {
            s.contains("Attempt 1: The provider answered")
        })?;
        support::record("OPS SUMMARY IN HISTORY", mouse, &screen);
        if !wide {
            press(t, mouse, "Close", "\x1b")?;
            t.screen("details closed", |s| !s.contains("Attempt 1: The provider"))?;
        }
        press(t, mouse, "! Full text", "!")?;
        let screen = t.screen("full text from History", |s| {
            s.contains("Full text · #1") && s.contains("upstream connect error")
        })?;
        support::record("OPS FULL TEXT IN HISTORY", mouse, &screen);
        press(t, mouse, "Close", "\x1b")?;
        t.screen("full text closed", |s| !s.contains("Full text · #1"))
            .map(drop)
    })
}

/// Every tagged record of the project as `(source, cause)`, oldest first.
fn causes(f: &Fixture) -> Result<Vec<(String, String, String, String)>> {
    let db = f.db()?;
    let mut query = db
        .connection()
        .prepare("SELECT source,cause,reason,author FROM failure_causes ORDER BY id")?;
    let rows = query.query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn count_of<'a>(shown: &'a Value, source: &str) -> Vec<&'a Value> {
    shown["causes"]
        .as_array()
        .map(|all| all.iter().filter(|c| c["source"] == source).collect())
        .unwrap_or_default()
}

#[test]
fn ops_tags_a_failed_check_a_remediation_turn_and_the_failed_attempt() -> Result {
    let f = project("normal")?;
    f.ok(&["check-set", "build", "--command", "exit 7"])?;
    f.add("A check that always fails")?;
    let failed = f.process().args(["run"]).output()?;
    assert_eq!(failed.status.code(), Some(4));

    let shown = f.ok(&["show", "1"])?;
    for (source, cause) in [
        ("check", "flaky_test"),
        ("remediation", "prerequisite"),
        ("attempt", "task_defect"),
    ] {
        let found = count_of(&shown, source);
        assert!(!found.is_empty(), "no {source} cause in {shown}");
        for tagged in found {
            assert_eq!(tagged["cause"], cause, "{tagged}");
            assert_eq!(tagged["reason"], format!("Ops read the {source} evidence."));
            assert_eq!(tagged["author"], "claude/haiku");
        }
    }
    // The tagged record's own time and cost are what is lost.
    let step_cost: i64 = f.db()?.connection().query_row(
        "SELECT coalesce(sum(cost_microusd),0) FROM model_calls c JOIN failure_causes f ON f.step_id=c.step_id
         WHERE f.source='remediation'",
        [],
        |row| row.get(0),
    )?;
    let remediation_cost: i64 = count_of(&shown, "remediation")
        .iter()
        .map(|c| c["cost_microusd"].as_i64().unwrap_or(0))
        .sum();
    assert_eq!(remediation_cost, step_cost);
    assert!(
        text(&f, &["show", "1"])?
            .contains("Cause: flaky_test (check) · Ops read the check evidence.")
    );

    // Every failed check, remediation turn and failed attempt is tagged, each once.
    let taggable: i64 = f.db()?.connection().query_row(
        "SELECT (SELECT count(*) FROM attempt_steps WHERE (role='check' AND state='failed') OR role='remediation')
              + (SELECT count(*) FROM attempts WHERE state='failed')",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(causes(&f)?.len() as i64, taggable);

    let stats = f.ok(&["stats"])?;
    let totals = stats["causes"].as_array().ok_or("no causes in stats")?;
    assert_eq!(
        totals
            .iter()
            .map(|c| c["cause"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "task_defect",
            "unrelated_test",
            "flaky_test",
            "environment",
            "login_or_limit",
            "protocol",
            "scope",
            "prerequisite",
            "unknown"
        ]
    );
    let of = |name: &str| totals.iter().find(|c| c["cause"] == name).unwrap();
    assert_eq!(of("task_defect")["by_source"]["attempt"]["records"], 1);
    assert_eq!(
        of("flaky_test")["records"].as_u64().unwrap() as usize,
        count_of(&shown, "check").len()
    );
    assert_eq!(
        of("prerequisite")["by_source"]["remediation"]["records"],
        count_of(&shown, "remediation").len()
    );
    assert_eq!(of("unknown")["records"], 0);
    assert!(text(&f, &["stats"])?.contains("flaky_test: check ×"));
    Ok(())
}

#[test]
fn ops_tags_a_blocker_the_review_and_final_judge_raised() -> Result {
    let f = project("review-critical")?;
    f.add("A reviewed task")?;
    f.ok(&["edit", "1", "--attempt-limit", "1"])?;
    let failed = f.process().args(["run"]).output()?;
    assert_eq!(failed.status.code(), Some(4));
    let shown = f.ok(&["show", "1"])?;
    let blockers = count_of(&shown, "blocker");
    assert!(!blockers.is_empty(), "{shown}");
    for blocker in blockers {
        assert_eq!(blocker["cause"], "scope", "{blocker}");
        assert_eq!(blocker["reason"], "Ops read the blocker evidence.");
        assert!(
            blocker["step"].is_i64() && blocker["lost_ms"].is_i64(),
            "{blocker}"
        );
    }
    let stats = f.ok(&["stats"])?;
    let scope = stats["causes"]
        .as_array()
        .and_then(|all| all.iter().find(|c| c["cause"] == "scope"))
        .ok_or("no scope")?;
    assert!(scope["by_source"]["blocker"]["records"].as_i64().unwrap() >= 1);
    Ok(())
}

#[test]
fn a_record_ops_cannot_tag_is_unknown_and_never_stops_work() -> Result {
    let f = project("normal")?;
    // No ops model can answer: its provider is not installed.
    fs::remove_file(f.scratch.path().join("bin/claude"))?;
    f.ok(&["check-set", "build", "--command", "exit 7"])?;
    f.add("A check that always fails")?;
    let failed = f.process().args(["run"]).output()?;
    assert_eq!(failed.status.code(), Some(4), "work was not stopped");
    let tagged = causes(&f)?;
    assert!(!tagged.is_empty());
    for (_, cause, reason, author) in &tagged {
        assert_eq!(cause, "unknown");
        assert_eq!(reason, "No ops model could be asked.");
        assert_eq!(author, "ktask");
    }
    assert_eq!(f.ok(&["show", "1"])?["causes"][0]["cause"], "unknown");
    Ok(())
}
