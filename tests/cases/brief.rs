//! The task brief through the real binary: a fake `claude` writes it as ops, and the fake
//! `codex` of every other role keeps each prompt and session it is given.
use super::{
    discussion::{close, fill_topic, open, post},
    *,
};

/// Briefs the newest message as "- <its last line> (#N)".
const OPS: &str = r##"#!/bin/sh
prompt=$(cat)
printf '{"type":"system","subtype":"init","session_id":"ops-%s"}\n' "$$"
reply() {
 printf '{"type":"result","subtype":"success","is_error":false,"result":"","structured_output":%s,"total_cost_usd":0.0001,"usage":{"input_tokens":10,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":5}}\n' "$1"
 exit 0
}
case "$prompt" in
 *"Rewrite the brief of a task"*)
  if [ -f "$HOME/ops-fails" ]; then exit 1; fi
  id=$(printf '%s\n' "$prompt" | sed -n 's/^#\([0-9]*\) · .*/\1/p' | tail -n 1)
  wish=$(printf '%s\n' "$prompt" | tail -n 1)
  rule=
  if [ -f "$HOME/ops-guidance" ]; then
   rule="{\"message\":$id,\"topic\":\"commit-subjects\",\"title\":\"Commit subjects\",\"applicability\":\"Every commit of this project\",\"guidance\":\"$wish\",\"reusable_because\":\"The owner states it as a standing rule.\"}"
  fi
  reply "{\"brief\":\"- $wish (#$id)\",\"guidance\":[$rule]}";;
esac
reply '{"sentence":"Nothing more to say."}'
"##;

/// The fixture's `codex`, keeping every turn's prompt and session. A turn of a model with a
/// `hold-` file announces its session and waits for the file to go.
const CODEX: &str = r##"#!/bin/sh
model=
session=new
previous=
for argument in "$@"; do
 case "$previous" in -m) model=$argument;; resume) session=$argument;; esac
 previous=$argument
done
printf '%s %s\n' "$model" "$session" >> "$HOME/turns"
turn="$HOME/turn-$model-$(grep -c "^$model " "$HOME/turns")"
cat > "$turn"
if [ -f "$HOME/hold-$model" ]; then
 printf '{"type":"thread.started","thread_id":"held-%s"}\n' "$model"
 touch "$turn-holding"
 while [ -f "$HOME/hold-$model" ]; do sleep 0.05; done
fi
exec "$(dirname "$0")/codex-fixture" "$@" < "$turn"
"##;

fn project() -> Result<Fixture> {
    let f = Fixture::new()?;
    let bin = f.scratch.path().join("bin");
    fs::rename(bin.join("codex"), bin.join("codex-fixture"))?;
    support::write_executable(&bin.join("codex"), CODEX)?;
    support::write_executable(&bin.join("claude"), OPS)?;
    f.no_planner()?;
    f.add("Follow what the owner says")?;
    Ok(f)
}

fn path(f: &Fixture, name: &str) -> PathBuf {
    f.scratch.path().join(name)
}

fn read(f: &Fixture, name: &str) -> String {
    fs::read_to_string(path(f, name)).unwrap_or_default()
}

fn mark(f: &Fixture, name: &str) -> Result {
    Ok(fs::write(path(f, name), "")?)
}

fn say(f: &Fixture, text: &str) -> Result {
    f.ok(&["discussion", "1", "topic", "Wishes", text])?;
    Ok(())
}

fn holding(f: &Fixture, turn: &str) -> Result {
    support::eventually(&format!("{turn} holding"), || {
        Ok(path(f, &format!("turn-{turn}-holding"))
            .exists()
            .then_some(()))
    })
}

/// The sessions of `model`'s turns, in order: "new" or the one resumed.
fn sessions(f: &Fixture, model: &str) -> Vec<String> {
    read(f, "turns")
        .lines()
        .filter_map(|line| line.strip_prefix(&format!("{model} ")))
        .map(str::to_owned)
        .collect()
}

