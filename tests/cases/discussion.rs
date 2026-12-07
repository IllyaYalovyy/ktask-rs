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
 *"After the final boundary"*)
  reply '{\"messages\":[{\"kind\":\"comment\",\"body\":\"Discuss this in the next attempt.\",\"reply_to\":null}],\"brief\":null,\"references\":[],\"executor_input\":null}';;
 *"Which encoding?"*)
  id=$(printf '%s\n' "$prompt" | sed -n 's/^Selected message #//p')
  reply "$(printf '%s%s%s' '{\"messages\":[{\"kind\":\"answer\",\"body\":\"Use UTF-8.\",\"reply_to\":' "$id" '}],\"brief\":null,\"references\":[],\"executor_input\":null}')" ;;
 *"Keep the existing output paths"*)
  touch "$HOME/planning-constraint"
  while [ -f "$HOME/hold-constraint-planner" ]; do sleep 0.05; done
  exit 3;;
 *) exit 3;;
 esac
fi
case "$prompt" in
 *"constraint · human Mira (planner failed)"*)
  if [ ! -f "$HOME/no-fallback-receipt" ]; then
   printf '%s\n' '{"type":"item.started","item":{"type":"reasoning","text":"Applying owner constraint"}}'
  fi
  touch "$HOME/fallback-started"
  while [ -f "$HOME/hold-fallback" ]; do sleep 0.05; done;;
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
reply '{\"outcome\":\"complete\",\"summary\":\"Verified result\",\"question\":null,\"direction\":{\"call\":\"improving\",\"evidence\":\"The work is closer to done.\",\"plan\":null,\"question\":null},\"criteria\":[{\"ordinal\":1,\"passed\":true,\"evidence\":\"Verified result.txt\"}],\"findings\":[]}'
"#;

fn setup() -> Result<Fixture> {
    planned(Fixture::new()?)
}

/// A fixture whose instance observer runs: it starts the planner of the discussion.
fn setup_with_observer() -> Result<Fixture> {
    planned(Fixture::with_observer()?)
}

