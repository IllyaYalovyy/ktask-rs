use super::*;

const PROVIDER: &str = r#"#!/bin/sh
set -eu
model=
session=
while [ "$#" -gt 0 ]; do
 case "$1" in -m) shift; model="$1";; resume) shift; session="$1";; esac
 shift
done
prompt=$(cat)
if [ -z "$session" ]; then session="discussion-$model-$$"; fi
printf '{"type":"thread.started","thread_id":"%s"}\n' "$session"
printf '%s\n' "$prompt" > "$HOME/discussion-prompt-$model"
reply() {
 printf '{"type":"item.completed","item":{"type":"agent_message","text":"%s"}}\n' "$1"
 printf '%s\n' '{"type":"turn.completed","usage":{}}'
 exit 0
}
if [ "$model" = planning ]; then
 case "$prompt" in
 *"The owner explicitly requested an adversarial review"*)
  reply '{\"messages\":[{\"kind\":\"critique\",\"body\":\"An interrupted rename must leave the previous file readable.\",\"reply_to\":null}],\"brief\":\"Watch interruption during a rename.\",\"references\":[],\"executor_input\":null}';;
 *"Selected message #"*"Use the final marker"*)
  touch "$HOME/planning-live"
  while [ ! -f "$HOME/allow-live-plan" ]; do sleep 0.05; done
  reply '{\"messages\":[{\"kind\":\"proposal\",\"body\":\"Keep the test marker stable.\",\"reply_to\":null}],\"brief\":null,\"references\":[],\"executor_input\":\"Apply FINAL-MARKER once within the original task.\"}';;
 *"Selected message #"*"Use the earlier marker"*)
  reply '{\"messages\":[{\"kind\":\"proposal\",\"body\":\"Preserve the earlier marker.\",\"reply_to\":null}],\"brief\":null,\"references\":[],\"executor_input\":\"Preserve EARLIER-MARKER within the original task.\"}';;
 *"Ask what is unresolved"*)
  reply '{\"messages\":[{\"kind\":\"question\",\"body\":\"What is the fallback directory?\",\"reply_to\":null}],\"brief\":\"Fallback directory remains open.\",\"references\":[],\"executor_input\":null}';;
 *"Which encoding?"*)
  id=$(printf '%s\n' "$prompt" | sed -n 's/^Selected message #//p')
  reply "$(printf '%s%s%s' '{\"messages\":[{\"kind\":\"answer\",\"body\":\"Use UTF-8.\",\"reply_to\":' "$id" '}],\"brief\":null,\"references\":[],\"executor_input\":null}')" ;;
 *) exit 3;;
 esac
fi
case "$prompt" in
 *FINAL-MARKER*)
  printf '%s\n' "$prompt" >> "$HOME/discussion-relays"
  if [ ! -f "$HOME/no-relay-receipt" ]; then
   printf '%s\n' '{"type":"item.started","item":{"type":"reasoning","text":"Applying planner input"}}'
  fi
  touch "$HOME/relay-started"
  if [ ! -f "$HOME/allow-relay" ]; then
   while [ ! -f "$HOME/allow-relay" ]; do sleep 0.05; done
  fi;;
 *EARLIER-MARKER*)
  printf '%s\n' '{"type":"item.started","item":{"type":"reasoning","text":"Applying earlier planner input"}}'
  while [ ! -f "$HOME/allow-earlier-relay" ]; do sleep 0.05; done;;
esac
if [ "$model" = execution ]; then
 touch "$HOME/initial-started"
 while [ -f "$HOME/hold-initial" ]; do sleep 0.05; done
 printf 'verified\n' > result.txt
fi
if [ "$model" = review ] && [ -f "$HOME/hold-review" ]; then
 touch "$HOME/review-started"
 while [ -f "$HOME/hold-review" ]; do sleep 0.05; done
fi
reply '{\"outcome\":\"complete\",\"summary\":\"Verified result\",\"question\":null,\"criteria\":[{\"ordinal\":1,\"passed\":true,\"evidence\":\"Verified result.txt\"}],\"findings\":[]}'
"#;

fn setup() -> Result<Fixture> {
    let f = Fixture::new()?;
    support::write_executable(&f.scratch.path().join("bin/codex"), PROVIDER)?;
    f.ok(&[
        "model-default",
        "planning",
        "--provider",
        "codex",
        "--model",
        "planning",
    ])?;
    f.add("Plan the result")?;
    Ok(f)
}

