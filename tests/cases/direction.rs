//! The final judge's direction call: replayed findings in the shape of ktask-rs #272, where
//! the same criterion fails on a new edge case each round, end in a redirect by round 3. The
//! worker follows the plan, the owner is asked when the better direction changes a
//! requirement, and nothing is remediated.
use super::{BIN, Fixture, Result, Running, Terminal, fs, press, support};
use serde_json::{Value, json};

const EVIDENCE: &str = "Criterion 1 was blocked again in every round, each time on a new edge case, and the parser grew each time.";
const PLAN: &str = "Drop the hand-written export parser. Use the csv crate, which already owns the format. Prove it with the existing export test on empty, single-row and quoted input.";
const REDIRECT_SUMMARY: &str = "Drop the hand-written export parser and use the csv crate.";
const QUESTION: &str = "Keep the legacy export format? The smaller alternative is the csv crate's default format, which costs one migration of the saved exports.";

fn improving(evidence: &str) -> Value {
    json!({"call": "improving", "evidence": evidence, "plan": null, "question": null})
}

fn verdict(summary: &str, repair: Option<&str>, passed: bool, direction: Value) -> String {
    json!({
        "outcome": if passed { "complete" } else { "changes_requested" },
        "summary": summary, "repair_summary": repair, "question": null,
        "criteria": [{"ordinal": 1, "passed": passed, "evidence": "result.txt"}],
        "findings": if passed { json!([]) } else {
            json!([{"severity": "critical", "description": summary, "task": null}])
        },
        "direction": direction,
    })
    .to_string()
}

fn provider_event(f: &Fixture, name: &str, content: &str) -> Result {
    let event = json!({"type":"item.completed","item":{"type":"agent_message","text":content}});
    Ok(fs::write(
        f.scratch.path().join(name),
        format!("{event}\n"),
    )?)
}

/// A judge that blocks criterion 1 on a new edge case in each of the first two verdicts and
/// calls them improving. Given the supervisor's repeat signal it redirects; given the plan
/// followed it accepts. `third` is what it says to the third verdict.
fn configure(f: &Fixture, third: Value) -> Result {
    let events = [
        (
            "done",
            verdict(
                "I wrote the export.",
                None,
                true,
                improving("Nothing blocks."),
            ),
        ),
        (
            "verdict-1",
            verdict(
                "Edge case one: the empty export drops its header.",
                Some("The empty export drops its header. Keep the header for an empty export."),
                false,
                improving("This is the first verdict; there is nothing to compare with."),
            ),
        ),
        (
            "verdict-2",
            verdict(
                "Edge case two: a quoted comma splits a field.",
                Some("A quoted comma splits a field. Keep quoted fields whole."),
                false,
                improving("One blocker was fixed and one new edge case appeared."),
            ),
        ),
        (
            "verdict-3",
            verdict(
                "Edge case three: a quoted newline splits a row.",
                Some(REDIRECT_SUMMARY),
                false,
                third,
            ),
        ),
        (
            "accept",
            verdict(
                "The csv crate meets the criterion.",
                None,
                true,
                improving("The redirect plan was followed and nothing blocks."),
            ),
        ),
    ];
    for (name, content) in events {
        provider_event(f, name, &content)?;
    }
    support::write_planner(
        &f.scratch.path().join("bin/codex"),
        br#"#!/bin/sh
set -eu
model=
while [ "$#" -gt 0 ]; do
    if [ "$1" = -m ]; then shift; model="$1"; fi
    shift
done
prompt=$(cat)
if [ "$model" = planning ]; then
    while [ -f "$HOME/hold-planner" ]; do sleep 0.02; done
    cat "$HOME/revision"
    echo '{"type":"turn.completed","usage":{}}'
    exit 0
fi
packet=$(printf '%s\n' "$prompt" | sed -n 's/^Read-only index directory: //p' | head -1)
scope=$(cat "$packet/workflow.txt")
printf '%s\n' "$model" >> "$HOME/calls"
case "$model" in
execution)
    case "$scope" in
    *'Redirect plan:'*)
        printf '%s' "$scope" > "$HOME/redirect-context"
        if [ ! -f "$HOME/resumed" ]; then
            touch "$HOME/redirect-started"
            until [ -f "$HOME/release-redirect" ]; do sleep 0.05; done
        fi
        printf 'csv crate\n' > result.txt
        touch "$HOME/plan-followed";;
    *)
        printf 'verified %s\n' "$(wc -l < "$HOME/calls")" > result.txt;;
    esac
    cat "$HOME/done";;
review)
    case "$scope" in
    *'Redirect plan:'*) printf '%s' "$scope" > "$HOME/review-context";;
    esac
    cat "$HOME/done";;