fn planned(f: Fixture) -> Result<Fixture> {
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

fn counts(task: &Value) -> (i64, i64) {
    (
        task["discussion_messages"].as_i64().unwrap(),
        task["new_discussion_messages"].as_i64().unwrap(),
    )
}

#[test]
fn owner_print_acknowledges_discussion_after_successful_output() -> Result {
    let f = setup()?;
    f.add("Other conversation")?;
    let post_as_ai = |task| {
        f.ok(&[
            "--actor-kind",
            "ai",
            "--actor",
            "worker",
            "discussion",
            task,
            "topic",
            "Worker update",
            "There is a result to review",
        ])
    };
    post_as_ai("1")?;
    post_as_ai("2")?;
    let version = f.ok(&["show", "1"])?["version"].clone();

    let (read, write) = nix::unistd::pipe()?;
    drop(read);
    let interrupted = f
        .process()
        .args(["discussion", "1"])
        .stdout(Stdio::from(write))
        .status()?;
    assert_eq!(interrupted.code(), Some(141));
    assert_eq!(counts(&f.ok(&["show", "1"])?), (1, 1));

    let printed = f
        .process()
        .args(["--actor", "Mira", "discussion", "1"])
        .output()?;
    assert!(printed.status.success(), "{:?}", printed.stderr);
    assert!(String::from_utf8(printed.stdout)?.contains("There is a result to review"));
    let after = f.ok(&["list"])?;
    assert_eq!(counts(&after["tasks"][0]), (1, 0));
    assert_eq!(counts(&after["tasks"][1]), (1, 1));
    assert_eq!(f.ok(&["show", "1"])?["version"], version);
    f.ok(&["discussion", "2"])?;
    f.shutdown()?;
    assert_eq!(counts(&f.ok(&["show", "1"])?), (1, 0));
    assert_eq!(counts(&f.ok(&["show", "2"])?), (1, 0));
    Ok(())
}

#[test]
fn pty_queue_updates_discussion_counts_for_owner_and_ai() -> Result {
    let title =
        "Check the complete discussion count on a task with a deliberately long Queue title";
    for (width, height) in [(70, 22), (140, 45)] {
        for mouse in [false, true] {
            let f = setup()?;
            f.ok(&["edit", "1", "--title", title])?;
            f.add("A task without messages")?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            t.still("ready to open Queue", |s| s.contains("2 Queue"))?;
            press(&mut t, mouse, "2 Queue", "2")?;
            let empty = t.screen("queue without messages", |s| {
                s.contains("Queue · 2 shown") && s.contains("A task without messages")
            })?;
            assert!(!empty.contains("Discussion:"));
            support::record("queue without messages", mouse, &empty);

            open(&mut t, mouse)?;
            submit(&mut t, mouse, "New topic")?;
            t.screen("new owner topic editor", |s| {
                s.contains("Start a discussion with a title") && s.contains("Topic title")
            })?;
            t.send("Owner's topic")?;
            if mouse {
                t.click("Body")?;
            } else {
                t.send("\t")?;
            }
            t.send("An owner message")?;
            submit(&mut t, mouse, "Save")?;
            t.screen("owner topic posted", |s| {
                s.contains("An owner message") && s.contains("< Reply >")
            })?;
            close(&mut t, mouse)?;
            let owner = t.still("owner message has no new count", |s| {
                queue_count(s, "1") && (width == 70 || s.contains("1 total · 0 new"))
            })?;
            support::record("owner message has no new count", mouse, &owner);

            f.ok(&[
                "--actor-kind",
                "ai",
                "--actor",
                "worker",
                "discussion",
                "1",
                "topic",
                "Worker's topic",
                "An AI topic opener",
            ])?;
            let opener = t.still("AI topic updates the open Queue", |s| {
                queue_count(s, "2 +1")
            })?;
            support::record("AI topic updates the open Queue", mouse, &opener);
            f.ok(&[
                "--actor-kind",
                "ai",
                "--actor",
                "planner",
                "discussion",
                "1",
                "reply",
                "1",
                "An AI reply",
                "--reply-to",
                "1",
            ])?;
            let reply = t.still("AI reply updates the open Queue", |s| {
                queue_count(s, "3 +2") && (width == 70 || s.contains("3 total · 2 new"))
            })?;
            let (row, col) = reply
                .lines()
                .enumerate()
                .find_map(|(row, line)| {
                    line.find("3 +2").map(|col| {
                        assert!(line[..col].contains('…'));
                        (row, line[..col].chars().count())
                    })
                })
                .unwrap();
            assert!(!t.foreground_at(col, row, (255, 199, 105)));
            assert!(t.foreground_at(col + 2, row, (255, 199, 105)));
            assert!(t.foreground_at(col + 3, row, (255, 199, 105)));
            support::record("AI reply updates the open Queue", mouse, &reply);

            let ai = f.ok(&["--actor-kind", "ai", "--actor", "worker", "discussion", "1"])?;
            assert_eq!(ai["topics"][0]["messages"][1]["body"], "An AI reply");
            assert_eq!(ai["topics"][0]["messages"][1]["reply_to"], 1);
            assert_eq!(counts(&f.ok(&["show", "1"])?), (3, 2));
            let still_new = t.still("AI read leaves the count new", |s| queue_count(s, "3 +2"))?;
            support::record("AI read leaves the count new", mouse, &still_new);

            open(&mut t, mouse)?;
            let opened = t.still("owner opened both topics", |s| {
                s.contains("Owner's topic · 2 messages") && s.contains("Worker's topic · 1 message")
            })?;
            support::record("owner opened Discussion", mouse, &opened);
            close(&mut t, mouse)?;
            let seen = t.still("owner read clears the new count", |s| {
                queue_count(s, "3") && (width == 70 || s.contains("3 total · 0 new"))
            })?;
            support::record("owner read clears the new count", mouse, &seen);
            assert_eq!(counts(&f.ok(&["show", "1"])?), (3, 0));
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}

fn queue_count(screen: &str, count: &str) -> bool {
    screen.lines().any(|line| {
        line.split('│').nth(1).is_some_and(|row| {
            row.contains("Check the complete") && row.trim_end().ends_with(&format!(" {count}"))
        })
    })
}

#[test]
fn cli_topics_planner_and_summary_survive_restart() -> Result {
    let f = setup_with_observer()?;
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
        let task = f.ok(&["show", "1"])?;
        Ok((counts(&task) == (9, 2)).then_some(()))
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
    let retry = f.ok(&["discussion", "1", "promote", &id, "Different title"])?;
    assert_eq!(promoted["already_promoted"], false);
    assert_eq!(retry["already_promoted"], true);
    assert_eq!(promoted["topic"], retry["topic"]);
    let retry_text = f
        .process()
        .args(["discussion", "1", "promote", &id, "Another title"])
        .output()?;
    assert!(retry_text.status.success());
    assert!(
        String::from_utf8(retry_text.stdout)?
            .contains(&format!("Message #{id} is already topic #3"))
    );
    let transcript = f.process().args(["discussion", "1"]).output()?;
    assert!(transcript.status.success());
    let transcript = String::from_utf8(transcript.stdout)?;
    assert!(transcript.contains("planner challenge ready · next attempt only"));
    assert!(transcript.contains("Promoted from topic #2"));
    assert!(transcript.contains("question · unanswered"));
    f.ok(&[
        "discussion",
        "1",
        "reply",
        "3",
        "Use the workspace fallback",
        "--kind",
        "proposal",
    ])?;
    f.shutdown()?;
    let restarted = discussion(&f)?;
    assert_eq!(restarted[0], topics[0]);
    assert_eq!(restarted[1], topics[1]);
    assert_eq!(restarted[2]["origin"]["message"], *question);
    assert_eq!(restarted[2]["origin"]["topic"], 2);
    assert_eq!(restarted[2]["title"], "Fallback");
    assert_eq!(
        restarted[2]["messages"][0]["body"],
        "Use the workspace fallback"
    );
    f.ok(&["run"])?;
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
    f.shutdown()?;
    Ok(())
}

#[test]
fn planner_receives_category_targeted_guidance_for_an_unpinned_revision() -> Result {
    let f = setup_with_observer()?;
    let other = f.second_project("another")?;
    let guidance = "Write recovery checkpoints atomically.";
    let id = propose_file_rule(&f, &other, "checkpoint-rule", "Checkpoint rule", guidance)?;
    super::knowledge::save(
        &f,
        &other,
        &id,
        &[
            "--scope",
            "instance",
            "--role",
            "planning",
            "--category",
            "code",
        ],
    )?;

    // Recreate a revision stored without a category snapshot.
    assert_eq!(
        f.db()?.connection().execute(
            "DELETE FROM revision_categories WHERE task_id=1 AND revision=1",
            [],
        )?,
        1
    );
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Encoding",
        "Which encoding?",
        "--kind",
        "question",
    ])?;
    status(&f, 0, "planning", "ready")?;
    let prompt = fs::read_to_string(file(&f, "discussion-prompt-planning"))?;
    assert!(prompt.contains(&id) && prompt.contains(guidance));
    f.shutdown()?;
    let events: i64 = f.db()?.connection().query_row(
        "SELECT count(*) FROM events WHERE task_id=1 AND kind='discussion.knowledge' AND message=?1",
        [format!("Shared knowledge used (planning): {id}")],
        |row| row.get(0),
    )?;
    assert_eq!(events, 1);
    Ok(())
}

/// Whether a screen asks for or shows an ID or a message kind in a Discussion dialog.
fn shows_internals(screen: &str) -> bool {
    [
        "topic #",
        "message #",
        "kind",
        "Reply to",
        "ID",
        "Message #",
    ]
    .iter()
    .any(|text| screen.contains(text))
}

fn open(terminal: &mut Terminal, mouse: bool) -> Result {
    terminal.still("task controls", |s| {
        s.contains("#1 ") && (s.contains("[d Discussion]") || s.contains("[F8 More]"))
    })?;
    press(terminal, mouse, "d Discussion", "d")?;
    terminal.screen("discussion", |s| s.contains("Task #1 · Discussion"))?;
    Ok(())
}
fn close(terminal: &mut Terminal, mouse: bool) -> Result {
    press(terminal, mouse, "Close", "\x1b")?;
    terminal.screen("discussion closed", |s| !s.contains("[Close]"))?;
    Ok(())
}

fn submit(terminal: &mut Terminal, mouse: bool, label: &str) -> Result {
    if mouse {
        terminal.click(label)
    } else {
        terminal.send("\x13")
    }
}

/// Posts the message in the single text box: Enter, or the Save button.
fn post(terminal: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        terminal.click("Save")
    } else {
        terminal.send("\r")
    }
}