fn discussion(f: &Fixture) -> Result<Value> {
    Ok(f.ok(&["discussion", "1"])?["topics"].clone())
}

fn file(f: &Fixture, name: &str) -> PathBuf {
    f.scratch.path().join(name)
}

fn marker(f: &Fixture, name: &str) -> Result {
    support::eventually(name, || Ok(file(f, name).exists().then_some(())))
}

fn status(f: &Fixture, index: usize, key: &str, value: &str) -> Result<Value> {
    support::eventually(&format!("message {index} {key} {value}"), || {
        let data = discussion(f)?;
        Ok((data[0]["messages"][index][key] == value).then_some(data))
    })
}

#[test]
fn cli_topics_planner_and_summary_survive_restart() -> Result {
    let f = setup()?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Encoding",
        "Which encoding?",
        "--kind",
        "question",
    ])?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Storage",
        "Use an atomic rename",
        "--kind",
        "decision",
    ])?;
    f.ok(&[
        "discussion",
        "1",
        "reply",
        "2",
        "Preserve the previous file",
        "--kind",
        "constraint",
    ])?;
    f.ok(&[
        "discussion",
        "1",
        "reply",
        "2",
        "Check the file header",
        "--kind",
        "hint",
    ])?;
    status(&f, 0, "planning", "ready")?;
    f.ok(&[
        "discussion",
        "1",
        "reply",
        "2",
        "Ask what is unresolved",
        "--plan",
    ])?;
    f.ok(&[
        "discussion",
        "1",
        "challenge",
        "2",
        "Challenge the proposed write design",
    ])?;
    support::eventually("planner question and adversarial critique", || {
        let topics = discussion(&f)?;
        Ok((topics[1]["messages"].as_array().unwrap().len() == 7).then_some(()))
    })?;
    let topics = discussion(&f)?;
    let encoding = topics[0]["messages"].as_array().unwrap();
    assert_eq!(encoding[0]["unanswered"], false);
    assert_eq!(encoding[1]["kind"], "answer");
    assert_eq!(encoding[1]["author"], "planner codex/planning");
    assert_eq!(encoding[1]["reply_to"], encoding[0]["id"]);
    let storage = topics[1]["messages"].as_array().unwrap();
    assert!(
        storage
            .iter()
            .any(|m| m["kind"] == "critique" && m["author_kind"] == "ai")
    );
    let question = storage.iter().find(|m| m["kind"] == "question").unwrap();
    assert_eq!(question["unanswered"], true);
    let id = question["id"].as_i64().unwrap().to_string();
    let promoted = f.ok(&["discussion", "1", "promote", &id, "Fallback"])?;
    let retry = f.ok(&["discussion", "1", "promote", &id, "Fallback"])?;
    assert_eq!(promoted, retry);
    f.ok(&[
        "discussion",
        "1",
        "reply",
        "3",
        "Use the workspace fallback",
        "--kind",
        "proposal",
    ])?;
    f.ok(&["shutdown"])?;
    let restarted = discussion(&f)?;
    assert_eq!(restarted[0], topics[0]);
    assert_eq!(restarted[1], topics[1]);
    assert_eq!(restarted[2]["origin"]["message"], *question);
    assert_eq!(restarted[2]["origin"]["topic"], 2);
    assert_eq!(
        restarted[2]["messages"][0]["body"],
        "Use the workspace fallback"
    );
    f.ok(&["run", "--one"])?;
    let prompt = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    for needle in [
        "Task conversation briefing · revision 1",
        "human owner: Use an atomic rename",
        "Preserve the previous file",
        "Check the file header",
        "What is the fallback directory?",
        "planner summary for request message",
        "sources #",
    ] {
        assert!(prompt.contains(needle), "missing {needle}: {prompt}");
    }
    assert!(!prompt.contains("Which encoding?"));
    f.ok(&["shutdown"])?;
    Ok(())
}

fn open(terminal: &mut Terminal, mouse: bool) -> Result {
    terminal.still("task controls", |s| {
        s.contains("Current #1") && s.contains("[F8 More actions]")
    })?;
    press(terminal, mouse, "d Discussion", "d")?;
    terminal.screen("discussion", |s| s.contains("Task #1 · Discussion"))?;
    Ok(())
}
fn close(terminal: &mut Terminal, mouse: bool) -> Result {
    press(terminal, mouse, "Close", "\x1b")?;
    terminal.screen("discussion closed", |s| !s.contains("Task #1 · Discussion"))?;
    Ok(())
}