/// Role, state and brief version of every AI step.
fn steps(f: &Fixture) -> Result<Vec<(String, String, i64)>> {
    let db = f.db()?;
    let mut query = db.connection().prepare(
        "SELECT role,state,brief_version FROM attempt_steps WHERE role<>'check' ORDER BY id",
    )?;
    let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn step(role: &str, state: &str, brief: i64) -> (String, String, i64) {
    (role.into(), state.into(), brief)
}

#[test]
fn a_message_posted_mid_run_resumes_the_worker_and_reaches_reviewer_and_judge() -> Result {
    let f = project()?;
    mark(&f, "hold-execution")?;
    f.ok(&["run", "--background"])?;
    holding(&f, "execution-1")?;
    say(&f, "Keep the header row")?;
    holding(&f, "execution-2")?;
    fs::remove_file(path(&f, "hold-execution"))?;
    let task = f.wait_task_state("done")?;
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);

    assert_eq!(sessions(&f, "execution"), ["new", "held-execution"]);
    assert!(!read(&f, "turn-execution-1").contains("Task brief"));
    let resumed = read(&f, "turn-execution-2");
    for text in [
        "Task brief v1",
        "- Keep the header row (#1)",
        "The task brief changed while you were working",
    ] {
        assert!(resumed.contains(text), "missing {text}: {resumed}");
    }
    for role in ["review", "validation"] {
        let prompt = read(&f, &format!("turn-{role}-1"));
        assert!(prompt.contains("- Keep the header row (#1)"), "{prompt}");
    }
    assert_eq!(
        steps(&f)?,
        [
            step("execution", "interrupted", 0),
            step("execution", "succeeded", 1),
            step("review", "succeeded", 1),
            step("validation", "succeeded", 1),
        ]
    );
    f.shutdown()?;
    Ok(())
}

#[test]
#[ignore = "Flaky: the brief can change before the held validation session is recorded; see #681"]
fn a_review_given_against_an_older_brief_is_given_again() -> Result {
    let f = project()?;
    mark(&f, "hold-validation")?;
    f.ok(&["run", "--background"])?;
    holding(&f, "validation-1")?;
    // The review verdict is in; the final judge is reading.
    say(&f, "Reject unknown columns")?;
    fs::remove_file(path(&f, "hold-validation"))?;
    let task = f.wait_task_state("done")?;
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);

    assert_eq!(
        steps(&f)?,
        [
            step("execution", "succeeded", 0),
            step("review", "succeeded", 0),
            step("validation", "interrupted", 0),
            step("review", "succeeded", 1),
            step("validation", "succeeded", 1),
        ]
    );
    for turn in ["turn-review-2", "turn-validation-2"] {
        let prompt = read(&f, turn);
        assert!(prompt.contains("- Reject unknown columns (#1)"), "{prompt}");
    }
    assert_eq!(sessions(&f, "validation"), ["new", "held-validation"]);
    f.shutdown()?;
    Ok(())
}

#[test]
fn a_lens_review_is_resumed_mid_turn_and_given_again_once_it_is_stale() -> Result {
    let f = project()?;
    f.ok(&["edit", "1", "--lens", "security", "--lens", "concurrency"])?;
    mark(&f, "hold-review")?;
    mark(&f, "hold-validation")?;
    f.ok(&["run", "--background"])?;
    holding(&f, "review-1")?;
    say(&f, "Keep the header row")?;
    holding(&f, "review-2")?;
    fs::remove_file(path(&f, "hold-review"))?;
    holding(&f, "validation-1")?;
    say(&f, "Reject unknown columns")?;
    holding(&f, "validation-2")?;
    fs::remove_file(path(&f, "hold-validation"))?;
    f.wait_task_state("done")?;

    assert_eq!(sessions(&f, "review")[..2], ["new", "held-review"]);
    assert_eq!(
        steps(&f)?,
        [
            step("execution", "succeeded", 0),
            step("review", "interrupted", 0),
            step("review", "succeeded", 1),
            step("review", "succeeded", 1),
            step("validation", "interrupted", 1),
            step("review", "succeeded", 2),
            step("review", "succeeded", 2),
            step("validation", "succeeded", 2),
        ]
    );
    f.shutdown()?;
    Ok(())
}