fn choose(terminal: &mut Terminal, mouse: bool, field: &str, current: &str) -> Result {
    if mouse {
        terminal.click_after(field, current)
    } else {
        terminal.send("\x1b[C")
    }
}

fn open_knowledge(terminal: &mut Terminal, mouse: bool) -> Result<String> {
    open(terminal, mouse)?;
    for (current, next) in [("Open topic", "New topic"), ("New topic", "Knowledge")] {
        choose(terminal, mouse, "Action", current)?;
        terminal.screen(next, |s| s.contains(&format!("< {next} >")))?;
    }
    submit(terminal, mouse, "Knowledge")?;
    terminal.screen("knowledge catalog", |s| {
        s.contains("Project knowledge") && s.contains("Edit entry")
    })
}

fn propose_file_rule(
    f: &Fixture,
    root: &Path,
    topic: &str,
    title: &str,
    guidance: &str,
) -> Result<String> {
    let entry = f.ok_in(
        root,
        &[
            "knowledge",
            "propose",
            "--kind",
            "decision",
            "--topic",
            topic,
            "--title",
            title,
            "--applicability",
            "Recovery code",
            "--guidance",
            guidance,
            "--reusable-because",
            "Every recovery path can be interrupted",
            "--source-kind",
            "file",
            "--source",
            "README.md",
        ],
    )?;
    Ok(entry["id"].as_str().unwrap().to_owned())
}

fn open_knowledge_editor(t: &mut Terminal, mouse: bool, id: &str) -> Result {
    if mouse {
        t.click("Entry ID")?;
        t.send(id)?;
    } else {
        t.send(&format!("\t{id}"))?;
    }
    submit(t, mouse, "Open")
}