validation)
    printf '%s\n--- end of prompt ---\n' "$prompt" >> "$HOME/validation-prompts"
    if [ -f "$HOME/ask-first" ] && [ ! -f "$HOME/asked" ]; then
        touch "$HOME/asked"
        cat "$HOME/verdict-ask"
    elif [ -f "$HOME/ask-first" ]; then
        case "$prompt" in
        *'Human answer: keep the legacy format'*) cat "$HOME/accept";;
        *) cat "$HOME/verdict-ask";;
        esac
    elif [ -f "$HOME/plan-followed" ]; then
        cat "$HOME/accept"
    else
        count=$(cat "$HOME/validations" 2>/dev/null || echo 0)
        count=$((count + 1))
        printf '%s' "$count" > "$HOME/validations"
        case "$count" in
        1) cat "$HOME/verdict-1";;
        2) cat "$HOME/verdict-2";;
        *)
            case "$prompt" in
            *'criterion 1 was blocked in each of the last 2 verdicts'*) cat "$HOME/verdict-3";;
            *) cat "$HOME/verdict-2";;
            esac;;
        esac
    fi;;
*) exit 90;;
esac
printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":80,"cached_input_tokens":12,"output_tokens":20}}'
"#,
    )?;
    Ok(())
}

fn redirect() -> Value {
    json!({"call": "not_improving", "evidence": EVIDENCE, "plan": PLAN, "question": null})
}

fn release(f: &Fixture, name: &str) -> Result {
    Ok(fs::write(f.scratch.path().join(name), "")?)
}

fn wait_for(f: &Fixture, name: &str) -> Result {
    support::eventually(name, || {
        Ok(f.scratch.path().join(name).exists().then_some(()))
    })
}

fn read(f: &Fixture, name: &str) -> Result<String> {
    Ok(fs::read_to_string(f.scratch.path().join(name))?)
}

fn terminals(f: &Fixture, mut inspect: impl FnMut(&mut Terminal, bool) -> Result) -> Result {
    for (cols, rows) in [(70, 22), (140, 40)] {
        for mouse in [false, true] {
            let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            terminal.screen("navigation ready", |s| s.contains("2 Queue"))?;
            inspect(&mut terminal, mouse)?;
            terminal.send("q\r")?;
            terminal.finish()?;
        }
    }
    Ok(())
}