/// A message that arrives after the final verdict, while the work is committed, still
/// reopens it: nothing is delivered on a verdict that did not read it.
#[test]
fn a_final_verdict_given_against_an_older_brief_is_rerun_before_acceptance() -> Result {
    let f = project()?;
    support::write_executable(
        &f.root.join(".git/hooks/pre-commit"),
        format!(
            "#!/bin/sh\ntest -f \"$HOME/said\" && exit 0\ntouch \"$HOME/said\"\nenv -u KTASK_WORKER_CALLBACK '{BIN}' --project '{}' discussion 1 topic Wishes 'One more thing' >/dev/null\n",
            f.root.display()
        ),
    )?;
    f.ok(&["run"])?;
    let task = f.wait_task_state("done")?;
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);

    assert_eq!(
        steps(&f)?,
        [
            step("execution", "succeeded", 0),
            step("review", "succeeded", 0),
            step("validation", "succeeded", 0),
            step("review", "succeeded", 1),
            step("validation", "succeeded", 1),
        ]
    );
    f.shutdown()?;
    Ok(())
}

#[test]
fn a_failed_brief_keeps_the_previous_one_and_the_messages_and_work_goes_on() -> Result {
    let f = project()?;
    say(&f, "Keep the header row")?;
    mark(&f, "ops-fails")?;
    say(&f, "Also sort the rows")?;

    let discussion = f.ok(&["discussion", "1"])?;
    assert_eq!(discussion["brief"]["version"], 2);
    assert_eq!(discussion["brief"]["text"], "- Keep the header row (#1)");
    assert_eq!(discussion["brief"]["note"], "the ops call failed");
    assert_eq!(
        discussion["topics"][1]["messages"][0]["body"],
        "Also sort the rows"
    );
    for args in [&["discussion", "1"][..], &["show", "1"]] {
        let shown = String::from_utf8(f.process().args(args).output()?.stdout)?;
        for text in [
            "Brief v2 · ops (AI claude/haiku)",
            "Not updated through #2: the ops call failed",
            "- Keep the header row (#1)",
        ] {
            assert!(shown.contains(text), "{args:?} missing {text}: {shown}");
        }
    }

    f.ok(&["run"])?;
    f.wait_task_state("done")?;
    for turn in ["turn-execution-1", "turn-review-1", "turn-validation-1"] {
        let prompt = read(&f, turn);
        for text in [
            "Task brief v2",
            "- Keep the header row (#1)",
            "Ops could not update the brief (the ops call failed)",
            "Also sort the rows",
        ] {
            assert!(prompt.contains(text), "{turn} missing {text}: {prompt}");
        }
    }
    f.shutdown()?;
    Ok(())
}

#[test]
fn the_remediator_and_the_planner_read_the_brief() -> Result {
    let f = project()?;
    let on = f
        .process()
        .args(["--json", "init", "--check-before-task", "on"])
        .output()?;
    assert!(matches!(on.status.code(), Some(0 | 4)));
    f.ok(&[
        "model-default",
        "planning",
        "--provider",
        "codex",
        "--model",
        "planning",
    ])?;
    say(&f, "Keep the header row")?;
    // The planner's answer is not what is under test, only what it is given.
    f.process().args(["queue-review"]).output()?;
    let planner = read(&f, "turn-planning-1");
    assert!(planner.contains("- Keep the header row (#1)"), "{planner}");

    // The starting checks fail and the worker finds no flaky test, so the remediator takes over.
    f.ok(&["run"])?;
    f.wait_task_state("done")?;
    let remediator = read(&f, "turn-remediation-1");
    assert!(
        remediator.contains("- Keep the header row (#1)"),
        "{remediator}"
    );
    assert_eq!(
        steps(&f)?[..2],
        [
            step("execution", "succeeded", 1),
            step("remediation", "succeeded", 1)
        ]
    );
    f.shutdown()?;
    Ok(())
}

