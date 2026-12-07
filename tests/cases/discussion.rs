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
if [ "$model" = execution ]; then
 touch "$HOME/initial-started"
 while [ -f "$HOME/hold-initial" ]; do sleep 0.05; done
 printf 'verified\n' > result.txt
fi
reply '{\"outcome\":\"complete\",\"summary\":\"Verified result\",\"question\":null,\"direction\":{\"call\":\"improving\",\"evidence\":\"The work is closer to done.\",\"plan\":null,\"question\":null},\"criteria\":[{\"ordinal\":1,\"passed\":true,\"evidence\":\"Verified result.txt\"}],\"findings\":[]}'
"#;

fn setup() -> Result<Fixture> {
    let f = Fixture::new()?;
    support::write_executable(&f.scratch.path().join("bin/codex"), PROVIDER)?;
    f.add("Discuss the result")?;
    Ok(f)
}

fn discussion(f: &Fixture) -> Result<Value> {
    Ok(f.ok(&["discussion", "1"])?["topics"].clone())
}

fn file(f: &Fixture, name: &str) -> PathBuf {
    f.scratch.path().join(name)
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
            assert_eq!(ai["topics"][0]["messages"][1]["role"], "planner");
            assert_eq!(counts(&f.ok(&["show", "1"])?), (3, 2));
            let still_new = t.still("AI read leaves the count new", |s| queue_count(s, "3 +2"))?;
            support::record("AI read leaves the count new", mouse, &still_new);

            open(&mut t, mouse)?;
            let opened = t.still("owner opened both topics", |s| {
                s.contains("An AI topic opener") && s.contains("An AI reply")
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
fn cli_discussion_is_topics_and_plain_messages_with_the_authors_role() -> Result {
    let f = setup()?;
    f.ok(&["discussion", "1", "topic", "Encoding", "Which encoding?"])?;
    f.ok(&[
        "--actor-kind",
        "ai",
        "--actor",
        "remediator codex/x",
        "discussion",
        "1",
        "reply",
        "1",
        "Use UTF-8.",
    ])?;
    f.ok(&[
        "--actor-kind",
        "ai",
        "--actor",
        "owner",
        "discussion",
        "1",
        "reply",
        "1",
        "An agent is never the owner.",
    ])?;
    let topics = discussion(&f)?;
    let messages = topics[0]["messages"].as_array().unwrap();
    let authors: Vec<_> = messages
        .iter()
        .map(|m| (m["role"].as_str(), m["author_kind"].as_str()))
        .collect();
    assert_eq!(
        authors,
        [
            (Some("owner"), Some("human")),
            (Some("remediator"), Some("ai")),
            (Some("ops"), Some("ai")),
        ]
    );
    let mut fields: Vec<_> = messages[0].as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(
        fields,
        [
            "author",
            "author_kind",
            "body",
            "created_at_ms",
            "id",
            "revision",
            "role"
        ]
    );
    let printed = f.process().args(["discussion", "1"]).output()?;
    let printed = String::from_utf8(printed.stdout)?;
    for line in [
        "#1 · v1 · owner\n",
        "#2 · v1 · remediator (codex/x)\n",
        "#3 · v1 · ops (owner)\n",
    ] {
        assert!(printed.contains(line), "{printed}");
    }
    for removed in [
        &["discussion", "1", "challenge", "1", "Challenge it"][..],
        &["discussion", "1", "promote", "1", "A topic"],
        &["discussion", "1", "reply", "1", "Text", "--kind", "hint"],
        &["discussion", "1", "reply", "1", "Text", "--reply-to", "1"],
        &["discussion", "1", "reply", "1", "Text", "--plan"],
    ] {
        let refused = f.process().args(removed).output()?;
        assert_eq!(refused.status.code(), Some(2), "{removed:?}");
    }
    assert_eq!(discussion(&f)?[0]["messages"].as_array().unwrap().len(), 3);

    f.ok(&["project-delete", "1", "--confirm", "project"])?;
    let db = f.db()?;
    for table in [
        "discussion_topics",
        "discussion_messages",
        "discussion_reads",
    ] {
        let count =
            db.connection()
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get::<_, i64>(0)
                })?;
        assert_eq!(count, 0, "{table}");
    }
    Ok(())
}

/// A message needs no delivery state: the worker reads the stored discussion every turn,
/// including the turn that resumes an interrupted attempt.
#[test]
fn a_resumed_worker_reads_what_was_said_while_its_turn_was_interrupted() -> Result {
    let f = setup()?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Guidance",
        "Said before the run",
    ])?;
    fs::write(file(&f, "hold-initial"), "")?;
    f.ok(&["run", "--background"])?;
    support::eventually("worker turn started", || {
        Ok(file(&f, "initial-started").exists().then_some(()))
    })?;
    let first = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    assert!(first.contains("Said before the run"), "{first}");
    f.ok(&["discussion", "1", "reply", "1", "Said while it was running"])?;
    f.ok(&["pause"])?;
    f.wait_task_state("paused")?;
    fs::remove_file(file(&f, "hold-initial"))?;
    f.ok(&["run"])?;
    let task = f.wait_task_state("done")?;
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);
    let resumed = fs::read_to_string(file(&f, "discussion-prompt-execution"))?;
    for text in [
        "Task discussion.",
        "#1 · v1 · owner",
        "Said before the run",
        "Said while it was running",
    ] {
        assert!(resumed.contains(text), "missing {text}: {resumed}");
    }
    // Reviewers and the final judge read the brief, which carries what ops could not brief.
    for role in ["review", "validation"] {
        let prompt = fs::read_to_string(file(&f, &format!("discussion-prompt-{role}")))?;
        for text in ["Task brief v2", "Said while it was running"] {
            assert!(prompt.contains(text), "missing {text}: {prompt}");
        }
    }
    f.shutdown()?;
    Ok(())
}