fn submit(terminal: &mut Terminal, mouse: bool, label: &str) -> Result {
    if mouse {
        terminal.click(label)
    } else {
        terminal.send("\x13")
    }
}

fn choose(terminal: &mut Terminal, mouse: bool, field: &str, current: &str) -> Result {
    if mouse {
        terminal.click_after(field, current)
    } else {
        terminal.send("\x1b[C")
    }
}

#[test]
fn pty_previews_selected_discussion_guidance_and_withdraws_from_the_same_catalog() -> Result {
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            let f = setup()?;
            let other = f.second_project("another")?;
            f.ok(&[
                "discussion",
                "1",
                "topic",
                "Code review guidance",
                "Cover retry in review. Private customer detail.",
                "--kind",
                "decision",
            ])?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            for (current, next) in [
                ("Open topic", "New topic"),
                ("New topic", "Promote"),
                ("Promote", "Knowledge"),
            ] {
                choose(&mut t, mouse, "Action", current)?;
                t.screen(next, |s| s.contains(&format!("< {next} >")))?;
            }
            submit(&mut t, mouse, "Open")?;
            let catalog = t.screen("knowledge catalog", |s| {
                s.contains("Project knowledge") && s.contains("Edit entry")
            })?;
            support::record("knowledge catalog", mouse, &catalog);
            choose(&mut t, mouse, "Action", "Edit entry")?;
            t.screen("draft action selected", |s| {
                s.contains("< Draft from message >")
            })?;
            if mouse {
                t.click("Entry ID or source message #")?;
                t.send("1")?;
            } else {
                t.send("\t1")?;
            }
            submit(&mut t, mouse, "Open")?;
            let draft = t.screen("draft selected message", |s| {
                s.contains("Draft reusable knowledge") && s.contains("Private customer detail")
            })?;
            support::record("draft selected message", mouse, &draft);
            if mouse {
                t.click("Topic key")?;
                t.send("retry-review")?;
                t.click("Applicability")?;
                t.send("Recovery code")?;
                t.click("Why reusable")?;
                t.send("Every recovery path can be interrupted")?;
            } else {
                t.send("retry-review\t\tRecovery code\t\tEvery recovery path can be interrupted")?;
            }
            submit(&mut t, mouse, "Create proposal")?;
            let editor = t.screen("private default", |s| {
                s.contains("Edit guidance")
                    && s.contains("< This project >")
                    && s.contains("All my projects on this instance")
            })?;
            support::record("scope defaults to this project", mouse, &editor);
            let search = f.ok(&["knowledge", "search", "retry", "--all"])?;
            let id = search["entries"][0]["id"].as_str().unwrap();
            choose(&mut t, mouse, "Scope", "This project")?;
            t.screen("instance scope", |s| {
                s.contains("< All my projects on this instance >")
            })?;
            if mouse {
                t.click("Guidance")?;
                t.send("\x01Review recovery after interruption.")?;
                t.click("Decision reason")?;
                t.send("The retry rule applies to recovery code")?;
            } else {
                t.send("\t")?;
                t.send("\x01Review recovery after interruption.\t\tThe retry rule applies to recovery code")?;
            }
            submit(&mut t, mouse, "Preview")?;
            let preview = t.screen("exact publication preview", |s| {
                s.contains("Knowledge preview")
                    && s.contains("Review recovery after interruption.")
                    && s.contains("[Save]")
            })?;
            support::record("exact publication preview", mouse, &preview);
            assert_eq!(
                f.ok_in(&other, &["knowledge", "search", "retry"])?["entries"],
                serde_json::json!([])
            );
            submit(&mut t, mouse, "Save")?;
            let saved = t.screen("shared entry saved", |s| {
                s.contains("Knowledge saved") && s.contains("All my projects on this instance")
            })?;
            support::record("shared entry saved", mouse, &saved);
            let remote = f.ok_in(&other, &["knowledge", "get", id])?;
            assert_eq!(
                remote["advice"]["guidance"],
                "Review recovery after interruption."
            );
            assert_eq!(remote["sources"], serde_json::json!([]));

            if mouse {
                t.click("Entry ID or source message #")?;
                t.send(id)?;
            } else {
                t.send(&format!("\t{id}"))?;
            }
            submit(&mut t, mouse, "Open")?;
            t.screen("edit instance entry", |s| {
                s.contains("Edit guidance") && s.contains("< All my projects on this instance >")
            })?;
            choose(&mut t, mouse, "Scope", "All my projects on this instance")?;
            t.screen("project scope selected", |s| s.contains("< This project >"))?;
            if mouse {
                t.click("Decision reason")?;
                t.send("Keep this rule local")?;
            } else {
                t.send("\t\t\tKeep this rule local")?;
            }
            submit(&mut t, mouse, "Preview")?;
            let withdrawal = t.screen("project-only preview", |s| {
                s.contains("Knowledge preview") && s.contains("This project ·")
            })?;
            support::record("project-only preview", mouse, &withdrawal);
            submit(&mut t, mouse, "Save")?;
            let local = t.screen("local entry saved", |s| {
                s.contains("Knowledge saved") && s.contains("active · This project")
            })?;
            support::record("local entry saved", mouse, &local);
            assert_eq!(
                f.ok_in(&other, &["knowledge", "search", "retry"])?["entries"],
                serde_json::json!([])
            );
            assert_eq!(f.ok(&["knowledge", "get", id])?["status"], "active");
            press(&mut t, mouse, "Cancel", "\x1b")?;
            t.screen("knowledge closed", |s| !s.contains("Project knowledge"))?;
            t.send("q")?;
            t.finish()?;
            f.ok(&["shutdown"])?;
        }
    }
    Ok(())
}