#[test]
fn the_same_criterion_failing_on_new_edge_cases_is_redirected_by_round_three() -> Result {
    let f = Fixture::new()?;
    configure(&f, redirect())?;
    f.add("Export every edge case")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    wait_for(&f, "redirect-started")?;

    // The worker received the redirect plan, with leave to replace its earlier code.
    let context = read(&f, "redirect-context")?;
    for expected in [
        "Redirect plan:",
        PLAN,
        EVIDENCE,
        "You may delete or replace your earlier code.",
        "repair round 3/10",
    ] {
        assert!(context.contains(expected), "{expected}: {context}");
    }
    // The third verdict was given the supervisor's repeat signal and the earlier calls.
    let prompts = read(&f, "validation-prompts")?;
    let third = prompts.split("--- end of prompt ---").nth(2).unwrap();
    for expected in [
        "Direction calls of earlier rounds of this task, oldest first:",
        "round 0 · improving: This is the first verdict",
        "round 1 · improving: One blocker was fixed",
        "criterion 1 was blocked in each of the last 2 verdicts",
    ] {
        assert!(third.contains(expected), "{expected}: {third}");
    }
    let first = prompts.split("--- end of prompt ---").next().unwrap();
    assert!(first.contains("Direction calls of earlier rounds: none; this is the first."));

    let task = f.ok(&["current"])?;
    let calls = task["attempts"][0]["direction_calls"].as_array().unwrap();
    let kinds: Vec<_> = calls
        .iter()
        .map(|call| {
            (
                call["round"].as_i64().unwrap(),
                call["call"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(kinds, [(0, "improving"), (1, "improving"), (2, "redirect")]);
    assert_eq!(calls[2]["plan"], PLAN);
    assert_eq!(calls[2]["evidence"], EVIDENCE);

    terminals(&f, |t, mouse| {
        let screen = t.screen("redirect on Current", |s| {
            s.contains("not improving, redirected")
                && s.contains("Redirect: Drop the hand-written")
                && s.contains("• Direction · round 2")
        })?;
        support::record("REDIRECT ON CURRENT", mouse, &screen);
        press(t, mouse, "g Path", "g")?;
        let screen = t.screen("path open", |s| {
            s.contains("Attempt workflow") && s.contains("Repair round 1")
        })?;
        if !screen.contains("↶ Validate → Repair round 3") {
            press(t, mouse, "Down", "\x1b[6~")?;
        }
        let screen = t.screen("redirect in the path", |s| {
            s.contains("Attempt workflow") && s.contains("↶ Validate → Repair round 3")
        })?;
        support::record("REDIRECT IN PATH", mouse, &screen);
        t.send("\x1b")?;
        t.screen("path closed", |s| !s.contains("Attempt workflow"))
            .map(drop)
    })?;

    // A restart keeps the redirect: the same attempt's worker is given the same plan.
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    release(&f, "resumed")?;
    fs::remove_file(f.scratch.path().join("redirect-context"))?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    assert!(runner.0.wait()?.success());
    let context = read(&f, "redirect-context")?;
    assert!(context.contains(PLAN), "{context}");
    // The reviewers judge the new approach, told of the plan.
    assert!(read(&f, "review-context")?.contains(PLAN));

    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(
        task["attempts"][0]["repair_rounds"][2]["summary"],
        format!("Redirect: {REDIRECT_SUMMARY}")
    );
    let calls = task["attempts"][0]["direction_calls"].as_array().unwrap();
    let kinds: Vec<_> = calls.iter().map(|c| c["call"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["improving", "improving", "redirect", "improving"]);
    // A redirect is an ordinary repair round: the remediator never ran and is not credited.
    let db = f.db()?;
    let remediations: i64 = db.connection().query_row(
        "SELECT count(*) FROM attempt_steps WHERE role='remediation'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(remediations, 0);
    let outcome = task["attempts"][0]["outcome"].as_str().unwrap();
    assert!(
        outcome.contains("validation passed after 3 repair rounds") && !outcome.contains("emediat"),
        "{outcome}"
    );
    drop(db);
    // The calls belong to the project: deleting it removes them with the rest of its rows.
    f.ok(&["project-delete", "1", "--confirm", "project"])?;
    f.no_scratch()
}

#[test]
fn a_better_direction_that_changes_a_requirement_asks_the_owner() -> Result {
    for mouse in [false, true] {
        let f = Fixture::new()?;
        configure(
            &f,
            json!({"call": "not_improving", "evidence": EVIDENCE, "plan": null, "question": QUESTION}),
        )?;
        provider_event(
            &f,
            "verdict-ask",
            &verdict(
                "The requirement and the csv crate disagree.",
                Some("The legacy format and the csv crate disagree. The owner chooses."),
                false,
                json!({"call": "not_improving", "evidence": EVIDENCE, "plan": null, "question": QUESTION}),
            ),
        )?;
        provider_event(
            &f,
            "revision",
            &json!({
                "title": "Export every edge case",
                "goal": "Create result.txt containing verified",
                "criteria": ["result.txt contains verified"],
                "reason": "The owner keeps the legacy format",
            })
            .to_string(),
        )?;
        release(&f, "ask-first")?;
        f.planner()?;
        f.add("Export every edge case")?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 100, 30)?;
        t.screen("current", |s| s.contains("Export every edge case"))?;
        press(&mut t, mouse, "r Run", "r")?;
        let asked = t.screen("direction question", |s| {
            s.contains(" : ! #1 ") && s.contains("[w Reply]") && s.contains("csv crate's default")
        })?;
        support::record("DIRECTION QUESTION", mouse, &asked);
        assert_eq!(f.question(1)?, QUESTION);
        // The judge's question is the one discussion message, with its evidence.
        let messages = f.question_topic(1)?["messages"].clone();
        assert_eq!(messages.as_array().unwrap().len(), 1, "{messages}");
        let message = &messages[0];
        assert_eq!(
            message["author"], "final judge codex/validation",
            "{message}"
        );
        let body = message["body"].as_str().unwrap();
        assert!(body.contains(EVIDENCE) && body.contains(QUESTION), "{body}");
        let task = f.ok(&["show", "1"])?;
        assert_eq!(task["attempts"].as_array().unwrap().len(), 1);
        assert_eq!(task["attempts"][0]["state"], "interrupted");
        let calls = task["attempts"][0]["direction_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["call"], "question");
        assert_eq!(calls[0]["question"], QUESTION);
        press(&mut t, mouse, "w Reply", "w")?;
        t.screen("reply form", |s| s.contains("[Save]"))?;
        super::answer_question(&f, &mut t, mouse, "Human answer: keep the legacy format")?;
        t.screen("complete", |s| {
            support::finished(s) && s.contains("Queue complete.")
        })?;
        // The reply made the task ready, and the judge read it before deciding.
        let done = f.ok(&["show", "1"])?;
        assert_eq!(done["status"], "succeeded", "{done}");
        f.assert_revised_from_reply(1)?;
        let prompts = read(&f, "validation-prompts")?;
        assert!(prompts.contains("Human answer: keep the legacy format"));
        t.send("q")?;
        t.finish()?;
        f.no_scratch()?;
    }
    Ok(())
}