/// Whether a Discussion screen offers an ID, a message kind or a removed action.
fn shows_internals(screen: &str) -> bool {
    [
        "topic #",
        "message #",
        "Message #",
        "kind",
        "Reply to",
        "ID",
        "Ask planner",
        "Challenge",
        "Promote",
        "Knowledge",
    ]
    .iter()
    .any(|text| screen.contains(text))
}

pub(super) fn open(terminal: &mut Terminal, mouse: bool) -> Result {
    terminal.still("task controls", |s| {
        s.contains("#1 ") && (s.contains("[d Discussion]") || s.contains("[F8 More]"))
    })?;
    press(terminal, mouse, "d Discussion", "d")?;
    terminal.screen("discussion", |s| s.contains("Task #1 · Discussion"))?;
    Ok(())
}
pub(super) fn close(terminal: &mut Terminal, mouse: bool) -> Result {
    press(terminal, mouse, "Close", "\x1b")?;
    terminal.screen("discussion closed", |s| !s.contains("[Close]"))?;
    Ok(())
}

pub(super) fn submit(terminal: &mut Terminal, mouse: bool, label: &str) -> Result {
    if mouse {
        terminal.click(label)
    } else {
        terminal.send("\x13")
    }
}

/// Posts the message in the single text box: Enter, or the Save button.
pub(super) fn post(terminal: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        terminal.click("Save")
    } else {
        terminal.send("\r")
    }
}

/// Switches the Action choice, which has the keyboard focus when the dialog opens.
fn choose_new_topic(terminal: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        terminal.click_after("Action", "Reply")?;
    } else {
        terminal.send("\x1b[C")?;
    }
    terminal.screen("new topic selected", |s| s.contains("< New topic >"))?;
    Ok(())
}

/// Types the title and message of a new topic and saves it.
pub(super) fn fill_topic(terminal: &mut Terminal, mouse: bool, title: &str, body: &str) -> Result {
    terminal.send(title)?;
    if mouse {
        terminal.click("Body")?;
    } else {
        terminal.send("\t")?;
    }
    terminal.send(body)?;
    submit(terminal, mouse, "Save")
}

#[test]
fn pty_discussion_offers_only_reply_and_new_topic() -> Result {
    let f = setup()?;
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
            submit(&mut t, mouse, "New topic")?;
            let editor = t.screen("create topic", |s| {
                s.contains("Topic title") && s.contains("Start a discussion with a title")
            })?;
            assert!(!shows_internals(&editor), "{editor}");
            support::record("new topic editor", mouse, &editor);
            fill_topic(&mut t, mouse, "Storage", "Use an atomic rename")?;
            let added = t.screen("first topic", |s| {
                s.contains("── Storage ──") && s.contains("< Reply >")
            })?;
            assert!(added.contains("owner · "), "{added}");
            assert!(!shows_internals(&added), "{added}");
            support::record("first topic", mouse, &added);

            choose_new_topic(&mut t, mouse)?;
            submit(&mut t, mouse, "New topic")?;
            t.screen("second topic editor", |s| s.contains("Topic title"))?;
            fill_topic(&mut t, mouse, "Encoding", "Use UTF-8")?;
            let both = t.screen("both topics", |s| {
                s.contains("── Encoding ──") && s.contains("< Encoding >")
            })?;
            assert!(both.contains("Use an atomic rename"), "{both}");
            support::record("two topics", mouse, &both);

            // The other topic is chosen for the reply.
            if mouse {
                t.click_after("Action", "Encoding")?;
            } else {
                t.send("\t\x1b[C")?;
            }
            t.screen("older topic selected", |s| s.contains("< Storage >"))?;
            submit(&mut t, mouse, "Reply")?;
            let editor = t.screen("reply editor", |s| {
                s.contains("╭ Storage ") && s.contains("Use an atomic rename")
            })?;
            assert!(!editor.contains("Use UTF-8"), "{editor}");
            assert!(!shows_internals(&editor), "{editor}");
            support::record("reply editor", mouse, &editor);
            t.send("Sync the file first")?;
            post(&mut t, mouse)?;
            let replied = t.screen("reply posted", |s| {
                s.contains("Sync the file first") && s.contains("< Storage >")
            })?;
            assert!(!shows_internals(&replied), "{replied}");
            support::record("reply posted", mouse, &replied);
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;

            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            let reopened = t.screen("discussion after reopening", |s| {
                s.contains("Sync the file first") && s.contains("< Storage >")
            })?;
            support::record("discussion after restart", mouse, &reopened);
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
            let stored = discussion(&f)?;
            assert_eq!(stored[0]["messages"][1]["body"], "Sync the file first");
            assert_eq!(stored[1]["messages"].as_array().unwrap().len(), 1);
        }
    }
    Ok(())
}