#[test]
fn pty_topics_are_independent_and_promotion_keeps_the_original() -> Result {
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            let f = setup()?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            let empty = t.still("empty discussion", |s| {
                s.contains("No topics yet.") && s.contains("< New topic >")
            })?;
            support::record("empty discussion", mouse, &empty);
            close(&mut t, mouse)?;
            f.ok(&[
                "discussion",
                "1",
                "topic",
                "Storage",
                "Use an atomic rename",
                "--kind",
                "decision",
            ])?;
            open(&mut t, mouse)?;
            t.still("initial topic available", |s| s.contains("< Open topic >"))?;
            choose(&mut t, mouse, "Action", "Open topic")?;
            t.screen("new topic selected", |s| s.contains("< New topic >"))?;
            submit(&mut t, mouse, "Open")?;
            let editor = t.screen("create topic", |s| {
                s.contains("Topic title") && s.contains("Start an independent discussion.")
            })?;
            support::record("new topic editor", mouse, &editor);
            t.send("Encoding")?;
            if mouse {
                t.click("Message    ")?;
            } else {
                t.send("\t\t")?;
            }
            t.send("Use UTF-8")?;
            submit(&mut t, mouse, "Save")?;
            let added = t.screen("independent thread", |s| {
                s.contains("#2 · Encoding") && s.contains("Use UTF-8")
            })?;
            support::record("independent topic", mouse, &added);
            submit(&mut t, mouse, "Open")?;
            let editor = t.screen("reply editor", |s| {
                s.contains("Reply to topic #2") && s.contains("Message kind")
            })?;
            support::record("reply editor", mouse, &editor);
            if mouse {
                t.click("Message    ")?;
            } else {
                t.send("\t\t")?;
            }
            t.send("Verify invalid bytes")?;
            submit(&mut t, mouse, "Save")?;
            let replied = t.screen("chronological reply", |s| {
                s.contains("< Reply >")
                    && s.contains("#3 · v1 · human owner · comment")
                    && s.contains("Verify invalid bytes")
            })?;
            support::record("chronological reply", mouse, &replied);
            for (current, next) in [
                ("Reply", "Ask planner"),
                ("Ask planner", "Challenge"),
                ("Challenge", "Promote"),
            ] {
                choose(&mut t, mouse, "Action", current)?;
                t.screen(next, |s| s.contains(&format!("< {next} >")))?;
            }
            submit(&mut t, mouse, "Open")?;
            let editor = t.screen("promote editor", |s| s.contains("Source message #"))?;
            support::record("promote editor", mouse, &editor);
            t.send("3\tInvalid bytes")?;
            submit(&mut t, mouse, "Save")?;
            let promoted = t.screen("promoted thread", |s| {
                s.contains("Promoted from topic #2") && s.contains("Verify invalid bytes")
            })?;
            support::record("promoted reply with origin", mouse, &promoted);
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
            f.ok(&["shutdown"])?;

            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            let reopened = t.screen("topics after reopening", |s| {
                s.contains("#1 · Storage")
                    && s.contains("#2 · Encoding")
                    && s.contains("#3 · Invalid bytes · from topic #2 message #3")
            })?;
            support::record("topics after restart", mouse, &reopened);
            submit(&mut t, mouse, "Open")?;
            t.screen("original topic reopened", |s| {
                s.contains("Use an atomic rename")
            })?;
            choose(&mut t, mouse, "Action", "Reply")?;
            let ask = t.screen("planner selected", |s| s.contains("< Ask planner >"))?;
            support::record("ask the planner", mouse, &ask);
            submit(&mut t, mouse, "Open")?;
            let editor = t.screen("planner question editor", |s| {
                s.contains("Ask planner · topic #1")
            })?;
            support::record("ask planner editor", mouse, &editor);
            t.send("Which encoding?")?;
            submit(&mut t, mouse, "Save")?;
            let answer = t.screen("planner answer in topic", |s| {
                s.contains("planner codex/planning") && s.contains("Use UTF-8.")
            })?;
            support::record("planner answer", mouse, &answer);
            for (current, next) in [("Reply", "Ask planner"), ("Ask planner", "Challenge")] {
                choose(&mut t, mouse, "Action", current)?;
                t.screen(next, |s| s.contains(&format!("< {next} >")))?;
            }
            submit(&mut t, mouse, "Open")?;
            let editor = t.screen("planner challenge editor", |s| {
                s.contains("Challenge · topic #1")
            })?;
            support::record("challenge editor", mouse, &editor);
            t.send("Challenge atomic rename")?;
            submit(&mut t, mouse, "Save")?;
            let critique = t.screen("critique in topic", |s| {
                s.contains("planner codex/planning") && s.contains("previous file readable.")
            })?;
            support::record("adversarial critique", mouse, &critique);
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
            assert_eq!(discussion(&f)?[2]["origin"]["topic"], 2);
            f.ok(&["shutdown"])?;
        }
    }
    Ok(())
}