#[test]
fn project_wide_guidance_from_the_owner_joins_the_knowledge_base_and_reverts() -> Result {
    let f = project()?;
    mark(&f, "ops-guidance")?;
    f.ok(&[
        "--actor-kind",
        "ai",
        "--actor",
        "worker",
        "discussion",
        "1",
        "topic",
        "Wishes",
        "An agent makes no project rules",
    ])?;
    let found = |query: &str| -> Result<Value> {
        Ok(f.ok(&["knowledge", "search", query])?["entries"].clone())
    };
    assert_eq!(found("agent")?, serde_json::json!([]));

    say(&f, "Write commit subjects in the imperative")?;
    let entries = found("imperative")?;
    let id = entries[0]["id"].as_str().ok_or("no entry")?.to_owned();
    let entry = f.ok(&["knowledge", "get", &id])?;
    assert_eq!(entry["status"], "active", "{entry}");
    assert_eq!(entry["provenance"]["author_kind"], "ai", "{entry}");
    assert_eq!(entry["provenance"]["author"], "ops claude/haiku", "{entry}");
    assert_eq!(entry["sources"][0]["locator"], "1/2", "{entry}");

    // A newer rule on the same topic replaces it, and reverting brings it back.
    say(&f, "Write commit subjects as short sentences")?;
    let newer = found("sentences")?[0]["id"]
        .as_str()
        .ok_or("no newer entry")?
        .to_owned();
    assert_eq!(found("imperative")?, serde_json::json!([]));
    f.ok(&[
        "knowledge",
        "revert",
        &newer,
        "--reason",
        "Not what I meant",
    ])?;
    assert_eq!(found("sentences")?, serde_json::json!([]));
    assert_eq!(found("imperative")?[0]["id"], id.as_str());
    f.ok(&["knowledge", "revert", &id, "--reason", "No rule at all"])?;
    assert_eq!(found("imperative")?, serde_json::json!([]));
    Ok(())
}

#[test]
fn pty_the_brief_tops_the_discussion_and_shows_in_task_details() -> Result {
    let f = project()?;
    let ready = f.scratch.snapshot()?;
    for (width, height) in [(70, 22), (140, 45)] {
        for mouse in [false, true] {
            ready.restore()?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            t.screen("new topic editor", |s| s.contains("Topic title"))?;
            fill_topic(&mut t, mouse, "Wishes", "Keep the header row")?;
            let briefed = t.still("ops briefs the new message", |s| {
                s.contains("Brief v1 · ops (AI claude/haiku)")
                    && s.contains("- Keep the header row (#1)")
                    && s.contains("owner")
            })?;
            support::record("discussion with a brief", mouse, &briefed);

            mark(&f, "ops-fails")?;
            t.send("Also sort the rows")?;
            post(&mut t, mouse)?;
            let behind = t.still("the failed brief says so", |s| {
                s.contains("Not updated through #2: the ops call failed")
                    && s.contains("- Keep the header row (#1)")
                    && s.contains("Also sort the rows")
            })?;
            // The failed call is the brief's note, never text written over the screen.
            assert!(!behind.contains("provider failed"), "{behind}");
            support::record("discussion with a brief left behind", mouse, &behind);
            press(&mut t, mouse, "Full brief", "\x02")?;
            let prompt = t.screen(
                "actors receive the previous brief and the uncovered reply",
                |s| {
                    s.contains("Task brief v2")
                        && s.contains("- Keep the header row (#1)")
                        && s.contains("#2 · owner · Wishes")
                        && s.contains("Also sort the rows")
                },
            )?;
            support::record("full agent brief after ops failed", mouse, &prompt);
            press(&mut t, mouse, "Back", "\x02")?;
            t.screen("returned to the discussion", |s| s.contains("[Send]"))?;
            close(&mut t, mouse)?;

            press(&mut t, mouse, "2 Queue", "2")?;
            t.screen("queue", |s| s.contains("Queue · 1 shown"))?;
            press(&mut t, mouse, "Enter Details", "\r")?;
            let details = t.still("task details with the brief", |s| {
                s.contains("Brief v2 · ops (AI claude/haiku)")
                    && s.contains("- Keep the header row (#1)")
            })?;
            support::record("task details with a brief", mouse, &details);
            t.send("\x1b")?;
            t.screen("details closed", |s| !s.contains("[Close]"))?;
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}