#[test]
fn pty_previews_selected_discussion_guidance_and_withdraws_from_the_same_catalog() -> Result {
    let f = setup()?;
    let other = f.second_project("another")?;
    let ready = f.scratch.snapshot()?;
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            ready.restore()?;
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
            let catalog = open_knowledge(&mut t, mouse)?;
            support::record("knowledge catalog", mouse, &catalog);
            for number in 1..20 {
                propose_file_rule(
                    &f,
                    &f.root,
                    &format!("other-rule-{number}"),
                    &format!("Other rule {number}"),
                    "Document the expected recovery sequence.",
                )?;
            }
            choose(&mut t, mouse, "Action", "Edit entry")?;
            t.observe("draft action selected", |s| {
                s.contains("< Draft from message >")
            })?;
            let source = t.screen("source message chosen by what it says", |s| {
                s.contains("Source message") && s.contains("Code review guidance")
            })?;
            assert!(!source.contains("source message #") && !source.contains("number"));
            support::record("draft source message choice", mouse, &source);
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
            t.observe("instance scope", |s| {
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
                s.contains("Knowledge saved") && s.contains("sharing active")
            })?;
            assert!(!saved.contains("Showing 20 entries"));
            support::record("shared entry saved", mouse, &saved);
            let remote = f.ok_in(&other, &["knowledge", "get", id])?;
            assert_eq!(
                remote["advice"]["guidance"],
                "Review recovery after interruption."
            );
            assert_eq!(remote["sources"], serde_json::json!([]));

            open_knowledge_editor(&mut t, mouse, id)?;
            let active_editor = t.screen("edit actively shared entry", |s| {
                s.contains("Edit guidance")
                    && s.contains("< All my projects on this instance >")
                    && s.contains("Publication · active")
            })?;
            support::record("edit actively shared entry", mouse, &active_editor);
            press(&mut t, mouse, "Cancel", "\x1b")?;
            t.observe("active editor closed", |s| !s.contains("Edit guidance"))?;

            let peer = propose_file_rule(
                &f,
                &other,
                "retry-review",
                "Retry during review",
                "Leave interruption testing to the maintenance team.",
            )?;
            let conflict = super::knowledge::save(&f, &other, &peer, &["--scope", "instance"])?;
            assert_eq!(conflict["publication"]["status"], "conflicted");
            propose_file_rule(
                &f,
                &f.root,
                "latest-rule",
                "Latest rule",
                "Record the outcome.",
            )?;
            let catalog = open_knowledge(&mut t, mouse)?;
            assert!(catalog.contains("Showing 20 entries"));
            assert!(catalog.contains("sharing conflicted"));
            support::record(
                "catalog shows truncation and conflicted publication",
                mouse,
                &catalog,
            );

            open_knowledge_editor(&mut t, mouse, id)?;
            let editor = t.screen("edit conflicted publication", |s| {
                s.contains("Edit guidance")
                    && s.contains("< This project >")
                    && s.contains("Publication · conflicted")
            })?;
            support::record("edit conflicted publication", mouse, &editor);
            if mouse {
                t.click("Decision reason")?;
                t.send("Keep this rule local")?;
            } else {
                t.send("\t\t\tKeep this rule local")?;
            }
            submit(&mut t, mouse, "Preview")?;
            let withdrawal = t.screen("project-only preview", |s| {
                s.contains("Knowledge preview")
                    && s.contains("This project ·")
                    && s.contains("Saving will withdraw the conflicted publication.")
                    && s.contains("Topic retry-review · decision")
            })?;
            support::record("project-only preview", mouse, &withdrawal);
            submit(&mut t, mouse, "Save")?;
            let local = t.screen("local entry saved", |s| {
                s.contains("Knowledge saved") && s.contains("sharing withdrawn")
            })?;
            support::record("local entry saved", mouse, &local);
            let visible = f.ok_in(&other, &["knowledge", "search", "retry"])?;
            assert_eq!(visible["entries"].as_array().unwrap().len(), 1);
            assert_eq!(visible["entries"][0]["id"], peer);
            let retained = f.ok(&["knowledge", "get", id, "--all"])?;
            assert_eq!(retained["status"], "active");
            assert_eq!(retained["publication"]["status"], "withdrawn");
            press(&mut t, mouse, "Cancel", "\x1b")?;
            t.observe("knowledge closed", |s| !s.contains("Project knowledge"))?;
            t.send("q")?;
            t.finish()?;
            f.shutdown()?;
        }
    }
    Ok(())
}