#[test]
fn pty_live_comment_survives_pause_before_and_after_ack() -> Result {
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            let f = setup()?;
            f.ok(&[
                "discussion",
                "1",
                "topic",
                "Live guidance",
                "Keep the result reviewed",
            ])?;
            fs::write(file(&f, "hold-initial"), "")?;
            f.ok(&["run", "--background"])?;
            marker(&f, "initial-started")?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            submit(&mut t, mouse, "Open")?;
            t.screen("live topic", |s| s.contains("Keep the result reviewed"))?;
            submit(&mut t, mouse, "Open")?;
            t.screen("live reply editor", |s| {
                s.contains("Reply to topic #1") && s.contains("Message kind")
            })?;
            if mouse {
                t.click("Message    ")?;
            } else {
                t.send("\t\t")?;
            }
            t.send("Use the final marker")?;
            submit(&mut t, mouse, "Save")?;
            marker(&f, "planning-live")?;
            let pending = t.screen("live planner queue", |s| {
                s.contains("attempt #1 queued") && s.contains("Use the final marker")
            })?;
            support::record("live comment queued", mouse, &pending);
            close(&mut t, mouse)?;
            press(&mut t, mouse, "p Pause", "p")?;
            t.screen("first pause", |s| s.contains("[r Resume]"))?;
            fs::remove_file(file(&f, "hold-initial"))?;
            fs::write(file(&f, "allow-live-plan"), "")?;
            status(&f, 1, "planning", "ready")?;
            assert_eq!(discussion(&f)?[0]["messages"][1]["delivery"], "queued");

            press(&mut t, mouse, "r Resume", "r")?;
            marker(&f, "relay-started")?;
            status(&f, 1, "delivery", "delivered")?;
            open(&mut t, mouse)?;
            submit(&mut t, mouse, "Open")?;
            let delivered = t.screen("delivery receipt", |s| {
                s.contains("attempt #1 delivered") && s.contains("Keep the test marker stable")
            })?;
            support::record("live comment delivered", mouse, &delivered);
            close(&mut t, mouse)?;
            press(&mut t, mouse, "p Pause", "p")?;
            t.screen("second pause", |s| s.contains("[r Resume]"))?;
            fs::write(file(&f, "allow-relay"), "")?;

            press(&mut t, mouse, "r Resume", "r")?;
            t.screen("same attempt complete", support::finished)?;
            t.send("q")?;
            t.finish()?;
            let result = f.ok(&["show", "1"])?;
            assert_eq!(result["attempts"].as_array().unwrap().len(), 1);
            let relays = fs::read_to_string(file(&f, "discussion-relays"))?;
            assert_eq!(relays.matches("FINAL-MARKER").count(), 1);
            assert!(relays.contains("message #2 by human owner"));
            assert!(relays.contains("revision 1 · attempt #1"));
            for role in ["review", "validation"] {
                assert!(
                    !fs::read_to_string(file(&f, &format!("discussion-prompt-{role}")))?
                        .contains("FINAL-MARKER")
                );
            }
            f.ok(&["shutdown"])?;
        }
    }
    Ok(())
}