#[test]
fn pty_discussion_retries_a_stale_editor() -> Result {
    let f = setup()?;
    let ready = f.scratch.snapshot()?;
    for (width, height) in [(100, 28), (140, 45)] {
        for mouse in [false, true] {
            ready.restore()?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            submit(&mut t, mouse, "New topic")?;
            t.screen("new topic editor", |s| s.contains("Topic title"))?;
            f.ok(&["edit", "1", "--title", "Revise the result"])?;
            fill_topic(&mut t, mouse, "Output paths", "Keep the existing paths")?;
            let conflict = t.screen("stale editor retains text", |s| {
                s.contains("Task changed while you were editing.")
                    && s.contains("Keep the existing paths")
                    && s.contains("Output paths")
            })?;
            support::record("stale editor retains text", mouse, &conflict);
            assert!(discussion(&f)?.as_array().unwrap().is_empty());
            submit(&mut t, mouse, "Save")?;
            t.screen("retry saves the draft", |s| {
                s.contains("── Output paths ──") && s.contains("Keep the existing paths")
            })?;
            let saved = discussion(&f)?;
            assert_eq!(saved[0]["messages"][0]["revision"], 2);
            assert_eq!(saved[0]["messages"].as_array().unwrap().len(), 1);
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}

#[test]
fn pty_discussion_shows_roles_and_replies_that_arrive_while_open() -> Result {
    let f = setup()?;
    f.ok(&["discussion", "1", "topic", "Fallback paths", "Where to?"])?;
    let ai = |name: &str, body: &str| {
        f.ok(&[
            "--actor-kind",
            "ai",
            "--actor",
            name,
            "discussion",
            "1",
            "reply",
            "1",
            body,
        ])
    };
    ai("worker", "Checking the project layout.")?;
    ai("remediator codex/x", "The cache is writable.")?;
    let asked = f.scratch.snapshot()?;
    for (width, height) in [(70, 22), (100, 28), (140, 45)] {
        for mouse in [false, true] {
            asked.restore()?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, width, height)?;
            open(&mut t, mouse)?;
            let thread = t.screen("topic with several messages", |s| {
                s.contains("< Reply >") && s.contains("The cache is writable.")
            })?;
            for role in ["owner · ", "worker · ", "remediator (codex/x) · "] {
                assert!(thread.contains(role), "{thread}");
            }
            assert!(!shows_internals(&thread), "{thread}");
            support::record("topic with owner and AI messages", mouse, &thread);

            submit(&mut t, mouse, "Reply")?;
            t.screen("reply editor", |s| s.contains("[Save]"))?;
            t.send("Use the cache directory.")?;
            post(&mut t, mouse)?;
            t.screen("reply posted", |s| {
                s.contains("< Reply >") && s.contains("Use the cache directory.")
            })?;

            // A reply that arrives while the discussion is open is read at once.
            ai("claude", "Thanks, continuing.")?;
            let arrived = t.screen("AI reply arrives in the open discussion", |s| {
                s.contains("Thanks, continuing.")
            })?;
            assert!(arrived.contains("ops (claude) · "), "{arrived}");
            support::record("AI reply while the discussion is open", mouse, &arrived);
            support::eventually("read position follows the open discussion", || {
                Ok((counts(&f.ok(&["show", "1"])?) == (5, 0)).then_some(()))
            })?;
            close(&mut t, mouse)?;
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}