#[test]
fn pty_topics_are_independent_and_promotion_keeps_the_original() -> Result {
    let f = setup_with_observer()?;
    let ready = f.scratch.snapshot()?;
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            ready.restore()?;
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
            // From here the terminal owns the topic edits. The new session
            // below watches for the planner's external writes.
            t.local_input_only();
            choose(&mut t, mouse, "Action", "Open topic")?;
            t.screen("new topic selected", |s| s.contains("< New topic >"))?;
            submit(&mut t, mouse, "New topic")?;
            let editor = t.screen("create topic", |s| {
                s.contains("Topic title") && s.contains("Start a discussion with a title")
            })?;
            assert!(!shows_internals(&editor), "{editor}");
            support::record("new topic editor", mouse, &editor);
            t.send("Encoding")?;
            if mouse {
                t.click("Body")?;
            } else {
                t.send("\t")?;
            }
            t.send("Use UTF-8")?;
            submit(&mut t, mouse, "Save")?;
            let added = t.screen("independent thread", |s| {
                s.contains("Encoding") && s.contains("Use UTF-8") && s.contains("< Reply >")
            })?;
            assert!(!shows_internals(&added) && added.contains("Owner · "));
            support::record("independent topic", mouse, &added);
            submit(&mut t, mouse, "Reply")?;
            let editor = t.screen("reply editor", |s| {
                s.contains("╭ Encoding ") && s.contains("Use UTF-8") && s.contains("Message")
            })?;
            assert!(!shows_internals(&editor), "{editor}");
            support::record("reply editor", mouse, &editor);
            t.send("Verify invalid bytes")?;
            post(&mut t, mouse)?;
            let replied = t.screen("chronological reply", |s| {
                s.contains("< Reply >")
                    && s.contains("Use UTF-8")
                    && s.contains("Verify invalid bytes")
            })?;
            assert!(!shows_internals(&replied));
            support::record("chronological reply", mouse, &replied);
            for (current, next) in [
                ("Reply", "Ask planner"),
                ("Ask planner", "Challenge"),
                ("Challenge", "Promote"),
            ] {
                choose(&mut t, mouse, "Action", current)?;
                t.screen(next, |s| s.contains(&format!("< {next} >")))?;
            }
            submit(&mut t, mouse, "Promote")?;
            let editor = t.screen("promote editor", |s| s.contains("Message to promote"))?;
            assert!(editor.contains("Verify invalid bytes") && !shows_internals(&editor));
            support::record("promote editor", mouse, &editor);
            t.send("\tInvalid bytes")?;
            submit(&mut t, mouse, "Save")?;
            let promoted = t.screen("promoted thread", |s| {
                s.contains("Promoted from “Encoding”") && s.contains("Verify invalid bytes")
            })?;
            support::record("promoted reply with origin", mouse, &promoted);
            for (current, next) in [
                ("Reply", "Ask planner"),
                ("Ask planner", "Challenge"),
                ("Challenge", "Promote"),
            ] {
                choose(&mut t, mouse, "Action", current)?;
                t.screen(next, |s| s.contains(&format!("< {next} >")))?;
            }
            submit(&mut t, mouse, "Promote")?;
            let duplicate = t.screen("nothing left to promote", |s| {
                s.contains("This topic has no message to promote")
            })?;
            support::record("nothing to promote", mouse, &duplicate);
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
            f.shutdown()?;

            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            let reopened = t.screen("topics after reopening", |s| {
                s.contains("Storage · 1 message")
                    && s.contains("Encoding · 2 messages")
                    && s.contains("Invalid bytes · 1 message")
            })?;
            assert!(!reopened.contains("#2 ·") && !reopened.contains("from topic"));
            support::record("topics after restart", mouse, &reopened);
            submit(&mut t, mouse, "Open")?;
            t.observe("original topic reopened", |s| {
                s.contains("Use an atomic rename")
            })?;
            choose(&mut t, mouse, "Action", "Reply")?;
            let ask = t.screen("planner selected", |s| s.contains("< Ask planner >"))?;
            support::record("ask the planner", mouse, &ask);
            submit(&mut t, mouse, "Ask planner")?;
            let editor = t.screen("planner question editor", |s| {
                s.contains("Ask planner · Storage")
            })?;
            support::record("ask planner editor", mouse, &editor);
            t.send("Which encoding?")?;
            post(&mut t, mouse)?;
            let answer = t.screen("planner answer in topic", |s| {
                s.contains("planner codex/planning") && s.contains("Use UTF-8.")
            })?;
            support::record("planner answer", mouse, &answer);
            for (current, next) in [("Reply", "Ask planner"), ("Ask planner", "Challenge")] {
                choose(&mut t, mouse, "Action", current)?;
                t.screen(next, |s| s.contains(&format!("< {next} >")))?;
            }
            submit(&mut t, mouse, "Challenge")?;
            let editor = t.screen("planner challenge editor", |s| {
                s.contains("Challenge · Storage")
            })?;
            support::record("challenge editor", mouse, &editor);
            t.send("Challenge atomic rename")?;
            post(&mut t, mouse)?;
            let critique = t.screen("critique in topic", |s| {
                s.contains("planner challenge ready") && s.contains("previous file readable.")
            })?;
            support::record("adversarial critique", mouse, &critique);
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
            assert_eq!(discussion(&f)?[2]["origin"]["topic"], 2);
            f.shutdown()?;
        }
    }
    Ok(())
}

#[test]
fn pty_live_comment_survives_pause_before_and_after_ack() -> Result {
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            let f = setup_with_observer()?;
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
            submit(&mut t, mouse, "Reply")?;
            t.screen("live reply editor", |s| {
                s.contains("╭ Live guidance ") && s.contains("[Save]") && !shows_internals(s)
            })?;
            t.send("Use the final marker")?;
            post(&mut t, mouse)?;
            marker(&f, "planning-live")?;
            let pending = t.screen("live planner queue", |s| {
                s.contains("planner reply pending · to executor:")
                    && s.contains("queued")
                    && s.contains("Use the final marker")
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
                s.contains("planner replied · to executor: delivered")
                    && s.contains("(attempt #1)")
                    && s.contains("Keep the test marker stable")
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
            f.shutdown()?;
        }
    }
    Ok(())
}