#[test]
fn late_comment_reopens_verification_and_unacknowledged_input_retries_in_a_fresh_session() -> Result
{
    let f = setup()?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Live guidance",
        "Keep the result reviewed",
    ])?;
    fs::write(file(&f, "hold-review"), "")?;
    fs::write(file(&f, "allow-live-plan"), "")?;
    f.ok(&["run", "--one", "--background"])?;
    marker(&f, "review-started")?;
    let earlier = f.ok(&[
        "--actor",
        "Riley",
        "discussion",
        "1",
        "reply",
        "1",
        "Use the earlier marker",
    ])?;
    assert_eq!(earlier["posted"]["attempt"], 1);
    status(&f, 1, "planning", "ready")?;
    fs::remove_file(file(&f, "hold-review"))?;
    let first_delivery = status(&f, 1, "delivery", "delivered")?;
    let original_receipt = first_delivery[0]["messages"][1]["delivered_step"].clone();

    let posted = f.ok(&[
        "--actor",
        "Mira",
        "discussion",
        "1",
        "reply",
        "1",
        "Use the final marker",
    ])?;
    assert_eq!(posted["posted"]["attempt"], 1);
    status(&f, 3, "planning", "ready")?;
    fs::write(file(&f, "no-relay-receipt"), "")?;
    fs::write(file(&f, "allow-earlier-relay"), "")?;
    marker(&f, "relay-started")?;
    f.ok(&["pause"])?;
    let queued = discussion(&f)?;
    assert_eq!(queued[0]["messages"][3]["delivery"], "queued");
    assert!(queued[0]["messages"][3]["delivered_step"].is_null());
    assert!(
        !fs::read_to_string(file(&f, "discussion-prompt-execution"))?.contains("EARLIER-MARKER")
    );

    fs::remove_file(file(&f, "no-relay-receipt"))?;
    f.ok(&["run", "--one", "--background"])?;
    let delivered = status(&f, 3, "delivery", "delivered")?;
    assert_eq!(delivered[0]["messages"][3]["author"], "Mira");
    assert_eq!(
        delivered[0]["messages"][1]["delivered_step"],
        original_receipt
    );
    assert_eq!(delivered[0]["messages"].as_array().unwrap().len(), 5);
    let replacement_prompt = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    assert_eq!(replacement_prompt.matches("EARLIER-MARKER").count(), 1);
    assert_eq!(replacement_prompt.matches("FINAL-MARKER").count(), 1);
    assert!(replacement_prompt.contains("Planner input delivered earlier in this attempt"));
    assert!(
        replacement_prompt.contains("Topic #1 · message #2 by human Riley · planner messages #3")
    );
    assert!(
        replacement_prompt.contains("Topic #1 · message #4 by human Mira · planner messages #5")
    );

    // The same replacement session keeps both acknowledged inputs over another pause.
    f.ok(&["pause"])?;
    fs::write(file(&f, "allow-relay"), "")?;
    f.ok(&["run", "--one"])?;
    assert_eq!(discussion(&f)?, delivered);
    let resumed_prompt = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    assert!(!resumed_prompt.contains("EARLIER-MARKER"));
    assert!(!resumed_prompt.contains("FINAL-MARKER"));
    let step = delivered[0]["messages"][3]["delivered_step"]
        .as_i64()
        .unwrap();
    let db = f.db()?;
    let (attempt, sessions, checks, reviews, remediation): (i64, i64, i64, i64, i64) =
        db.connection().query_row(
            "SELECT
            (SELECT attempt_id FROM attempt_steps WHERE id=?1),
            (SELECT count(DISTINCT session_id) FROM attempt_steps WHERE role='execution'),
            (SELECT count(*) FROM attempt_steps WHERE role='check'),
            (SELECT count(*) FROM attempt_steps WHERE role='review'),
            (SELECT count(*) FROM attempt_steps WHERE role='remediation')",
            [step],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    assert_eq!(
        (attempt, sessions, checks, reviews, remediation),
        (1, 2, 2, 2, 0)
    );
    let relays = fs::read_to_string(file(&f, "discussion-relays"))?;
    assert_eq!(relays.matches("message #4 by human Mira").count(), 2);
    drop(db);
    f.ok(&["shutdown"])?;
    Ok(())
}

#[test]
fn live_owner_constraint_enters_resumed_executor_brief_after_planner_failure() -> Result {
    let f = setup()?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Paths",
        "Discuss output locations",
    ])?;
    fs::write(file(&f, "hold-initial"), "")?;
    f.ok(&["run", "--one", "--background"])?;
    marker(&f, "initial-started")?;
    let posted = f.ok(&[
        "--actor",
        "Mira",
        "discussion",
        "1",
        "reply",
        "1",
        "Keep the existing output paths",
        "--kind",
        "constraint",
    ])?;
    assert_eq!(posted["posted"]["attempt"], 1);
    let failed = status(&f, 1, "planning", "failed")?;
    assert_eq!(failed[0]["messages"][1]["delivery"], "planner failed");
    assert!(failed[0]["messages"][1]["delivered_step"].is_null());
    f.ok(&["pause"])?;
    fs::remove_file(file(&f, "hold-initial"))?;
    f.ok(&["run", "--one"])?;
    let prompt = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    assert!(prompt.contains("Task conversation briefing · revision 1"));
    assert!(prompt.contains(
        "Topic #1 \"Paths\" · message #2 · constraint · human Mira: Keep the existing output paths"
    ));
    assert_eq!(discussion(&f)?, failed);
    assert_eq!(
        f.ok(&["show", "1"])?["attempts"].as_array().unwrap().len(),
        1
    );
    f.ok(&["shutdown"])?;
    Ok(())
}

#[test]
fn queued_planning_restarts_and_its_brief_stays_with_the_selected_revision() -> Result {
    let f = setup()?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Naming",
        "Revision-one hint",
        "--kind",
        "hint",
    ])?;
    f.ok(&[
        "discussion",
        "1",
        "reply",
        "1",
        "Use the final marker",
        "--plan",
    ])?;
    marker(&f, "planning-live")?;
    f.ok(&["shutdown"])?;
    let queued: String =
        f.db()?
            .connection()
            .query_row("SELECT state FROM discussion_requests", [], |row| {
                row.get(0)
            })?;
    assert_eq!(queued, "queued");
    f.ok(&["edit", "1", "--title", "Revise the result"])?;
    f.ok(&[
        "discussion",
        "1",
        "reply",
        "1",
        "Revision-two constraint",
        "--kind",
        "constraint",
    ])?;
    fs::write(file(&f, "allow-live-plan"), "")?;
    let topics = status(&f, 1, "planning", "ready")?;
    let messages = topics[0]["messages"].as_array().unwrap();
    assert_eq!(
        messages.iter().filter(|m| m["author_kind"] == "ai").count(),
        1
    );
    assert_eq!(
        messages.iter().find(|m| m["author_kind"] == "ai").unwrap()["revision"],
        1
    );
    assert_eq!(
        messages
            .iter()
            .find(|m| m["body"] == "Revision-two constraint")
            .unwrap()["revision"],
        2
    );

    f.ok(&["run", "--one"])?;
    let prompt = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    assert!(prompt.contains("Task conversation briefing · revision 2"));
    assert!(prompt.contains("Revision-two constraint"));
    assert!(!prompt.contains("Revision-one hint"));
    assert!(!prompt.contains("FINAL-MARKER"));
    f.ok(&["shutdown"])?;

    f.ok(&["project-delete", "1", "--confirm", "project"])?;
    let db = f.db()?;
    for table in [
        "discussion_topics",
        "discussion_messages",
        "discussion_requests",
    ] {
        let count =
            db.connection()
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get::<_, i64>(0)
                })?;
        assert_eq!(count, 0, "{table}");
    }
    assert!(f.root.join("README.md").exists());
    Ok(())
}