#[test]
fn pty_discussion_retries_a_stale_editor_and_shows_planner_failure_and_question() -> Result {
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            let f = Fixture::with_observer()?;
            support::write_executable(&file(&f, "bin/codex"), PROVIDER)?;
            Service::open(f.db()?, &f.root, None)?.save_new_project_defaults(&Default::default())?;
            f.add("Plan the result")?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            submit(&mut t, mouse, "New topic")?;
            t.screen("new topic editor", |s| s.contains("Topic title"))?;
            f.ok(&["edit", "1", "--title", "Revise the result"])?;
            t.send("Output paths")?;
            if mouse {
                t.click("Body")?;
            } else {
                t.send("\t")?;
            }
            t.send("Keep the existing paths")?;
            submit(&mut t, mouse, "Save")?;
            let conflict = t.screen("stale editor retains text", |s| {
                s.contains("Task changed while you were editing.")
                    && s.contains("Keep the existing paths")
                    && s.contains("Output paths")
            })?;
            support::record("stale editor retains text", mouse, &conflict);
            assert!(discussion(&f)?.as_array().unwrap().is_empty());
            submit(&mut t, mouse, "Save")?;
            t.screen("retry saves the draft", |s| {
                s.contains("╭ Output paths ") && s.contains("Keep the existing paths")
            })?;
            let saved = discussion(&f)?;
            assert_eq!(saved[0]["messages"][0]["revision"], 2);
            assert_eq!(saved[0]["messages"].as_array().unwrap().len(), 1);

            choose(&mut t, mouse, "Action", "Reply")?;
            t.screen("ask selected", |s| s.contains("< Ask planner >"))?;
            submit(&mut t, mouse, "Ask planner")?;
            t.screen("ask editor", |s| s.contains("Ask planner · Output paths"))?;
            t.send("Where should the output go?")?;
            post(&mut t, mouse)?;
            let failure = t.screen("planner failure with recovery action", |s| {
                s.contains("planner failed") && s.contains("then use Ask planner")
            })?;
            assert!(!failure.contains("command conflict"));
            support::record("planner failure with recovery action", mouse, &failure);
            assert!(
                discussion(&f)?[0]["messages"][1]["planner_error"]
                    .as_str()
                    .unwrap()
                    .starts_with("Configure a planning model")
            );
            close(&mut t, mouse)?;

            f.ok(&[
                "model-default",
                "planning",
                "--provider",
                "codex",
                "--model",
                "planning",
            ])?;
            f.ok(&[
                "discussion",
                "1",
                "topic",
                "Fallback paths",
                "Ask what is unresolved",
                "--plan",
            ])?;
            open(&mut t, mouse)?;
            t.screen("second topic available", |s| {
                s.contains("Fallback paths · 2 messages")
                    || s.contains("Fallback paths · 1 message")
            })?;
            if !mouse {
                t.send("\t")?;
            }
            choose(&mut t, mouse, "Topic", "Output paths")?;
            t.screen("second topic selected", |s| {
                s.contains("< Fallback paths >")
            })?;
            submit(&mut t, mouse, "Open")?;
            let unanswered = t.screen("unanswered planner question", |s| {
                s.contains("planner codex/planning · ")
                    && s.contains("open question")
                    && s.contains("What is the fallback directory?")
            })?;
            support::record("unanswered planner question", mouse, &unanswered);
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
            f.shutdown()?;
        }
    }
    Ok(())
}

fn live_constraint(f: &Fixture) -> Result<Value> {
    f.ok(&[
        "--actor",
        "Mira",
        "discussion",
        "1",
        "reply",
        "1",
        "Keep the existing output paths",
        "--kind",
        "constraint",
    ])
}

#[test]
fn pty_final_boundary_shows_planner_wait_and_forwards_failed_constraint() -> Result {
    let f = setup_with_observer()?;
    let ready = f.scratch.snapshot()?;
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            ready.restore()?;
            f.ok(&[
                "discussion",
                "1",
                "topic",
                "Output paths",
                "Discuss output locations",
            ])?;
            for hold in [
                "hold-initial",
                "hold-constraint-planner",
                "hold-fallback",
                "hold-commit",
            ] {
                fs::write(file(&f, hold), "")?;
            }
            support::write_executable(
                &f.root.join(".git/hooks/pre-commit"),
                r#"#!/bin/sh
touch "$HOME/committing"
while [ -f "$HOME/hold-commit" ]; do sleep 0.05; done
"#,
            )?;
            f.ok(&["run", "--background"])?;
            marker(&f, "initial-started")?;
            assert_eq!(live_constraint(&f)?["posted"]["attempt"], 1);
            marker(&f, "planning-constraint")?;

            let challenged = f.ok(&[
                "--actor",
                "Jo",
                "discussion",
                "1",
                "challenge",
                "1",
                "Challenge a live design",
            ])?;
            assert!(challenged["posted"]["attempt"].is_null());
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            submit(&mut t, mouse, "Open")?;
            let challenge = t.screen("challenge during execution", |s| {
                s.contains("planner challenge pending") && s.contains("next attempt only")
            })?;
            support::record("challenge during execution", mouse, &challenge);
            close(&mut t, mouse)?;
            fs::remove_file(file(&f, "hold-initial"))?;
            let waiting = t.screen("final boundary waits for planner", |s| {
                s.contains("Waiting for the planner on message #2")
            })?;
            support::record("waiting for the planner", mouse, &waiting);
            fs::remove_file(file(&f, "hold-constraint-planner"))?;
            marker(&f, "fallback-started")?;
            let ended = t.screen("planner wait ended", |s| {
                s.contains("Planner wait ended for message #2")
            })?;
            support::record("planner wait ended", mouse, &ended);
            let receipt = status(&f, 1, "delivery", "delivered")?;
            assert_eq!(receipt[0]["messages"][1]["planning"], "failed");
            let prompt = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
            assert_eq!(prompt.matches("Keep the existing output paths").count(), 1);
            assert!(!prompt.contains("Watch interruption during a rename."));
            fs::remove_file(file(&f, "hold-fallback"))?;
            marker(&f, "committing")?;

            let late = f.ok(&[
                "discussion",
                "1",
                "topic",
                "Late discussion",
                "After the final boundary",
            ])?;
            assert!(late["posted"]["attempt"].is_null());
            support::eventually("planner answered the late message", || {
                let topics = discussion(&f)?;
                Ok((topics[1]["messages"][0]["planning"] == "ready").then_some(()))
            })?;
            open(&mut t, mouse)?;
            t.observe("late topic available", |s| s.contains("Late discussion"))?;
            if !mouse {
                t.send("\t")?;
            }
            choose(&mut t, mouse, "Topic", "Output paths")?;
            t.observe("late topic selected", |s| s.contains("< Late discussion >"))?;
            submit(&mut t, mouse, "Open")?;
            let late_frame = t.screen("post-seal message", |s| {
                s.contains("After the final boundary")
                    && s.contains("planner replied · next attempt only")
            })?;
            support::record("after the final boundary", mouse, &late_frame);
            close(&mut t, mouse)?;
            fs::remove_file(file(&f, "hold-commit"))?;
            t.observe("same attempt finishes without a pause", support::finished)?;
            t.send("q")?;
            t.finish()?;
            let db = f.db()?;
            let steps: i64 = db.connection().query_row(
                "SELECT count(*) FROM attempt_steps WHERE attempt_id=1 AND role='execution'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(steps, 2);
            let waits: i64 = db.connection().query_row(
                "SELECT count(*) FROM events WHERE attempt_id=1 AND kind='discussion.wait'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(waits, 2);
            drop(db);
            f.shutdown()?;
        }
    }
    Ok(())
}

#[test]
fn late_comment_reopens_verification_and_unacknowledged_input_retries_in_a_fresh_session() -> Result
{
    let f = setup_with_observer()?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Live guidance",
        "Keep the result reviewed",
    ])?;
    fs::write(file(&f, "hold-review"), "")?;
    fs::write(file(&f, "allow-live-plan"), "")?;
    f.ok(&["run", "--background"])?;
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
    f.ok(&["run", "--background"])?;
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
    assert!(replacement_prompt.contains("Discussion input delivered earlier in this attempt"));
    assert!(
        replacement_prompt.contains("Topic #1 · message #2 by human Riley · planner messages #3")
    );
    assert!(
        replacement_prompt.contains("Topic #1 · message #4 by human Mira · planner messages #5")
    );

    // The same replacement session keeps both acknowledged inputs over another pause.
    f.ok(&["pause"])?;
    fs::write(file(&f, "allow-relay"), "")?;
    f.ok(&["run"])?;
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
    f.shutdown()?;
    Ok(())
}

#[test]
fn failed_constraint_retries_if_paused_before_executor_acknowledgement() -> Result {
    let f = setup_with_observer()?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Paths",
        "Discuss output locations",
    ])?;
    for hold in ["hold-initial", "hold-fallback", "no-fallback-receipt"] {
        fs::write(file(&f, hold), "")?;
    }
    f.ok(&["run", "--background"])?;
    marker(&f, "initial-started")?;
    let posted = live_constraint(&f)?;
    assert_eq!(posted["posted"]["attempt"], 1);
    let failed = status(&f, 1, "planning", "failed")?;
    assert_eq!(failed[0]["messages"][1]["delivery"], "queued");
    assert!(failed[0]["messages"][1]["delivered_step"].is_null());
    fs::remove_file(file(&f, "hold-initial"))?;
    marker(&f, "fallback-started")?;
    f.ok(&["pause"])?;
    assert_eq!(discussion(&f)?, failed);
    fs::remove_file(file(&f, "no-fallback-receipt"))?;
    fs::remove_file(file(&f, "hold-fallback"))?;
    f.ok(&["run"])?;
    let prompt = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    assert!(prompt.contains("Discussion input for the executor · revision 1 · attempt #1"));
    assert!(prompt.contains(
        "Topic #1 · message #2 · constraint · human Mira (planner failed)\nKeep the existing output paths"
    ));
    let delivered = status(&f, 1, "delivery", "delivered")?;
    assert_eq!(delivered[0]["messages"][1]["planning"], "failed");
    assert!(delivered[0]["messages"][1]["delivered_step"].is_number());
    let db = f.db()?;
    let sessions: i64 = db.connection().query_row(
        "SELECT count(DISTINCT session_id) FROM attempt_steps WHERE role='execution'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(sessions, 2);
    assert_eq!(
        f.ok(&["show", "1"])?["attempts"].as_array().unwrap().len(),
        1
    );
    f.shutdown()?;
    Ok(())
}

#[test]
fn briefing_planner_wait_ends_on_pause_and_is_recorded_again_on_resume() -> Result {
    let f = setup_with_observer()?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Paths",
        "Use the final marker",
        "--plan",
    ])?;
    marker(&f, "planning-live")?;
    let wait_events = || -> Result<Vec<String>> {
        let events = f.ok(&["events"])?;
        Ok(events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "discussion.wait")
            .map(|event| event["message"].as_str().unwrap().to_owned())
            .collect())
    };
    let wait_count = |count| {
        support::eventually("planner wait events", || {
            Ok((wait_events()?.len() == count).then_some(()))
        })
    };
    f.ok(&["run", "--background"])?;
    wait_count(1)?;
    assert!(!file(&f, "initial-started").exists());
    f.ok(&["pause"])?;
    wait_count(2)?;
    f.ok(&["run", "--background"])?;
    wait_count(3)?;
    fs::write(file(&f, "allow-live-plan"), "")?;
    marker(&f, "initial-started")?;
    f.state("succeeded")?;
    assert_eq!(
        wait_events()?,
        [
            "Waiting for the planner on message #1",
            "Planner wait ended for message #1",
            "Waiting for the planner on message #1",
            "Planner wait ended for message #1",
        ]
    );
    f.shutdown()?;
    Ok(())
}

#[test]
fn queued_planning_restarts_and_its_brief_stays_with_the_selected_revision() -> Result {
    let f = setup_with_observer()?;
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
    f.shutdown()?;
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

    f.ok(&["run"])?;
    let prompt = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    assert!(prompt.contains("Task conversation briefing · revision 2"));
    assert!(prompt.contains("Revision-two constraint"));
    assert!(!prompt.contains("Revision-one hint"));
    assert!(!prompt.contains("FINAL-MARKER"));
    f.shutdown()?;

    f.ok(&["project-delete", "1", "--confirm", "project"])?;
    let db = f.db()?;
    for table in [
        "discussion_topics",
        "discussion_messages",
        "discussion_reads",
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

#[test]
fn pty_owner_answers_an_ai_question_and_reads_replies_that_arrive_while_open() -> Result {
    let ai = ["--actor-kind", "ai", "--actor", "worker"];
    for (width, height) in [(70, 22), (100, 28), (140, 45)] {
        for mouse in [false, true] {
            let f = setup_with_observer()?;
            f.ok(&[
                "discussion",
                "1",
                "topic",
                "Fallback paths",
                "Ask what is unresolved",
                "--plan",
            ])?;
            support::eventually("planner question", || {
                Ok((discussion(&f)?[0]["messages"].as_array().unwrap().len() == 2).then_some(()))
            })?;
            f.ok(&[
                "discussion",
                "1",
                "reply",
                "1",
                "Checking the project layout.",
            ])?;
            f.ok(&[
                ai[0],
                ai[1],
                ai[2],
                ai[3],
                "discussion",
                "1",
                "reply",
                "1",
                "Waiting for the directory.",
            ])?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            submit(&mut t, mouse, "Open")?;
            let thread = t.screen("topic with several messages", |s| {
                s.contains("< Reply >") && s.contains("Waiting for the directory.")
            })?;
            assert!(thread.contains("Owner · "), "{thread}");
            assert!(thread.contains("worker · "), "{thread}");
            assert!(!shows_internals(&thread), "{thread}");
            support::record("topic with owner and AI messages", mouse, &thread);

            submit(&mut t, mouse, "Reply")?;
            let editor = t.screen("answer editor", |s| {
                s.contains("[Save]") && s.contains("answers the open question")
            })?;
            assert!(!shows_internals(&editor), "{editor}");
            support::record("answer editor", mouse, &editor);
            t.send("Use the cache directory.")?;
            post(&mut t, mouse)?;
            let answered = t.screen("question answered", |s| {
                s.contains("< Reply >")
                    && s.contains("Use the cache directory.")
                    && !s.contains("open question")
            })?;
            support::record("answered question", mouse, &answered);
            let stored = discussion(&f)?;
            let answer = &stored[0]["messages"][4];
            assert_eq!(answer["kind"], "answer");
            assert_eq!(answer["reply_to"], stored[0]["messages"][1]["id"]);
            assert_eq!(answer["author_kind"], "human");

            // A reply that arrives while the topic is open is read at once.
            f.ok(&[
                ai[0],
                ai[1],
                ai[2],
                ai[3],
                "discussion",
                "1",
                "reply",
                "1",
                "Thanks, continuing.",
            ])?;
            let arrived = t.screen("AI reply arrives in the open topic", |s| {
                s.contains("Thanks, continuing.")
            })?;
            support::record("AI reply while the topic is open", mouse, &arrived);
            support::eventually("read position follows the open topic", || {
                Ok((counts(&f.ok(&["show", "1"])?) == (6, 0)).then_some(()))
            })?;
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
            f.shutdown()?;
        }
    }
    Ok(())
}
