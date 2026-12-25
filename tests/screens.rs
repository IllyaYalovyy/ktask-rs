//! The same journeys on the screens, in a real terminal, by keyboard and by mouse.
mod support;
use std::os::unix::fs::PermissionsExt;
use support::{FILLS_THE_DISK, Terminal, World};

const FOLLOW_UP: &str = r#"{"follow_ups":[{"title":"Remember the name","why":"People type it every day.",
    "who":"Everyone.","if_skipped":"It feels unfinished.","advice":"Do it.","technical":"src","complexity":"S","caused_by_task":true}]}"#;

/// An editor that replaces the first line that starts with `<!--` after `heading`.
fn editor(world: &World, script: &str) {
    let file = world.path("bin/editor");
    std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn add_run_watch_and_judge_a_task_by_keyboard() {
    let world = World::reviewed();
    editor(
        &world,
        r#"echo "$1" >> "$FAKE/opened"; printf '# Title\nGreet people\n# Goal\nMake them feel welcome\n# Complexity\nhuge\n' > "$1""#,
    );
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "report.1.json",
        r#"{"known_limits":["A greeting typed during a power cut is lost; left because it is rare."]}"#,
    );
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("The queue is empty.");
    screen.keys("a");
    screen.until("Press a to correct it");
    // The text that could not be saved is offered again.
    editor(
        &world,
        r#"echo "$1" >> "$FAKE/opened"; sed -i 's/^huge$/L/' "$1""#,
    );
    screen.keys("a");
    screen.until("#1 is saved.");
    // A correction reopens the same file, so the editor can return to where the owner
    // was; a new task's form is a file of its own, so the editor starts at its top.
    editor(&world, r#"echo "$1" >> "$FAKE/opened""#);
    screen.keys("a");
    screen.until("Nothing was changed.");
    let opened = std::fs::read_to_string(world.path("fake/opened")).unwrap();
    let opened: Vec<&str> = opened.lines().collect();
    assert_eq!(opened.len(), 3, "{opened:?}");
    assert!(
        opened[0] == opened[1] && opened[2] != opened[0],
        "{opened:?}"
    );
    screen.keys("r");
    screen.until("The queue is empty.");
    screen.keys("4");
    let history = screen.until("The user has it now.");
    assert!(
        history.contains("Delivered. Work 1 is done.")
            && history.contains("Demo 1.")
            && history.contains("Known limits")
            && history.contains("A greeting typed during a power cut is lost"),
        "{history}"
    );
    screen.keys("\r");
    let steps = screen.until("✓ start  →  ✓ design  →  ✓ implement");
    assert!(steps.contains("Delivered as "), "{steps}");
    // Down to the Lead's first step: the log, then the exact prompt it was given.
    screen.keys("\x1b[F\x1b[A\r");
    screen.until("Thinking about design.");
    screen.keys("x");
    screen.until("You are the Lead engineer of this project.");
    screen.keys("\x1b");
    screen.until("Activity, newest first");
    screen.keys("\x1b");
    screen.until("History, newest first");
    screen.keys("v");
    screen.until("♥");
    screen.keys("0g");
    let projects = screen.until("Results by workflow");
    assert!(projects.contains("Too early to say: 1 of 10"), "{projects}");
    assert!(
        projects.contains("Without repairs         100%"),
        "{projects}"
    );
    screen.quit();
}

#[test]
fn a_project_without_reports_is_told_why_their_comparison_is_empty() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "First", "--workflow", "solo"]);
    world.ok(&["run"]);
    let why = "No delivered task has a report of the Lead yet.";
    assert!(world.ok(&["stats", "report"]).contains(why));
    let mut screen = Terminal::open(&world, 160, 32);
    screen.until("0 Projects");
    screen.keys("0");
    screen.until("Results by all");
    screen.keys("gggg");
    let projects = screen.until("Results by report");
    assert!(projects.contains(why), "{projects}");
    screen.quit();
}

#[test]
fn lists_show_their_size_in_brackets_and_no_tab_is_lost_in_a_narrow_terminal() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake("report.1.json", FOLLOW_UP);
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    world.ok(&["add", "Second"]);
    let wide = Terminal::open(&world, 120, 32);
    wide.until(" 2 Queue (1)  3 Incoming (1)  4 History (1)  5 Discussion ");
    drop(wide);
    // Too long for one line: the last tabs go to the next one and still work.
    let mut narrow = Terminal::open(&world, 80, 24);
    let tabs = narrow.until("0 Projects");
    assert!(tabs.contains(" 4 History (1) "), "{tabs}");
    narrow.click("0 Projects");
    narrow.until("Selected project");
    narrow.quit();
}

#[test]
fn project_selection_sets_tab_counts_and_the_project_opened_by_a_tab() {
    let world = World::new();
    world.other_project(0);
    world.fake("work.1.sh", "touch ok");
    world.fake("report.1.json", FOLLOW_UP);
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    world.ok(&["add", "Toy queued"]);
    world.ok(&["say", "How is the project doing?"]);
    world.ok(&["__reply"]);

    let toy_tabs = "2 Queue (1)  3 Incoming (1)  4 History (1)  5 Discussion 1 new";
    let mut screen = Terminal::open(&world, 150, 40);
    screen.until(toy_tabs);
    screen.keys("0");
    screen.until("Selected project");
    screen.keys("\x1b[A");
    screen.wait("empty counts for the highlighted other project", |s| {
        s.contains("# other") && s.contains("2 Queue  3 Incoming  4 History  5 Discussion ")
    });

    // Changes to the highlighted project are reflected without leaving Projects.
    world.ok(&["-p", "other", "add", "Other queued"]);
    screen.until("2 Queue (1)  3 Incoming  4 History  5 Discussion ");
    screen.click("2 Queue (1)");
    screen.wait("the other project's queue", |s| {
        s.starts_with(" other ") && s.contains("Queue, in order") && s.contains("Other queued")
    });

    screen.keys("0");
    screen.until("Selected project");
    screen.click("toy                  ");
    screen.wait("counts for the highlighted toy project", |s| {
        s.contains("# toy") && s.contains(toy_tabs)
    });
    screen.keys("3");
    screen.wait("the toy project's incoming list", |s| {
        s.starts_with(" toy ") && s.contains(toy_tabs) && s.contains("Remember the name")
    });
    screen.quit();
}

#[test]
fn statistics_are_read_only_for_the_project_that_shows_them() {
    let world = World::new();
    world.other_project(0);
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "First", "--workflow", "solo"]);
    world.ok(&["run"]);
    let mut screen = Terminal::open(&world, 150, 40);
    screen.until("0 Projects");
    // Without this table the other project has no statistics to read.
    let other = world.path("mk4/projects/other/project.db");
    let other = rusqlite::Connection::open(other).unwrap();
    other.execute_batch("DROP TABLE findings").unwrap();
    screen.keys("0");
    screen.wait("the statistics of the selected project", |s| {
        s.contains("# toy") && s.contains("Delivered               1")
    });
    // They follow what is written elsewhere, and the comparison.
    world
        .db()
        .execute_batch("UPDATE tasks SET verdict='rejected'")
        .unwrap();
    screen.until("Rejected by you         100%");
    screen.keys("g");
    screen.until("Results by workflow");
    screen.quit();
}

#[test]
fn all_help_fits_in_a_twenty_row_terminal() {
    let world = World::new();
    let mut screen = Terminal::open(&world, 80, 20);
    screen.until("? help");
    screen.keys("?");
    let help = screen.until("change the screen");
    assert!(help.contains("select a row"), "{help}");
    assert!(help.contains("memory. All of it can be changed."), "{help}");
    screen.keys("\x1b");
    screen.without("change the screen");
    screen.quit();
}

#[test]
fn clicking_the_first_row_keeps_each_screen_open() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake("report.1.json", FOLLOW_UP);
    world.ok(&["add", "Finished task"]);
    world.ok(&["run"]);
    world.ok(&["add", "Queued task", "--goal", "First queued goal."]);
    world.ok(&["add", "Next task", "--goal", "Second queued goal."]);
    world.ok(&["say", "How is the project doing?"]);
    world.ok(&["__reply"]);
    let mut screen = Terminal::open(&world, 150, 60);

    // Help provides a visible response to an event after the row click, even when
    // the selected row was already highlighted and the click changes no text.
    let stays = |screen: &mut Terminal, row: &str, title: &str| {
        screen.click(row);
        screen.keys("?");
        let shown = screen.until("change the screen");
        assert!(shown.contains(title), "{title} disappeared:\n{shown}");
        screen.keys("\x1b");
        screen.without("change the screen");
    };

    screen.click("1 Current");
    screen.until("Activity, newest first");
    screen.click("2 Queue");
    screen.until("Queue, in order");
    stays(&mut screen, "○ #3    M", "Queue, in order");
    screen.click("○ #4    M");
    screen.until("Second queued goal.");
    screen.click("○ #3    M");
    screen.until("First queued goal.");
    stays(&mut screen, "○ #3    M", "Queue, in order");
    screen.click("3 Incoming");
    stays(&mut screen, "+ #2    S", "Incoming: nothing here runs");
    screen.click("4 History");
    stays(&mut screen, "✓ #1", "History, newest first");
    screen.click("[↵ Open]");
    let activity = screen.until("Activity, newest first");
    let first_step: String = activity
        .lines()
        .skip_while(|line| !line.contains("Activity, newest first"))
        .nth(2)
        .unwrap()
        .chars()
        .take(40)
        .collect();
    stays(&mut screen, &first_step, "Activity, newest first");
    screen.click("5 Discussion");
    stays(&mut screen, "  project ", "All topics, newest first");
    screen.until("[↹ To topics]");
    screen.click("9 Settings");
    stays(&mut screen, "│memory.md", "Every text that steers the work");
    screen.click("0 Projects");
    stays(&mut screen, "toy                  ", "Selected project");
    screen.click("[↵ Open]");
    screen.until("Activity, newest first");
    screen.quit();
}

#[test]
fn choose_from_incoming_and_write_to_the_lead_by_mouse() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake("report.1.json", FOLLOW_UP);
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("3 Incoming (1)");
    screen.click("3 Incoming");
    let incoming = screen.until("People type it every day.");
    assert!(
        incoming.contains("Suggested by the Lead after #1"),
        "{incoming}"
    );
    screen.click("[d Discuss]");
    screen.click("[w Write]");
    screen.until("[Enter OK]");
    // What lies behind a dialog does not react.
    screen.click("4 History");
    screen.keys("Why now?");
    screen.until("Why now?");
    screen.click("[Enter OK]");
    let talk = screen.until("Understood.");
    assert!(talk.contains("Remember the name"), "{talk}");
    screen.click("Why now?");
    screen.click("[e Edit]");
    screen.until("Edit your message");
    screen.keys(" Really?");
    screen.click("[Enter OK]");
    screen.until("edited");
    screen.click("3 Incoming");
    screen.click("[v Approve]");
    screen.until("Nothing new.");
    screen.click("2 Queue");
    screen.until("○ #2    S  Remember the name");
    screen.click("[c Cancel]");
    screen.until("The Lead learns from it.");
    screen.keys("Not useful");
    screen.click("[Enter OK]");
    screen.until("The queue is empty.");
    screen.click("4 History");
    screen.until("Remember the name");
    assert!(world.ok(&["show", "2"]).contains("Not useful"));
    screen.quit();
}

#[test]
fn an_item_in_incoming_is_marked_done_and_goes_to_history_without_being_delivered() {
    let world = World::new();
    world.ok(&[
        "add",
        "--incoming",
        "--goal",
        "It was fixed by hand.",
        "Already fixed",
    ]);
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("3 Incoming (1)");
    screen.click("3 Incoming");
    screen.until("It was fixed by hand.");
    screen.keys("m");
    screen.until("Mark #1 as done. Why?");
    screen.keys("Done on Friday\r");
    screen.until("Nothing new.");
    screen.click("4 History");
    screen.until("Already fixed");
    let shown = world.ok(&["show", "1"]);
    assert!(shown.contains("Marked as done: Done on Friday"), "{shown}");
    screen.quit();
}

#[test]
fn a_message_edited_after_its_summary_is_read_as_it_is_now() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 3");
    world.fake(
        "summary.1.json",
        r#"{"asked":"{{owner_header}} Make it blue, please.","summary":"The Lead agreed."}"#,
    );
    world.ok(&["say", "Make it blue, please."]);
    world.ok(&["__reply"]);
    assert!(world.prompt("summary.1").contains("Make it blue, please."));
    let mut screen = Terminal::open(&world, 120, 32);
    screen.click("5 Discussion");
    screen.until("Make it blue, please.");
    screen.click("Make it blue, please.");
    screen.click("[e Edit]");
    screen.until("Edit your message");
    screen.keys(" Green, not blue.");
    screen.click("[Enter OK]");
    screen.until("edited");
    screen.quit();
    // Waits for the reply that the edit started.
    world.ok(&["__reply"]);
    for turn in ["reply.2", "summary.2"] {
        let prompt = world.prompt(turn);
        assert!(
            prompt.contains("Make it blue, please. Green, not blue.")
                && !prompt.contains("The Lead agreed."),
            "{turn}: {prompt}"
        );
    }
}

#[test]
fn a_missing_request_in_a_summary_can_be_seen_and_recovered() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 3");
    world.fake(
        "summary.1.json",
        &serde_json::json!({
            "asked": "{{owner_header}} Paint it blue.",
            "summary": format!("The Lead agreed.\n{}\nEnd of the summary.", "More discussion context.\n".repeat(12)),
        }).to_string(),
    );
    world.ok(&["add", "Paint"]);
    world.ok(&["say", "--task", "1", "Paint it blue. Keep the old frame."]);
    world.ok(&["__reply"]);
    let mut screen = Terminal::open(&world, 80, 24);
    screen.until("toy");
    screen.keys("5");
    screen.until("[u Summary]");
    screen.click("[u Summary]");
    let summary = screen.until("What else was said");
    assert!(
        summary.contains("Paint it blue.") && summary.contains("The Lead agreed."),
        "{summary}"
    );
    assert!(!summary.contains("Keep the old frame."), "{summary}");
    assert!(
        summary.contains("Covers the first 2 of 2 messages."),
        "{summary}"
    );
    println!("Summary with omitted request:\n{summary}");
    screen.keys("\x1b[6~\x1b[6~");
    let end = screen.until("End of the summary.");
    println!("End of the summary after scrolling:\n{end}");
    screen.click("[u Messages]");
    let messages = screen.until("Keep the old frame.");
    println!("Original discussion:\n{messages}");
    screen.click("[u Summary]");
    screen.click("[z Discard summary]");
    let discarded = screen.until("Summary discarded.");
    assert!(discarded.contains("Keep the old frame."), "{discarded}");
    println!("After discarding:\n{discarded}");
    screen.without("[u Summary]");
    screen.quit();

    let db = world.db();
    let saved: (String, String, i64) = db
        .query_row("SELECT asked, summary, summarized FROM topics", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!(saved, (String::new(), String::new(), 0));
    world.fake("work.1.sh", "touch ok");
    world.ok(&["run"]);
    let work = world.prompt("work.1");
    assert!(work.contains("Keep the old frame."), "{work}");
    world.ok(&["say", "--task", "1", "What about the frame?"]);
    world.ok(&["__reply"]);
    let reply = world.prompt("reply.2");
    assert!(
        reply.contains("Keep the old frame.") && !reply.contains("The Lead agreed."),
        "{reply}"
    );
}

#[test]
fn a_refused_summary_is_told_with_its_line_until_one_is_kept() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 3");
    for (turn, asked) in [
        (1, "{{owner_header}} Paint it green."),
        (2, "{{owner_header}} Paint it blue."),
        (3, "{{owner_header}} Replace the frame."),
    ] {
        let answer = serde_json::json!({"asked": asked, "summary": "The Lead agreed."});
        world.fake(&format!("summary.{turn}.json"), &answer.to_string());
    }
    world.ok(&["say", "Paint it blue. Keep the old frame."]);
    world.ok(&["__reply"]);
    let mut screen = Terminal::open(&world, 100, 30);
    screen.until("toy");
    screen.keys("5");
    screen.until("The last summary was not kept");
    screen.click("[u Summary]");
    let refused = screen.until("Paint it green.");
    assert!(refused.contains("Agents read the messages."), "{refused}");
    screen.without("[z Discard summary]");

    // A kept summary ends the refusal.
    world.ok(&["say", "Use a darker shade."]);
    world.ok(&["__reply"]);
    screen.without("The last summary was not kept");

    // A later refusal stands beside the summary that stays.
    world.ok(&["say", "Do not change anything else."]);
    world.ok(&["__reply"]);
    screen.until("The last summary was not kept");
    screen.click("[u Summary]");
    let refused = screen.until("Replace the frame.");
    assert!(
        refused.contains("the older summary below") && refused.contains("Paint it blue."),
        "{refused}"
    );
    screen.quit();
}

#[test]
fn a_summary_that_could_not_be_written_is_told_with_its_reason_until_one_is_kept() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 3");
    // The operator's program fails, then its answer cannot be read, then it works.
    world.fake(
        "summary.1.sh",
        "echo 'API Error: the model is overloaded' >&2; kill $PPID",
    );
    for turn in 2..=4 {
        world.fake(&format!("summary.{turn}.json"), r#"{"summary":5}"#);
    }
    world.fake(
        "summary.5.json",
        r#"{"asked":"{{owner_header}} Paint it blue.","summary":"The Lead agreed."}"#,
    );
    world.fake("reply.2.json", r#"{"reply":"Darker it is."}"#);
    world.ok(&["say", "Paint it blue. Keep the old frame."]);
    world.ok(&["__reply"]);
    let mut screen = Terminal::open(&world, 100, 30);
    screen.until("toy");
    screen.keys("5");
    screen.until("✗ The last summary could not be written.");
    screen.click("[u Summary]");
    let failed = screen.until("the model is overloaded");
    println!("The program failed:\n{failed}");
    assert!(failed.contains("Agents read the messages."), "{failed}");
    screen.without("was not kept");
    screen.without("[z Discard summary]");

    world.ok(&["say", "Use a darker shade."]);
    world.ok(&["__reply"]);
    // The arriving reply brings the messages back. Summary opened before the screen has the
    // reply would be closed by its arrival.
    screen.until("Darker it is.");
    screen.click("[u Summary]");
    let unread = screen.until("could not be read");
    println!("The answer could not be read:\n{unread}");

    // A kept summary ends the notice.
    world.ok(&["say", "Do not change anything else."]);
    world.ok(&["__reply"]);
    screen.until("Do not change anything else.");
    screen.without("could not be written");
    screen.click("[u Summary]");
    let kept = screen.until("What else was said");
    println!("A summary was kept:\n{kept}");
    screen.quit();
}

#[test]
fn what_the_owner_takes_back_is_no_instruction_for_the_developer_any_more() {
    let world = World::reviewed();
    for task in 1..=3 {
        world.fake(
            &format!("design.{task}.json"),
            r#"{"owner_question":"Anything else?"}"#,
        );
        world.fake(
            &format!("reply.{task}.json"),
            &format!(
                r#"{{"reply":"I pass it on.","unblock":true,"tell_developer":true,"note":"Remove option {task}."}}"#
            ),
        );
        world.ok(&["add", &format!("Clean up {task}"), "--complexity", "L"]);
    }
    world.fake("work.1.sh", "touch ok");
    world.fake("work.2.sh", "touch ok2");
    world.ok(&["run"]);
    for task in ["1", "2"] {
        world.ok(&["say", "--task", task, "One option can go."]);
        world.until(&["discussion", task], "I pass it on.");
    }
    let mut screen = Terminal::open(&world, 120, 24);
    let delete = |screen: &mut Terminal| {
        screen.until("[↹ To topics]");
        screen.click("One option can go.");
        screen.until("▌ One option can go.");
        screen.click("[d Delete]");
        screen.until("[Enter OK]");
        screen.click("[Enter OK]");
        screen.without("One option can go.");
    };
    screen.click("5 Discussion");
    // A message goes.
    screen.click("#1      ");
    delete(&mut screen);
    // A whole topic goes.
    screen.click("#2      ");
    screen.until("[↹ To topics]");
    screen.keys("\t");
    screen.click("[d Delete topic]");
    screen.until("[Enter OK]");
    screen.click("[Enter OK]");
    screen.without("#2      ");
    // A message goes while the Lead still answers it.
    world.fake(
        "reply.3.json",
        r#"{"reply":"I pass it on.","unblock":true,"tell_developer":true,"note":"Remove option 3.",
            "tasks":[{"title":"Clean up more","goal":"","complexity":"S","project":null}]}"#,
    );
    world.fake(
        "reply.3.sh",
        "while [ ! -e \"$FAKE/release-reply\" ]; do sleep 0.05; done",
    );
    world.ok(&["say", "--task", "3", "One option can go."]);
    world.began("reply.3");
    screen.click("#3      ");
    delete(&mut screen);
    world.fake("release-reply", "");
    // Waits for the reply.
    world.ok(&["__reply"]);
    screen.quit();

    world.ok(&["run"]);
    for turn in ["work.1", "work.2"] {
        let told = world.prompt(turn);
        assert!(told.contains("Clean up"), "{told}");
        assert!(!told.contains("Remove option"), "{told}");
    }
    // Its question is still open, since the answer was taken back.
    assert!(!world.ok(&["discussion", "3"]).contains("I pass it on."));
    let status = world.ok(&["status"]);
    assert!(status.contains("#3    blocked"), "{status}");
    assert!(!status.contains("Clean up more"), "{status}");
}

#[test]
fn a_reply_that_failed_is_told_under_its_topic_until_the_lead_answers() {
    let world = World::new();
    for turn in 1..=3 {
        world.fake(
            &format!("reply.{turn}.sh"),
            "echo 'No such model: fable-9' >&2; kill $PPID",
        );
    }
    world.fake("reply.4.json", r#"{"reply":"Both are fine."}"#);
    let mut screen = Terminal::open(&world, 100, 30);
    screen.until("toy");
    screen.keys("5n");
    screen.until("[Enter OK]");
    screen.keys("Colours\r");
    screen.until("To the Lead · Colours");
    screen.keys("Is red fine?\r");
    let failed = screen.until("✗ The Lead could not reply: ");
    println!("The reply failed:\n{failed}");
    assert!(failed.contains("No such model: fable-9."), "{failed}");
    assert!(failed.contains("not answered yet"), "{failed}");
    screen.keys("w");
    screen.until("[Enter OK]");
    screen.keys("And blue?\r");
    screen.until("Both are fine.");
    screen.without("could not reply");
    let answered = screen.without("not answered yet");
    println!("The next message is answered with the first:\n{answered}");
    screen.quit();
}

#[test]
fn a_reply_appears_while_the_owner_reads_the_summary() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 6");
    world.fake(
        "summary.1.json",
        r#"{"asked":"{{owner_header}} Paint it blue.","summary":"The Lead agreed."}"#,
    );
    world.fake("reply.2.json", r#"{"reply":"Keep it intact."}"#);
    world.fake(
        "reply.2.sh",
        "while [ ! -e \"$FAKE/release-reply\" ]; do sleep 0.05; done",
    );
    world.ok(&["add", "Paint"]);
    world.ok(&["say", "--task", "1", "Paint it blue. Keep the old frame."]);
    world.ok(&["__reply"]);

    let mut screen = Terminal::open(&world, 120, 24);
    screen.click("5 Discussion");
    screen.click("[u Summary]");
    screen.until("What else was said");
    screen.click("[w Write]");
    screen.until("[Enter OK]");
    screen.keys("And the frame?");
    screen.click("[Enter OK]");
    world.began("reply.2");
    // The question itself arrives first, and the owner returns to the summary while waiting.
    screen.until("▌ And the frame?");
    screen.click("[u Summary]");
    let waiting = screen.until("Covers the first 2 of 3 messages.");
    println!("Reading the summary while waiting for the reply:\n{waiting}");
    world.fake("release-reply", "");
    let answered = screen.until("▌ Keep it intact.");
    assert!(answered.contains("[u Summary]"), "{answered}");
    println!("The arriving reply replaces the summary:\n{answered}");
    let seen: bool = world
        .db()
        .query_row(
            "SELECT seen FROM messages WHERE body='Keep it intact.'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(seen);
    screen.quit();
}

#[test]
fn a_click_on_a_topic_puts_the_focus_on_its_messages() {
    let world = World::new();
    world.ok(&["add", "Greet"]);
    world.ok(&["say", "--task", "1", "Is it loud enough?"]);
    world.ok(&["__reply"]);
    world.ok(&["say", "How is the project doing?"]);
    world.ok(&["__reply"]);
    let mut screen = Terminal::open(&world, 120, 32);
    screen.click("5 Discussion");
    screen.until("[d Delete topic]");
    // The newest message is selected, and the buttons are the ones for messages.
    screen.click("#1      ");
    let talk = screen.until("[↹ To topics]");
    assert!(
        talk.contains("▌lead") && talk.contains("Greet · about task #1"),
        "{talk}"
    );
    assert!(!talk.contains("[d Delete topic]"), "{talk}");
    // A second click on the same topic leaves it that way.
    screen.click("#1      ");
    // Outside both panes, the wheel stays with the focused messages of this topic.
    screen.wheel("[w Write]", false);
    let talk = screen.until("▌you");
    assert!(talk.contains("Greet · about task #1"), "{talk}");
    screen.wheel("? help", true);
    let talk = screen.until("▌lead");
    assert!(talk.contains("Greet · about task #1"), "{talk}");
    screen.wheel("▌lead", false);
    screen.until("▌you");
    screen.until("[e Edit]");
    // The wheel over the topics still browses them, and the focus stays on the messages.
    screen.wheel("#1      ", false);
    let talk = screen.until("Project · about the project");
    assert!(
        talk.contains("▌lead") && talk.contains("[↹ To topics]"),
        "{talk}"
    );
    screen.click("[↹ To topics]");
    screen.until("[d Delete topic]");
    // A topic without messages takes the focus too, and there is a way back from it.
    screen.click("[n New topic about the project]");
    screen.until("Title of the new topic about the project");
    screen.keys("Empty\r");
    screen.until("To the Lead · Empty");
    // The buttons stay visible under the dialog: wait until the dialog itself is gone.
    screen.keys("\x1b");
    screen.without("To the Lead · Empty");
    screen.click("0  Empty");
    screen.until("[↹ To topics]");
    screen.click("[↹ To topics]");
    screen.until("[e Rename]");
    screen.quit();
}

#[test]
fn every_screen_works_from_the_start_and_shows_its_table() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Greet", "--goal", "Say hello to everyone."]);
    world.ok(&["run"]);
    world.ok(&["add", "Wave"]);
    world.ok(&["say", "--task", "1", "Is it loud enough?"]);
    world.ok(&["__reply"]);
    world.ok(&["say", "How is the project doing?"]);
    world.ok(&["__reply"]);
    // Started outside every project: the first one is open, so all screens work at once.
    let mut screen = Terminal::open_in(&world, ".", 150, 44);
    let projects = screen.until("In/Queue/Done");
    for part in [
        concat!("ktask-mk4 ", env!("CARGO_PKG_VERSION")),
        "5 Discussion 2 new     9 Settings  0 Projects",
        "Project              In/Queue/Done  Task  Status       Time  Title",
        "0/1/1  #2    ready",
        "Wave",
    ] {
        assert!(projects.contains(part), "{part} is missing:\n{projects}");
    }
    // Current: what the task asks for, who builds it, and one table of what happened.
    screen.keys("4\r");
    let current = screen.until("Activity, newest first");
    for part in [
        "Started      Step         Repair    Took  What happened",
        "Say hello to everyone.",
        "M · end-to-end · attempt 1 · developer ",
        "✓ start  →  ✓ implement  →  ✓ check  →  ✓ full  →  ✓ review ×4",
        "Selected step: reply",
        // The messages about this task, not those about the project.
        "Messages 2, 1 unread",
    ] {
        assert!(current.contains(part), "{part} is missing:\n{current}");
    }
    // Every row has its day, also today's.
    let row = current
        .lines()
        .find(|line| line.contains("✓ implement  ") && line.contains("Work 1 is done."))
        .unwrap();
    let day: Vec<&str> = row.trim_start_matches('│').split(' ').collect();
    assert!(
        day[0].len() == 3 && day[0].chars().all(char::is_alphabetic),
        "a month name starts the row: {row}"
    );
    screen.keys("q");
    let history = screen.until("History, newest first");
    assert!(
        history.contains("Finished         Took  Att Rep  Lead Developer"),
        "{history}"
    );
    let row = history.lines().find(|line| line.contains("Greet")).unwrap();
    assert!(row.contains("   1   0  ") && row.contains("✓ #1 "), "{row}");
    // Discussion: topics in the order they were started, each about a task or the project.
    screen.keys("5");
    let talk = screen.until("All topics, newest first");
    let order = (
        talk.find("project ").unwrap(),
        talk.find("#1      ").unwrap(),
    );
    assert!(
        talk.contains("About   Started") && order.0 < order.1,
        "{talk}"
    );
    screen.keys("\x1b[B");
    screen.until("Greet · about task #1");
    screen.click("[f Only this task]");
    let narrowed = screen.until("Topics about #1, newest first");
    assert!(
        !narrowed.contains("How is the project doing?"),
        "{narrowed}"
    );
    screen.click("[n New topic about this task]");
    screen.until("Title of the new topic about #1");
    screen.keys("Volume\r");
    screen.until("To the Lead · Volume");
    screen.keys("Louder, please.\r");
    screen.until("Volume · about task #1");
    screen.click("[f All topics]");
    let all = screen.until("All topics, newest first");
    assert!(all.contains("Volume") && all.contains("project "), "{all}");
    screen.quit();
}

#[test]
fn work_that_waits_for_a_limit_looks_like_it_and_can_be_woken() {
    let world = World::new();
    world.limit("reply.1");
    world.limit("work.1");
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Patience"]);
    let mut screen = Terminal::open(&world, 140, 32);
    screen.until("Ready. Run starts #1.");
    screen.click("[r Run]");
    let shown = screen.until("#1 waits. The claude limit is reached");
    assert!(
        shown.contains("◷ #1 Patience") && shown.contains("→  ◷ implement"),
        "{shown}"
    );
    assert!(!shown.contains('▶'), "{shown}");
    screen.keys("2");
    screen.until("│◷ #1    M");
    screen.keys("0");
    let projects = screen.until("Selected project");
    assert!(
        projects.contains("◷ toy") && projects.contains("waiting"),
        "{projects}"
    );
    // A reply that waits says so where the owner looks for it.
    world.ok(&["say", "--task", "1", "How is it?"]);
    screen.keys("5");
    screen.until("◷ The Lead's reply waits. The claude limit is reached");
    screen.keys("1");
    screen.until("Activity, newest first");
    screen.click("[l Check the limit now]");
    let idle = screen.until("The queue is empty.");
    assert!(!idle.contains("Check the limit"), "{idle}");
    screen.keys("5");
    screen.until("Understood.");
    screen.quit();
}

#[test]
fn every_screen_shows_how_long_a_task_was_in_progress() {
    let world = World::new();
    world.limit("work.1");
    world.fake(
        "work.2.sh",
        "while [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done; touch ok",
    );
    world.ok(&["add", "Patience"]);
    let mut screen = Terminal::open(&world, 140, 32);
    screen.until("Ready. Run starts #1.");
    screen.keys("r");
    screen.until("#1 waits.");

    // Ten minutes of work before the limit, and two hours of waiting since: the clock holds.
    world
        .db()
        .execute_batch(
            "UPDATE waits SET since = unixepoch() - 7200;
             UPDATE steps SET started = 0, finished = 0 WHERE step = 'start';
             UPDATE steps SET started = (SELECT since FROM waits) - 600 WHERE step = 'implement';",
        )
        .unwrap();
    let waiting = screen.until("Working time 10m 00s · M · end-to-end");
    assert!(waiting.contains("#1 waits."), "{waiting}");
    screen.keys("0");
    let projects = screen.until("Selected project");
    assert!(
        projects.contains("waiting   10m 00s  Patience"),
        "{projects}"
    );

    // Work goes on, and so does the clock: half an hour before the limit and as long after it.
    screen.keys("1");
    screen.click("[l Check the limit now]");
    world.began("work.2");
    screen.until("▶ implement");
    world
        .db()
        .execute_batch(
            "UPDATE waits SET since = unixepoch() - 7200, until = unixepoch() - 1800;
             UPDATE steps SET started = unixepoch() - 9000 WHERE step = 'implement';",
        )
        .unwrap();
    screen.until("Working time 1h 00m");
    world.fake("go", "");
    screen.until("The queue is empty.");
    // The reply runs a quiet command, which the operator looks at.
    world.setting("stuck_after_minutes: 5", "stuck_after_minutes: 0.01");
    let gate = world.path("fake/gate");
    let gate = gate.display();
    world.fake("reply.1.command.1", &format!("mkfifo {gate}; cat {gate}"));
    world.fake("operator.1.sh", &format!("echo arrived > {gate}"));
    world.ok(&["say", "--task", "1", "Was it long?"]);
    world.ok(&["__reply"]);

    // 1h 05m of building, then four reviewers side by side for ten minutes, which count once.
    // The reply in Discussion is not work on the task, nor is the operator's look for it.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET started = 1000, finished = 1000;
             UPDATE steps SET finished = 8500 WHERE step = 'implement';
             UPDATE waits SET since = 1600, until = 5200;
             UPDATE steps SET started = 10000, finished = 10600 WHERE step = 'review';
             UPDATE steps SET started = 20000, finished = 30000 WHERE by_reply;
             UPDATE steps SET started = 40000, finished = 40600 WHERE prompt = 'operator-look';",
        )
        .unwrap();
    screen.keys("4");
    let history = screen.until(" 1h 15m ");
    assert!(!history.contains('~'), "{history}");
    screen.keys("\r");
    let current = screen.until("Working time 1h 15m · M · end-to-end");
    assert!(current.contains("Activity, newest first"), "{current}");
    screen.quit();
    // The same total closes the facts of the task.
    let mut tall = Terminal::open(&world, 140, 70);
    tall.until("The queue is empty.");
    tall.keys("4");
    tall.until("History, newest first");
    tall.keys("\r");
    tall.until("│Working time 1h 15m");
    tall.quit();
}

#[test]
fn the_clock_holds_while_the_lead_is_busy_with_discussion() {
    let world = World::new();
    let go = "while [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done";
    world.fake("reply.1.sh", go);
    let ask = env!("CARGO_BIN_EXE_ktask-mk4");
    world.fake(
        "work.1.sh",
        &format!("{ask} ask 'Which way?' > answer; touch ok"),
    );
    world.ok(&["add", "Patience"]);
    world.ok(&["say", "--task", "1", "How is it?"]);
    world.began("reply.1");
    world.ok(&["run", "--detach"]);
    // The developer asks the Lead, who is still writing the reply: both of them wait.
    world.clocks_stopped(2);
    world
        .db()
        .execute_batch(
            "UPDATE waits SET since = unixepoch() - 7200;
             UPDATE steps SET started = 0, finished = 0 WHERE step = 'start';
             UPDATE steps SET started = (SELECT min(since) FROM waits) - 600
             WHERE kind = 'developer';",
        )
        .unwrap();
    let screen = Terminal::open(&world, 140, 32);
    let waiting = screen.until("Working time 10m 00s · M · end-to-end");
    assert!(waiting.contains("▶ implement"), "{waiting}");
    world.fake("go", "");
    screen.until("The queue is empty.");
    world.clocks_stopped(0);
    screen.quit();
}

#[test]
fn losing_the_runner_during_a_wait_keeps_the_time_worked_before_it() {
    let world = World::new();
    world.limit("work.1");
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Patience"]);
    let mut runner = world.runner();
    world.until(&["status"], "#1 waits.");
    world
        .db()
        .execute_batch(
            "UPDATE waits SET since = unixepoch() - 7200;
             UPDATE steps SET started = 0, finished = 0 WHERE step = 'start';
             UPDATE steps SET started = (SELECT since FROM waits) - 600 WHERE step = 'implement';",
        )
        .unwrap();
    runner.kill().unwrap();
    runner.wait().unwrap();

    let mut screen = Terminal::open(&world, 140, 32);
    let stopped = screen.until("Working time 10m 00s · M · end-to-end");
    assert!(stopped.contains("Stopped: "), "{stopped}");
    screen.keys("r");
    screen.until("The queue is empty.");
    // What the next runner did takes no time here, so that only the ten minutes remain.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET finished = started
             WHERE id > (SELECT min(id) FROM steps WHERE step = 'implement');",
        )
        .unwrap();
    screen.keys("4");
    screen.until(" 10m 00s ");
    screen.quit();
}

#[test]
fn losing_the_runner_in_a_long_step_keeps_the_time_it_was_seen_working() {
    let world = World::new();
    world.fake("work.1.sh", "sleep 600");
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Patience"]);
    let mut runner = world.runner();
    world.began("work.1");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let seen = "SELECT count(*) FROM steps WHERE step = 'implement' AND alive IS NOT NULL";
    while world
        .db()
        .query_row(seen, [], |r| r.get::<_, i64>(0))
        .unwrap()
        == 0
    {
        assert!(
            std::time::Instant::now() < deadline,
            "{}",
            world.ok(&["show", "1"])
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    runner.kill().unwrap();
    runner.wait().unwrap();
    // The runner was last seen working on the step ten minutes after it began.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET started = 0, finished = 0 WHERE step = 'start';
             UPDATE steps SET started = alive - 600 WHERE step = 'implement';",
        )
        .unwrap();

    let mut screen = Terminal::open(&world, 140, 32);
    let stopped = screen.until("Working time about 10m 00s · M · end-to-end");
    assert!(stopped.contains("Stopped: "), "{stopped}");
    let step = stopped
        .lines()
        .find(|line| line.contains("ended during"))
        .unwrap();
    assert!(step.contains("10m 00s"), "{stopped}");
    screen.keys("r");
    screen.until("The queue is empty.");
    // What the next runner did takes no time here, so that only the ten minutes remain.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET finished = started
             WHERE id > (SELECT min(id) FROM steps WHERE step = 'implement');",
        )
        .unwrap();
    screen.keys("4");
    screen.until(" ~10m 00s ");
    screen.keys("\r");
    screen.until("Working time about 10m 00s · M · end-to-end");
    screen.quit();
}

#[test]
fn a_look_that_cannot_start_is_over_while_the_queue_goes_on() {
    let world = World::new();
    world.setting("stuck_after_minutes: 5", "stuck_after_minutes: 0.01");
    std::fs::create_dir_all(world.path("mk4/projects/toy/schemas")).unwrap();
    std::fs::write(
        world.path("mk4/projects/toy/schemas/operator.json"),
        "unreadable",
    )
    .unwrap();
    // A quiet command, which the operator cannot look at: its turn fails once it has begun.
    let gate = world.path("fake/gate");
    let gate = gate.display();
    world.fake("work.1.sh", "touch ok");
    world.fake("work.1.command.1", &format!("mkfifo {gate}; cat {gate}"));
    world.ok(&["add", "Patience"]);
    let mut runner = world.runner();
    world.until(&["show", "1"], "operator   error");
    world.fake("gate", "");
    world.until(&["status"], "The queue is empty.");
    runner.wait().unwrap();
    let open = "SELECT count(*) FROM steps WHERE state IN ('running', 'waiting')";
    assert_eq!(
        world
            .db()
            .query_row(open, [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    let shown = world.ok(&["show", "1"]);
    assert!(shown.contains("expected value"), "{shown}");
}

#[test]
fn losing_the_runner_keeps_the_time_of_a_finished_inspection() {
    let world = World::new();
    world.setting("stuck_after_minutes: 5", "stuck_after_minutes: 0.01");
    // A quiet command that goes on after the operator has let it run.
    world.fake("work.1.command.1", "sleep 600");
    world.fake("operator.2.sh", "sleep 600");
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Patience"]);
    let mut runner = world.runner();
    world.until(&["show", "1"], "operator   passed");
    runner.kill().unwrap();
    runner.wait().unwrap();
    // The operator took ten minutes to look. Nothing tells how long the command, or a look that
    // may have begun after it, went on.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET alive = NULL;
             UPDATE steps SET started = 0, finished = 0 WHERE step = 'start';
             UPDATE steps SET started = 0 WHERE step = 'implement';
             UPDATE steps SET started = 1000, finished = 1600
             WHERE id = (SELECT min(id) FROM steps WHERE prompt = 'operator-look');",
        )
        .unwrap();

    let mut screen = Terminal::open(&world, 140, 32);
    let stopped = screen.until("Working time about 10m 00s · M · end-to-end");
    assert!(stopped.contains("Stopped: "), "{stopped}");
    screen.keys("r");
    screen.until("The queue is empty.");
    // What the next runner did takes no time here, so that only the ten minutes remain.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET finished = started
             WHERE id > (SELECT min(id) FROM steps WHERE prompt = 'operator-look');",
        )
        .unwrap();
    screen.keys("4");
    screen.until(" ~10m 00s ");
    screen.keys("\r");
    screen.until("Working time about 10m 00s · M · end-to-end");
    screen.quit();
}

/// Gives #1 and #2 of the 0.8.0 history in `tests/fixtures` times to tell apart. Building #1 took
/// 2h 05m, and the runner's look at a command of the report that was lost 10m. Building #2 took an
/// hour. Each also has a look of 40m for a reply: #1 after it was done, #2 while nobody worked on
/// it, before it was canceled. No two ways to count these looks give the same total.
const TIMES_UNDER_0_8_0: &str = "
    UPDATE steps SET started = 1000, finished = 1000 WHERE task IN (1, 2);
    UPDATE steps SET finished = 8500 WHERE task = 1 AND step = 'implement';
    UPDATE steps SET started = 9000, finished = 9000 WHERE task = 1 AND step = 'report';
    UPDATE steps SET started = 10000, finished = 10000
     WHERE task = 1 AND (step = 'tidy' OR step = 'report' AND state = 'passed');
    UPDATE tasks SET closed = 10000 WHERE id = 1;
    UPDATE steps SET started = 2000, finished = 5600
     WHERE id = (SELECT max(id) FROM steps WHERE task = 2 AND step = 'implement');
    UPDATE tasks SET closed = 30000 WHERE id = 2;
    UPDATE steps SET started = 20000, finished = 23000 WHERE task IN (1, 2) AND step = 'reply';
    UPDATE steps SET started = 20100, finished = 22500
     WHERE task IN (1, 2) AND prompt = 'operator-look';
    UPDATE steps SET started = 9100, finished = 9700
     WHERE id = (SELECT min(id) FROM steps WHERE task = 1 AND prompt = 'operator-look');";

/// Expects these working times in History, from the top, and in Current for each of its tasks.
/// Each of these tasks lost a runner during a step, so how long that step worked is not known.
fn finished_tasks_took(world: &World, expected: &[(&str, &str)]) {
    let mut screen = Terminal::open(world, 140, 32);
    screen.until("The queue is empty.");
    screen.keys("4");
    for (place, (title, time)) in expected.iter().enumerate() {
        let history = screen.until("History, newest first");
        let row = history.lines().find(|line| line.contains(title)).unwrap();
        assert!(row.contains(&format!(" ~{time} ")), "{history}");
        screen.keys(&format!("{}\r", "\x1b[B".repeat(place.min(1))));
        let current = screen.until("Activity, newest first");
        assert!(
            current.contains(title)
                && current.contains(&format!("Working time about {time} · M · end-to-end")),
            "{current}"
        );
        screen.keys("q");
    }
    screen.quit();
}

#[test]
fn an_inspection_for_discussion_recorded_by_version_0_8_0_is_no_working_time() {
    let world = World::new();
    world.left_by(include_str!("fixtures/0.8.0/finished-then-inspected.sql"));
    world.db().execute_batch(TIMES_UNDER_0_8_0).unwrap();
    finished_tasks_took(&world, &[("Greet", "1h 00m"), ("Patience", "2h 15m")]);
}

#[test]
fn inspections_keep_their_owner_in_a_project_upgraded_release_by_release() {
    let world = World::new();
    world.left_by(include_str!("fixtures/0.8.2/upgraded-from-0.8.0.sql"));
    world.db().execute_batch(TIMES_UNDER_0_8_0).unwrap();
    // #3, under 0.8.2: the runner was lost after a look of ten minutes, which a reply was under
    // way all along.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET started = 40000, finished = 40000 WHERE task = 3;
             UPDATE steps SET started = 30000, finished = 30000
              WHERE task = 3 AND (step = 'start' OR state = 'interrupted');
             UPDATE steps SET started = 30500, finished = 32000 WHERE step = 'reply' AND task = 3;
             UPDATE steps SET started = 31000, finished = 31600
              WHERE prompt = 'operator-look' AND task = 3;
             UPDATE tasks SET closed = 40000 WHERE id = 3;",
        )
        .unwrap();
    let expected = [
        ("Wave", "10m 00s"),
        ("Greet", "1h 00m"),
        ("Patience", "2h 15m"),
    ];
    finished_tasks_took(&world, &expected);
}

#[test]
fn a_time_that_may_count_an_unrecorded_wait_is_called_approximate() {
    let world = World::new();
    world.left_by(include_str!("fixtures/0.8.2/waited.sql"));
    // The developer's step took 2h 05m, and the limit was reached while it ran.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET started = 1000, finished = 1000;
             UPDATE steps SET finished = 8500 WHERE step = 'implement';
             UPDATE events SET at = 1600 WHERE text LIKE '% limit is reached %';",
        )
        .unwrap();
    let mut screen = Terminal::open(&world, 140, 32);
    screen.until("The queue is empty.");
    screen.keys("4");
    screen.until(" ~2h 05m ");
    screen.keys("\r");
    screen.until("Working time about 2h 05m · M · end-to-end");
    screen.quit();
}

#[test]
fn a_time_that_may_count_a_wait_behind_a_limited_reply_is_called_approximate() {
    let world = World::new();
    world.left_by(include_str!("fixtures/0.8.2/waited-for-reply.sql"));
    // The limit was reached by a reply, before the task began. The developer then needed the
    // Lead, who the reply still had.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET started = 1000, finished = 1000;
             UPDATE steps SET started = 500, finished = 9000 WHERE by_reply;
             UPDATE steps SET finished = 8500 WHERE step = 'implement';
             UPDATE steps SET started = 2000, finished = 8400 WHERE step = 'answer';
             UPDATE events SET at = 600 WHERE text LIKE '% limit is reached %';",
        )
        .unwrap();
    let mut screen = Terminal::open(&world, 140, 32);
    screen.until("The queue is empty.");
    screen.keys("4");
    screen.until(" ~2h 05m ");
    screen.keys("\r");
    screen.until("Working time about 2h 05m · M · end-to-end");
    screen.quit();
}

/// Whether the screen shows all of `sentence`, wrapped from the start of a row: a break may fall
/// inside a word, and takes no more than the space it falls on.
fn shows_wrapped(screen: &str, sentence: &str) -> bool {
    let rows: Vec<&str> = screen.lines().collect();
    (0..rows.len()).any(|first| {
        let mut rest = sentence;
        for row in &rows[first..] {
            if row.starts_with(rest) {
                return true;
            }
            let Some(after) = rest.strip_prefix(row.trim_end()) else {
                return false;
            };
            rest = after.strip_prefix(' ').unwrap_or(after);
        }
        false
    })
}

#[test]
fn the_queue_screen_says_why_the_next_task_is_held_back() {
    World::on_own_disk(|world| {
        world.fake("work.1.sh", FILLS_THE_DISK);
        world.fake("work.2.sh", "echo two > two");
        world.ok(&["add", "Alpha"]);
        world.ok(&["add", "Beta"]);
        let held = || {
            format!(
                "Stopped: The next task waits in the queue: the disk with {} is {} full, \
                 and the limit is 75%.",
                world.path("toy").display(),
                world.used_percent()
            )
        };
        let mut screen = Terminal::open(world, 150, 32);
        screen.until("Ready. Run starts #1.");
        screen.keys("2");
        screen.until("Queue, in order");
        // The queue goes on from the first task by itself, and the second is held.
        screen.keys("r");
        // A screen that says the queue stopped takes the next Run at once.
        let offers_run = |stopped: String| {
            assert!(stopped.contains("[r Run]"), "no Run:\n{stopped}");
        };
        offers_run(screen.wait("why #2 is held", |s| {
            !s.contains("#1 ") && shows_wrapped(s, &held())
        }));
        // Run looks again, and finds the disk fuller still.
        world.fill(95);
        screen.keys("r");
        offers_run(screen.wait("the new measure", |s| shows_wrapped(s, &held())));
        std::fs::remove_file(world.path("toy/fill")).unwrap();
        screen.keys("r");
        screen.until("The queue is empty.");
        let shown = world.ok(&["show", "2"]);
        assert!(
            shown.contains("attempt 1") && !shown.contains("attempt 2"),
            "{shown}"
        );
        screen.quit();
    });
}

#[test]
fn current_says_the_whole_reason_the_queue_stopped_also_when_it_is_long() {
    World::on_own_disk(|world| {
        let fails = "echo error: no permission >&2; exit 2";
        world.project_setting("cleanup: null", &format!("cleanup: '{fails}'"));
        world.fill(90);
        world.ok(&["add", "Alpha"]);
        let mut screen = Terminal::open(world, 110, 32);
        screen.until("Ready. Run starts #1.");
        screen.keys("r");
        let told = format!(
            "Stopped: The next task waits in the queue: the disk with {} is {} full, and the limit \
             is 75%, also after the cleanup command in project.yaml ran. Free space, or change \
             disk_limit_percent in project.yaml (0 turns the check off), then press Run. \
             The last cleanup did not work: `{fails}` ended with exit code 2: error: no permission. \
             Fix the cleanup command in project.yaml.",
            world.path("toy").display(),
            world.used_percent()
        );
        // The text is read from inside the frame of the box that holds it.
        let inside = |s: &str| {
            s.lines()
                .map(|row| {
                    row.trim_start_matches('│')
                        .trim_end_matches('│')
                        .trim()
                        .to_owned()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let shown = screen.wait("the whole reason on Current", |s| {
            shows_wrapped(&inside(s), &told)
        });
        assert!(shown.contains("[r Run]"), "{shown}");
        screen.quit();
    });
}

#[test]
fn pause_and_order_the_queue_in_a_small_terminal() {
    let world = World::new();
    world.fake("work.1.sh", "sleep 600");
    for title in ["Alpha", "Beta", "Gamma"] {
        world.ok(&["add", title]);
    }
    let mut screen = Terminal::open(&world, 80, 24);
    screen.until("Ready. Run starts #1.");
    screen.click("[r Run]");
    screen.until("▶ implement");
    screen.click("[p Pause]");
    screen.until("Paused at #1.");
    screen.click("2 Queue");
    let queue = screen.until("[/ Search]");
    assert!(
        queue.contains("[a Add task]") && queue.contains("[b Stop after]"),
        "{queue}"
    );
    screen.click("#3");
    screen.until("# Gamma");
    screen.keys("-");
    let order = |text: &str| (text.find("Gamma").unwrap(), text.find("Beta").unwrap());
    screen.wait("Gamma before Beta", |s| {
        s.contains("Gamma") && s.contains("Beta") && order(s).0 < order(s).1
    });
    screen.keys("/beta\r");
    let found = screen.until("“beta”");
    assert!(found.contains("#2") && !found.contains("#3"), "{found}");
    screen.keys("\x1b");
    screen.until("#3");
    screen.quit();
}

#[test]
fn every_prompt_can_be_read_and_changed() {
    let world = World::new();
    editor(&world, r#"echo 'Look at {{nothing}}' > "$1""#);
    let mut screen = Terminal::open(&world, 120, 60);
    screen.click("9 Settings");
    let files = screen.until("Lead's memory");
    for name in [
        "developer-implement",
        "developer-repair",
        "review-task.md",
        "lead-decide",
        "end-to-end.yaml",
        "reviewed.yaml",
    ] {
        assert!(files.contains(name), "{name} is missing:\n{files}");
    }
    screen.click("prompts/review-task.md");
    screen.until("You are an independent reviewer of the result.");
    screen.click("[e Edit]");
    screen.until("not available in prompts/review-task.md");
    editor(&world, r#"echo 'Be kind about {{title}}.' > "$1""#);
    screen.click("[e Edit]");
    screen.until("Be kind about {{title}}.");
    screen.quit();
    // Reopen after an upgrade, with the fingerprint of the previous built-in prompt.
    std::fs::write(
        world.path("mk4/prompts/review-task.md.base"),
        "0123456789ab",
    )
    .unwrap();
    let mut screen = Terminal::open(&world, 120, 60);
    screen.click("9 Settings");
    screen.until("! Built-in changed");
    screen.click("! prompts/review-task.md");
    screen.wait("the changed prompt and its notice", |s| {
        s.contains("Built-in prompt changed since this edit")
            && s.contains("Be kind about {{title}}.")
    });
    screen.click("[b Built-in prompt]");
    screen.wait("built-in prompt", |s| {
        s.contains("Built-in · prompts/review-task.md")
            && s.contains("You are an independent reviewer of the result.")
            && !s.contains("Be kind about {{title}}.")
    });
    screen.click("[b Text in use]");
    screen.until("Be kind about {{title}}.");
    editor(&world, r#"sed -i 's/Be kind/Be kind and thorough/' "$1""#);
    screen.click("[e Edit]");
    screen.until("Be kind and thorough about {{title}}.");
    screen.until("Built-in prompt changed since this edit");
    screen.click("[u Mark taken in]");
    screen.wait("edit up to date", |s| {
        s.contains("Be kind and thorough about {{title}}.")
            && !s.contains("Built-in prompt changed since this edit")
            && !s.contains("[u Mark taken in]")
    });
    screen.quit();
    // An edit that predates tracking gets an uncertain starting point on first sight.
    let base = world.path("mk4/prompts/review-task.md.base");
    std::fs::remove_file(&base).unwrap();
    let mut screen = Terminal::open(&world, 120, 60);
    screen.click("9 Settings");
    screen.until("? Original built-in unknown");
    screen.click("? prompts/review-task.md");
    screen.until("Original built-in prompt unknown");
    screen.quit();
    assert!(
        std::fs::read_to_string(&base)
            .unwrap()
            .starts_with("observed:")
    );
    // Another upgrade changes the built-in that was seen alongside this older edit.
    std::fs::write(&base, "observed:0123456789ab").unwrap();
    let mut screen = Terminal::open(&world, 120, 60);
    screen.click("9 Settings");
    screen.until("! Built-in changed");
    screen.click("! prompts/review-task.md");
    screen.wait("legacy upgrade notice and preserved edit", |s| {
        s.contains("Built-in prompt changed since tracking began (original unknown)")
            && s.contains("Be kind and thorough about {{title}}.")
    });
    screen.click("[z Back to default]");
    screen.until("You are an independent reviewer of the result.");
    screen.quit();
}

#[test]
fn each_of_the_two_prompt_texts_keeps_its_place() {
    let world = World::new();
    editor(&world, r#"seq -f 'My line %g.' 100 > "$1""#);
    let mut screen = Terminal::open(&world, 120, 30);
    screen.click("9 Settings");
    screen.click("prompts/lead-decide.md");
    // The text beside the list, without what the screen says around it.
    let text = |s: &str| {
        s.lines()
            .filter_map(|row| row.split_once("││").map(|panes| panes.1.to_owned()))
            .collect::<Vec<_>>()
    };
    screen.click("[e Edit]");
    let top = text(&screen.until("My line 1."));
    screen.keys("\x1b[6~");
    let mine = text(&screen.without("My line 1."));
    screen.keys("b");
    let built_in = text(&screen.until("[b Text in use]"));
    // The built-in text is opened at its start, then read further on.
    screen.keys("\x1b[6~");
    let further = text(&screen.wait("the built-in text paged", |s| text(s) != built_in));
    screen.keys("b");
    screen.wait("my text where it was left", |s| text(s) == mine);
    screen.keys("b");
    screen.wait("the built-in text where it was left", |s| {
        text(s) == further
    });
    screen.keys("\x1b");
    screen.wait("my text after Esc", |s| text(s) == mine);
    // Leaving Settings while the built-in text shows loses neither place.
    screen.keys("b");
    screen.wait("the built-in text again", |s| text(s) == further);
    screen.keys("1");
    screen.without("Every text that steers the work");
    screen.keys("9");
    screen.wait("my text on return", |s| text(s) == mine);
    screen.keys("b");
    screen.wait("the built-in text on return", |s| text(s) == further);
    // Another file starts both texts anew.
    screen.keys("b");
    screen.wait("my text", |s| text(s) == mine);
    screen.keys("\x1b[B");
    screen.without("My line");
    screen.keys("\x1b[A");
    screen.wait("my text from its start", |s| text(s) == top);
    screen.keys("b");
    screen.wait("the built-in text from its start", |s| text(s) == built_in);
    screen.quit();
}

#[test]
fn the_screens_show_the_accepted_range_of_the_disk_limit() {
    let world = World::new();
    let range = "disk_limit_percent must be from 1 to 100, or 0 to turn the check off, not 175";
    world.ok(&["add", "Waits"]);
    editor(
        &world,
        r#"sed -i 's/^disk_limit_percent: .*/disk_limit_percent: 175/' "$1""#,
    );
    let mut screen = Terminal::open(&world, 80, 40);
    screen.click("9 Settings");
    screen.keys("/project.yaml\r");
    screen.until("disk_limit_percent: 0");
    screen.keys("e");
    screen.wait("the range", |s| shows_wrapped(s, range));
    // Written into the file by hand while the screens are open: Run says it and starts nothing.
    world.project_setting("disk_limit_percent: 0", "disk_limit_percent: 175");
    screen.keys("r");
    screen.wait("the range and the file", |s| {
        let file = world.path("mk4/projects/toy/project.yaml");
        shows_wrapped(s, &format!("{} is not valid: {range}", file.display()))
    });
    world.project_setting("disk_limit_percent: 175", "disk_limit_percent: 0");
    assert!(world.ok(&["show", "1"]).contains("ready"));
    screen.quit();
}

#[test]
fn the_screens_open_beside_a_project_that_cannot_be_opened() {
    let world = World::new();
    let range = "disk_limit_percent must be from 1 to 100, or 0 to turn the check off, not 175";
    let file = world.other_project(175);
    let why = format!("{} is not valid: {range}", file.display());
    world.git(".", &["clone", "--quiet", "origin.git", "third"]);
    let third = world.path("third");
    world.ok(&["init", third.to_str().unwrap(), "--deliver", "local"]);
    let mut screen = Terminal::open(&world, 80, 40);
    screen.wait("which project, and the range", |s| shows_wrapped(s, &why));
    // On every screen, with the healthy project open.
    screen.keys("2");
    screen.wait("the queue of toy", |s| {
        s.contains("Queue, in order") && s.contains(" toy ") && shows_wrapped(s, &why)
    });
    // The open one is mistyped as well: another takes its place, with all that it offers.
    world.project_setting("disk_limit_percent: 0", "disk_limit_percent: 175");
    screen.wait("the project that is left", |s| {
        s.contains(" third ") && s.contains("# third") && s.contains("[e Export]")
    });
    world.project_setting("disk_limit_percent: 175", "disk_limit_percent: 0");
    screen.wait("toy again, with third still selected", |s| {
        s.contains("– toy") && s.contains("# third")
    });
    // Corrected outside the screens, it appears without a restart.
    let settings = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, settings.replace(": 175", ": 75")).unwrap();
    screen.wait("the reason gone", |s| !shows_wrapped(s, &why));
    screen.wait("other, with third still selected", |s| {
        s.contains("– other") && s.contains("# third")
    });
    // A refused import says why in full, where it was asked for.
    let archive = world.path("toy.tar.gz");
    let archive = archive.to_str().unwrap();
    world.ok(&["export", archive]);
    let mistyped = world.archive_with_disk_limit(archive, 175);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    screen.keys("i");
    screen.until("The exported file");
    screen.keys(&format!("{mistyped}\r"));
    screen.until("Folder of its Git repository");
    screen.keys(&format!("{}\r", world.path("moved").display()));
    screen.wait("the end of the refusal in the dialog", |s| {
        s.lines()
            .any(|row| row.contains('│') && row.contains("not 175"))
    });
    screen.keys("\x1b");
    screen.without("[Esc Cancel]");
    screen.quit();
}

#[test]
fn a_refused_import_can_be_read_and_corrected_in_a_small_pane() {
    let world = World::new();
    let archive = world.path("toy.tar.gz");
    let archive = archive.to_str().unwrap();
    world.ok(&["export", archive]);
    world.archive_with_disk_limit(archive, 175);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let mut screen = Terminal::open(&world, 40, 9);
    screen.keys("0i");
    screen.until("The exported file");
    screen.keys("../repacked.tar.gz\r");
    screen.until("Folder of its Git");
    screen.keys("../moved\r");
    // What was typed stays in sight, with the buttons, under as much as there is room for.
    screen.wait("the start of the refusal", |s| {
        [
            "../moved",
            "disk_limit_percent must be",
            "PgDn for more",
            "[Enter OK] [Esc Cancel]",
        ]
        .iter()
        .all(|part| s.contains(part))
    });
    screen.keys("\x1b[6~");
    screen.wait("the accepted range", |s| {
        s.contains("from 1 to 100, or 0 to turn") && s.contains("the check off, not 175")
    });
    screen.keys("-2");
    screen.until("../moved-2");
    screen.keys("\x1b");
    screen.without("[Esc Cancel]");
    screen.quit();
}

#[test]
fn a_project_added_or_imported_elsewhere_appears_in_the_list_by_itself() {
    let world = World::new();
    let archive = world.path("toy.tar.gz");
    let archive = archive.to_str().unwrap();
    world.ok(&["export", archive]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    world.git(".", &["clone", "--quiet", "origin.git", "third"]);
    let folder = |name: &str| world.path(name).to_string_lossy().into_owned();
    let mut screen = Terminal::open(&world, 150, 40);
    screen.until("0 Projects");
    screen.keys("0");
    screen.until("# toy");
    // Without a key. Those above toy in the list do not take the selection from it.
    world.ok(&["init", &folder("other"), "--deliver", "local"]);
    world.ok(&["-p", "other", "add", "Its first task"]);
    screen.wait("the added project with its task", |s| {
        s.contains("Its first task") && s.contains("# toy") && s.starts_with(" toy ")
    });
    world.ok(&["import", archive, &folder("moved")]);
    screen.wait("the imported project", |s| {
        s.contains("– moved ") && s.contains("# toy")
    });
    // One that is added while another screen is shown is there on the way back.
    screen.keys("2");
    screen.until("Queue, in order");
    world.ok(&["init", &folder("third"), "--deliver", "local"]);
    screen.keys("0");
    screen.wait("the third project", |s| {
        s.contains("– third ") && s.contains("# toy")
    });
    // It can be opened like any other.
    screen.click("other                ");
    screen.until("# other");
    screen.click("2 Queue (1)");
    screen.wait("the queue of the added project", |s| {
        s.starts_with(" other ") && s.contains("Its first task")
    });
    screen.quit();
}

#[test]
fn a_question_about_one_project_never_acts_on_another() {
    let world = World::new();
    // With one project that cannot be opened from the start, the screens watch the files.
    world.other_project(175);
    world.git(".", &["clone", "--quiet", "origin.git", "third"]);
    let third = world.path("third");
    world.ok(&["init", third.to_str().unwrap(), "--deliver", "local"]);
    let mut screen = Terminal::open(&world, 100, 40);
    // The first topic of each project, so both have the same number.
    for (select, name) in [("\x1b[A", "third"), ("\x1b[B", "toy")] {
        screen.keys("0");
        screen.until("In/Queue/Done");
        screen.keys(select);
        screen.until(&format!("# {name}"));
        screen.keys("\r5n");
        screen.until("Title of the new topic");
        screen.keys(&format!("About {name}\r"));
        screen.until("To the Lead · About");
        screen.keys("\x1b");
        screen.without("[Esc Cancel]");
    }
    screen.keys("d");
    screen.until("Delete “About toy”");
    // Meanwhile toy's settings are mistyped, and another project takes its place.
    world.project_setting("disk_limit_percent: 0", "disk_limit_percent: 175");
    let why = format!(
        "{} is not valid: disk_limit_percent must be from 1 to 100",
        world.path("mk4/projects/toy/project.yaml").display()
    );
    screen.wait("third as the open project, under the question", |s| {
        s.starts_with(" third ") && s.contains("Delete “About toy”")
    });
    screen.keys("\r");
    screen.wait("why nothing was deleted", |s| {
        shows_wrapped(s, &format!("Nothing was done: {why}")) && !s.contains("[Esc Cancel]")
    });
    for name in ["toy", "third"] {
        let file = world.path(&format!("mk4/projects/{name}/project.db"));
        let db = rusqlite::Connection::open(file).unwrap();
        let topic: (i64, String) = db
            .query_row("SELECT id, title FROM topics", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(topic, (1, format!("About {name}")));
    }
    screen.quit();
}

#[test]
fn approve_a_protected_change_and_move_the_project() {
    let world = World::new();
    let settings = world.path("mk4/projects/toy/project.yaml");
    let text = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(
        &settings,
        text.replace("protected: []", "protected: [golden]"),
    )
    .unwrap();
    world.fake("work.1.sh", "echo new > golden; touch ok");
    let mut screen = Terminal::open(&world, 120, 50);
    screen.click("9 Settings");
    screen.keys("/tasks/simplify.md\r");
    screen.click("tasks/simplify.md");
    screen.until("without a user noticing");
    screen.click("[a Add to the queue]");
    screen.until("#1 is in the queue.");
    screen.keys("r1");
    screen.until("it changes files that you protect");
    let blocked = screen.until("[v Approve the change]");
    assert!(!blocked.contains("Try again"), "{blocked}");
    // The step's log is the change itself.
    screen.keys("\r");
    screen.until("+new");
    screen.keys("qv");
    screen.until("Approved. Run delivers #1.");
    screen.click("[r Run]");
    screen.until("The queue is empty.");
    assert_eq!(world.published("golden").as_deref(), Some("new\n"));

    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let file = world.path("home/toy.tar.gz");
    screen.keys("0e");
    screen.until("~/toy.tar.gz");
    screen.keys("\r");
    screen.until("Written to ");
    assert!(file.exists());
    screen.click("[i Import]");
    screen.until("The exported file");
    screen.keys("~/toy.tar.gz\r");
    screen.until("Folder of its Git repository");
    screen.keys(world.path("moved").to_str().unwrap());
    screen.click("[Enter OK]");
    screen.until("moved is imported.");
    assert!(world.ok(&["-p", "moved", "show", "1"]).contains("done"));
    screen.quit();
}

#[test]
fn shutdown_closes_the_screens_and_keeps_what_is_in_an_open_editor() {
    let world = World::new();
    world.limit("reply.1");
    editor(
        &world,
        r#"trap 'echo unsaved > "$1.save"; exit 1' TERM
echo saved > "$1"; touch "$FAKE/editing"; while :; do sleep 0.05; done"#,
    );
    let mut talk = Terminal::open(&world, 120, 32);
    talk.until("The queue is empty.");
    talk.keys("5n");
    talk.until("[Enter OK]");
    talk.keys("Plans\r");
    talk.until("To the Lead · Plans");
    talk.keys("What next?\r");
    talk.until("◷ The Lead's reply waits.");
    let mut editing = Terminal::open(&world, 120, 32);
    editing.until("The queue is empty.");
    editing.keys("a");
    world.until_exists("editing");

    let said = world.ok(&["shutdown"]);
    assert_eq!(world.processes(), Vec::<String>::new());
    assert_eq!(
        said.matches("toy: ended an open screen.").count(),
        2,
        "{said}"
    );
    assert!(talk.closed().contains("closed by `ktask-mk4 shutdown`"));
    let last = editing.closed();
    assert!(last.contains("Your text as you last saved it"), "{last}");
    let mut kept = Vec::new();
    for file in std::fs::read_dir(world.path("mk4/projects/toy")).unwrap() {
        let path = file.unwrap().path();
        if path.to_string_lossy().contains("/.edit-") {
            kept.push(std::fs::read_to_string(path).unwrap());
        }
    }
    kept.sort();
    assert_eq!(kept, ["saved\n", "unsaved\n"]);

    // Opening the screens has the Lead take the message up. It meets the limit again.
    world.limit("reply.2");
    let mut screen = Terminal::open(&world, 120, 32);
    screen.keys("5");
    let open = screen.until("What next?");
    assert!(open.contains("not answered yet"), "{open}");
    screen.until("[l Check the limit now]");
    screen.keys("l");
    screen.until("Understood.");
    screen.quit();
}

#[test]
fn shutdown_keeps_what_was_not_sent_or_still_has_to_be_corrected() {
    let world = World::new();
    editor(
        &world,
        r#"printf '# Title\nGreet\n# Goal\nA long story\n# Complexity\nhuge\n' > "$1""#,
    );
    let mut task = Terminal::open(&world, 120, 32);
    task.until("The queue is empty.");
    task.keys("a");
    task.until("Press a to correct it");
    let mut talk = Terminal::open(&world, 120, 32);
    talk.until("The queue is empty.");
    talk.keys("5n");
    talk.until("[Enter OK]");
    talk.keys("Plans\r");
    talk.until("To the Lead · Plans");
    talk.keys("Half a thou");
    talk.until("Half a thou");
    world.ok(&["shutdown"]);
    let kept = |screen: Terminal| {
        // The terminal breaks the long line.
        let shown = screen.closed().replace('\n', "");
        let at = shown.find("It is in ").expect(&shown) + "It is in ".len();
        let end = at + shown[at..].find(".md").unwrap() + ".md".len();
        std::fs::read_to_string(&shown[at..end]).unwrap()
    };
    assert_eq!(kept(talk), "Half a thou");
    assert!(kept(task).contains("A long story"));
    assert_eq!(world.ok(&["discussion"]).trim(), "");
}

#[test]
fn a_message_sent_during_a_shutdown_is_kept_and_no_answer_is_promised() {
    let world = World::new();
    world.ok(&["add", "Wait"]);
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("Ready. Run starts #1.");
    let gate = std::fs::File::create(world.path("mk4/shutdown.lock")).unwrap();
    gate.lock().unwrap();
    screen.keys("r");
    screen.until("is being shut down, so nothing was started.");
    screen.keys("5n");
    screen.until("[Enter OK]");
    screen.keys("Plans\r");
    screen.until("To the Lead · Plans");
    screen.keys("What next?\r");
    screen.until("Your message is kept, but ktask-mk4 is being shut down.");
    screen.until("not answered yet");
    drop(gate);
    screen.quit();
}

#[test]
fn what_a_restart_left_unanswered_is_answered_once_the_screens_open() {
    let world = World::new();
    world.limit("reply.1");
    world.limit("reply.2");
    world.ok(&["say", "Are you there?"]);
    world.began("reply.1");
    // Another project, which the screens do not show first.
    world.other_project(0);
    world.ok(&["-p", "other", "say", "And you?"]);
    world.began("reply.2");
    // As before an upgrade: both replies end without having answered.
    world.ok(&["shutdown"]);
    world.until_gone();

    let mut screen = Terminal::open(&world, 100, 30);
    screen.until("toy");
    screen.keys("5");
    screen.until("Understood.");
    screen.without("not answered yet");
    world.until(&["-p", "other", "discussion"], "Understood.");
    screen.quit();
}

#[test]
fn run_is_offered_where_it_brings_the_answer_that_a_blocked_task_waits_for() {
    let world = World::reviewed();
    world.fake(
        "design.1.json",
        r#"{"owner_question":"Delete old files too?"}"#,
    );
    // The first reply fails, the next one meets a limit, and then it answers. A failed call is
    // tried three times.
    for turn in 1..=3 {
        world.fake(
            &format!("reply.{turn}.sh"),
            "echo 'No such model: fable-9' >&2; kill $PPID",
        );
    }
    world.limit("reply.4");
    world.fake(
        "reply.5.json",
        r#"{"reply":"Then I keep them.","unblock":true}"#,
    );
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Clean up", "--complexity", "L"]);
    world.ok(&["run"]);

    // The blocked task is all there is.
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("Delete old files too?");
    screen.without("[r Run]");
    world.ok(&["say", "--task", "1", "No, keep them."]);
    screen.keys("5");
    screen.until("Write again or press Run");
    screen.until("[r Run]");
    screen.keys("r");
    screen.until("answer you about #1. The claude limit is reached");
    screen.until("[l Check the limit now]");
    screen.keys("l");
    screen.until("Then I keep them.");
    // The same Run goes on with the task.
    screen.until("The queue is empty.");
    screen.quit();
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn a_runner_that_dies_is_told_apart_from_a_pause_on_every_screen() {
    let world = World::new();
    world.fake("work.1.sh", "sleep 600");
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Alpha"]);
    let mut runner = world.runner();
    // The developer is at work, so the next Run's developer takes the second turn.
    world.began("work.1");
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("▶ implement");
    // As a crash or a restart of the computer would: it has no chance to say goodbye.
    runner.kill().unwrap();
    runner.wait().unwrap();

    let current = screen.wait("that the work stopped, with Run", |s| {
        s.contains("Stopped: The work on the queue ended unexpectedly") && s.contains("[r Run]")
    });
    assert!(
        current.contains("! #1 Alpha") && current.contains("→  ! implement"),
        "{current}"
    );
    for (key, shown) in [
        ("2", "Queue, in order"),
        ("3", "Incoming: nothing here"),
        ("4", "History, newest first"),
        ("5", "All topics"),
        ("9", "Every text that steers the work"),
        ("0", "Selected project"),
    ] {
        screen.keys(key);
        let other = screen.until(shown);
        assert!(other.contains("unexpectedly"), "{other}");
        assert!(
            !other.contains('▶') && !other.contains("aused") && !other.contains("Resume"),
            "{other}"
        );
    }
    let projects = screen.screen();
    assert!(
        projects.contains("! toy") && projects.contains("stopped"),
        "{projects}"
    );
    screen.keys("2");
    screen.until("Queue, in order");
    screen.keys("\r");
    let task = screen.until("Activity, newest first");
    assert!(
        task.contains("Stopped. ") && !task.contains("Active."),
        "{task}"
    );

    let status = world.ok(&["status"]);
    assert!(
        status.contains("toy: Stopped: The work on the queue ended unexpectedly")
            && status.contains("#1    stopped"),
        "{status}"
    );
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.starts_with("#1    stopped")
            && shown.contains("implement  interrupted")
            && !shown.contains("running"),
        "{shown}"
    );
    let projects = world.ok(&["projects"]);
    assert!(projects.trim_end().ends_with(" stopped"), "{projects}");
    assert!(
        world
            .refused(&["check-limit"])
            .contains("Nothing waits for a limit.")
    );

    // Stop is the owner's own decision, so the crash is no longer what stands in the way.
    screen.keys("q1");
    screen.until("[s Stop]");
    screen.keys("s");
    let ready = screen.until("Ready. Run starts #1.");
    assert!(!ready.contains("unexpectedly"), "{ready}");
    screen.keys("r");
    let done = screen.until("The queue is empty.");
    assert!(!done.contains("unexpectedly"), "{done}");
    screen.quit();
}

#[test]
fn run_and_stop_on_the_screen_while_the_project_is_exported() {
    let world = World::new();
    world.fake("work.1.sh", "sleep 600");
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Alpha"]);
    let mut runner = world.runner();
    world.began("work.1");
    runner.kill().unwrap();
    runner.wait().unwrap();

    let (mut export, mut archive) = world.busy_export();
    let mut screen = Terminal::open(&world, 120, 32);
    screen.wait("that the work stopped, with Run", |s| {
        s.contains("unexpectedly") && s.contains("[r Run]")
    });
    screen.keys("r");
    screen.until("toy is being exported. Try again when that has finished.");
    screen.keys("s");
    screen.until("Ready. Run starts #1.");
    std::io::copy(&mut archive, &mut std::io::sink()).unwrap();
    assert!(export.wait().unwrap().success());
    // Only a new Run starts the work.
    let status = world.ok(&["status"]);
    assert!(status.contains("#1    ready"), "{status}");
    screen.keys("r");
    screen.until("The queue is empty.");
    screen.quit();
}

#[test]
fn a_crash_that_version_0_8_0_recorded_is_no_pause_either() {
    let world = World::new();
    world.name_the_developer_step_reply();
    world.fake("work.1.sh", "touch ok");
    world.left_by(include_str!("fixtures/0.8.0/died-asked.sql"));

    // The screens are the first to look.
    let mut screen = Terminal::open(&world, 120, 32);
    let current = screen.until("Stopped: The work on the queue ended unexpectedly");
    assert!(
        current.contains("! #1 Alpha") && current.contains("[r Run]"),
        "{current}"
    );
    assert!(
        !current.contains("aused") && !current.contains("Resume"),
        "{current}"
    );
    let status = world.ok(&["status"]);
    assert!(status.contains("#1    stopped"), "{status}");
    // Stop settles it for good, and a new Run goes on with the task.
    screen.keys("s");
    let ready = screen.until("Ready. Run starts #1.");
    assert!(!ready.contains("unexpectedly"), "{ready}");
    screen.keys("r");
    screen.until("The queue is empty.");
    screen.quit();
}

#[test]
fn a_long_reply_can_be_read_in_both_directions() {
    let world = World::new();
    let reply = (1..=24)
        .map(|n| format!("Reply line {n:02} contains more details about the question now."))
        .collect::<Vec<_>>()
        .join(" ");
    world.fake(
        "reply.1.json",
        &serde_json::json!({"reply": reply}).to_string(),
    );
    world.ok(&["say", "A question before the reply."]);
    world.ok(&["__reply"]);
    let mut screen = Terminal::open(&world, 120, 16);
    screen.click("5 Discussion");
    screen.click("  project ");
    let beginning = screen.until("▌ Reply line 01");
    assert!(!beginning.contains("Reply line 24"), "{beginning}");
    // Advance one visible line at a time, with the wheel over the message pane.
    let visible = (1..=24)
        .rev()
        .find(|n| beginning.contains(&format!("Reply line {n:02}")))
        .unwrap();
    for n in visible + 1..=24 {
        screen.wheel("Project · about the project", true);
        screen.until(&format!("▌ Reply line {n:02}"));
    }
    let end = screen.screen();
    assert!(!end.contains("Reply line 01"), "{end}");
    assert!(
        end.contains("Reply line 24 contains more details about the question now."),
        "{end}"
    );
    // A click in the selected reply keeps the place where it is being read.
    screen.click("Reply line 24");
    screen.keys("\x1b[A");
    screen.without("Reply line 24");
    screen.keys("\x1b[B");
    screen.until("▌ Reply line 24");
    // End shows the conclusion of the last reply, from the start of the conversation and from
    // inside the reply itself.
    screen.keys("\x1b[H");
    screen.until("▌ A question before the reply.");
    screen.keys("\x1b[B");
    screen.until("▌ Reply line 01");
    screen.keys("\x1b[F");
    screen.until("▌ Reply line 24");
    screen.without("Reply line 01");
    // A new short exchange still comes into view automatically.
    world.ok(&["say", "A question after the reply."]);
    world.ok(&["__reply"]);
    screen.until("▌ Understood.");
    screen.keys("\x1b[A");
    screen.until("▌ A question after the reply.");
    screen.keys("\x1b[A");
    screen.until("▌ Reply line 24");
    // Moving backward into a long reply starts at its end, then reveals each earlier line.
    let first = (1..=24)
        .find(|n| screen.screen().contains(&format!("Reply line {n:02}")))
        .unwrap();
    for n in (1..first).rev() {
        screen.keys("\x1b[A");
        screen.until(&format!("▌ Reply line {n:02}"));
    }
    screen.keys("\x1b[A");
    screen.until("▌lead");
    screen.keys("\x1b[A");
    screen.until("▌ A question before the reply.");
    screen.keys("\x1b[B");
    screen.until("▌ Reply line 01");
    screen.quit();
}

#[test]
fn a_new_message_appears_in_the_open_topic() {
    let world = World::new();
    world.ok(&["add", "Greet"]);
    for question in ["First question?", "Second question?", "Third question?"] {
        world.ok(&["say", "--task", "1", question]);
        world.ok(&["__reply"]);
    }
    let mut screen = Terminal::open(&world, 120, 16);
    screen.click("5 Discussion");
    screen.click("#1      ");
    screen.until("[↹ To topics]");
    // Written elsewhere while the owner reads this topic, and answered by the Lead: both come
    // into view by themselves.
    world.ok(&["say", "--task", "1", "Fourth question?"]);
    let talk = screen.until("    8  Greet");
    assert!(
        talk.contains("Fourth question?") && talk.contains("▌lead"),
        "{talk}"
    );
    // Also while an earlier message is read, what arrives comes into view.
    screen.wheel("▌lead", false);
    screen.until("▌ Fourth question?");
    world.ok(&["say", "--task", "1", "Fifth question?"]);
    let talk = screen.until("   10  Greet");
    assert!(
        talk.contains("Fifth question?") && talk.contains("▌lead"),
        "{talk}"
    );
    // Deleting the newest message elsewhere is no arrival: the reader stays where they are.
    for _ in 0..3 {
        screen.wheel("? help", false);
    }
    screen.until("▌ Fourth question?");
    let mut other = Terminal::open(&world, 120, 16);
    other.click("5 Discussion");
    other.click("#1      ");
    other.until("▌lead");
    other.click("[d Delete]");
    other.until("[Enter OK]");
    other.click("[Enter OK]");
    other.until("    9  Greet");
    other.quit();
    let talk = screen.until("    9  Greet");
    assert!(talk.contains("▌ Fourth question?"), "{talk}");
    screen.quit();
}

#[test]
fn the_selected_message_stays_selected_when_an_earlier_one_is_deleted_elsewhere() {
    let world = World::new();
    world.ok(&["add", "Greet"]);
    for question in ["First question?", "Second question?", "Third question?"] {
        world.ok(&["say", "--task", "1", question]);
        world.ok(&["__reply"]);
    }
    let mut screen = Terminal::open(&world, 120, 20);
    screen.click("5 Discussion");
    screen.click("#1      ");
    screen.until("[↹ To topics]");
    screen.click("Second question?");
    screen.until("▌ Second question?");
    // Another screen deletes the first message of the topic.
    let mut other = Terminal::open(&world, 120, 20);
    other.click("5 Discussion");
    other.click("#1      ");
    other.until("▌lead");
    other.keys("\x1b[H");
    other.until("▌ First question?");
    other.click("[d Delete]");
    other.until("[Enter OK]");
    other.click("[Enter OK]");
    other.without("First question?");
    other.quit();
    let talk = screen.without("First question?");
    assert!(talk.contains("▌ Second question?"), "{talk}");
    screen.quit();
}

#[test]
fn the_discussion_tab_opens_a_long_topic_at_its_newest_message() {
    let world = World::new();
    let reply = "It is a long story. ".repeat(60);
    world.fake(
        "reply.1.json",
        &serde_json::json!({ "reply": reply }).to_string(),
    );
    for question in ["First question?", "Second question?"] {
        world.ok(&["say", question]);
        world.ok(&["__reply"]);
    }
    let mut screen = Terminal::open(&world, 120, 16);
    screen.click("5 Discussion");
    let talk = screen.until("Understood.");
    assert!(!talk.contains("First question?"), "{talk}");
    // The keys are still on the topics.
    assert!(talk.contains("[d Delete topic]"), "{talk}");
    // The tab chosen again opens no other topic: the place in this one stays.
    screen.keys("\t\x1b[H");
    screen.until("▌ First question?");
    screen.keys("5");
    let talk = screen.until("[d Delete topic]");
    assert!(talk.contains("First question?"), "{talk}");
    // Coming back from another screen opens it again.
    screen.keys("1");
    screen.without("First question?");
    screen.keys("5");
    screen.until("Understood.");
    screen.quit();
}

#[test]
fn coming_back_to_discussion_opens_the_topic_that_was_left() {
    let world = World::new();
    world.other_project(75);
    for (task, title) in [("1", "Greet"), ("2", "Paint"), ("3", "Sing")] {
        world.ok(&["add", title]);
        world.ok(&["say", "--task", task, &format!("What about {title}?")]);
        world.ok(&["__reply"]);
    }
    for question in ["Elsewhere?", "And here?"] {
        world.ok(&["-p", "other", "say", question]);
        world.ok(&["-p", "other", "__reply"]);
    }
    let mut screen = Terminal::open(&world, 120, 24);
    let back = |screen: &mut Terminal| {
        screen.keys("1");
        screen.without("[w Write]");
        screen.keys("5");
        screen.until("[w Write]")
    };
    let all_topics_with_paint_open = |talk: &str| {
        talk.contains("Greet")
            && talk.contains("Sing")
            && talk.contains("What about Paint?")
            && talk.contains("[d Delete topic]")
    };

    // Discussed from a task whose topic is not the newest.
    screen.keys("2");
    screen.click("#2 ");
    screen.click("[d Discuss]");
    screen.until("[f All topics]");
    let talk = back(&mut screen);
    assert!(all_topics_with_paint_open(&talk), "{talk}");

    // The tab chosen in the list of one task's topics.
    screen.click("[f Only this task]");
    screen.without("What about Sing?");
    screen.until("[f All topics]");
    screen.keys("5");
    let talk = screen.until("[f Only this task]");
    assert!(all_topics_with_paint_open(&talk), "{talk}");

    // A topic started from elsewhere takes the row that the open one had.
    screen.keys("1");
    screen.without("[w Write]");
    world.ok(&["say", "Anything new?"]);
    world.ok(&["__reply"]);
    screen.keys("5");
    let talk = screen.until("2  Project");
    assert!(all_topics_with_paint_open(&talk), "{talk}");

    // Another project has topics of its own under the same numbers.
    screen.keys("0");
    screen.until("Selected project");
    screen.click("other ");
    screen.until("# other");
    screen.keys("5");
    screen.until("And here?");
    screen.quit();
}

#[test]
fn deleting_the_last_topic_of_the_list_shows_the_messages_of_the_next() {
    let world = World::new();
    for (task, title, question) in [("1", "Greet", "How loud?"), ("2", "Paint", "Which colour?")] {
        world.ok(&["add", title]);
        world.ok(&["say", "--task", task, question]);
        world.ok(&["__reply"]);
    }
    let mut screen = Terminal::open(&world, 120, 16);
    screen.click("5 Discussion");
    screen.until("Which colour?");
    screen.keys("\x1b[F");
    screen.until("How loud?");
    screen.click("[d Delete topic]");
    screen.until("Delete “Greet” and its 2 messages?");
    screen.click("[Enter OK]");
    let talk = screen.until("Paint · about task #2");
    assert!(
        talk.contains("Which colour?") && talk.contains("Understood."),
        "{talk}"
    );
    screen.quit();
}

/// Kept work on the current task's branch, ready for the owner to mark done.
fn stopped_delivery() -> World {
    let world = World::new();
    world.fake("work.1.sh", "echo half > half.txt");
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    world
}

#[test]
fn mark_done_delivers_while_the_screen_works_and_history_shows_it() {
    for accepts in [true, false] {
        let world = stopped_delivery();
        world.other_project(0);
        let hook = world.path("toy/.git/hooks/pre-push");
        let status = if accepts { 0 } else { 1 };
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\ntouch \"$FAKE/pushing\"\nwhile [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done\nexit {status}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut screen = Terminal::open(&world, 120, 32);
        screen.until("m Mark done");
        screen.keys("m");
        screen.until(
            "Mark #1 as done. Its changes are committed and delivered to main as they are. Why?",
        );
        screen.keys("Good enough\r");
        world.until_exists("pushing");
        let progress = "toy #1: Marking done and delivering any changes";
        let current = screen.until(progress);
        assert!(!current.contains("m Mark done"), "{current}");
        assert!(!current.contains("r Run"), "{current}");
        // Navigate to another project while the push cannot yet finish.
        screen.keys("0");
        screen.until("In/Queue/Done");
        screen.keys("\x1b[A");
        screen.until("# other");
        screen.keys("\r");
        let other = screen.wait("the other project's Current screen", |s| {
            s.starts_with(" other ") && s.contains("The queue is empty.")
        });
        assert!(other.contains(progress), "{other}");
        assert!(world.published("half.txt").is_none());

        world.fake("go", "");
        if accepts {
            screen.until("toy #1: Marked as done. Changes delivered as");
            screen.keys("0");
            screen.until("In/Queue/Done");
            screen.keys("\x1b[B");
            screen.until("# toy");
            screen.keys("4");
            screen.until("Delivered by you. Marked as done, and its changes were delivered");
            assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
        } else {
            screen.until("toy #1: Mark done failed.");
            assert!(world.published("half.txt").is_none());
            screen.keys("0");
            screen.until("In/Queue/Done");
            screen.keys("\x1b[B");
            screen.until("# toy");
            screen.keys("1");
            screen.until("m Mark done");
            screen.keys("m");
            screen.wait("the original reason and push refusal", |s| {
                s.contains("Good enough") && s.contains("was refused: git push")
            });
            std::fs::remove_file(hook).unwrap();
            screen.keys("\r");
            screen.until("toy #1: Marked as done. Changes delivered as");
            assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
            assert!(world.ok(&["show", "1"]).contains("Good enough"));
        }
        screen.quit();
    }
}

/// A push hook that refuses until `$FAKE/go` exists, and waits for `$FAKE/release` first when
/// `slow`.
fn refusing_hook(world: &World, slow: bool) {
    let hook = world.path("toy/.git/hooks/pre-push");
    let wait = if slow {
        "touch \"$FAKE/pushing\"\nwhile [ ! -e \"$FAKE/release\" ]; do sleep 0.05; done\n"
    } else {
        ""
    };
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n{wait}[ -e \"$FAKE/go\" ] && exit 0\necho 'Hook says no' >&2\nexit 1\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Mark done chosen on the stopped task, which the push hook refuses; the refusal is on screen.
fn refused_mark_done(world: &World, width: u16, height: u16) -> Terminal {
    refusing_hook(world, false);
    let mut screen = Terminal::open(world, width, height);
    screen.until("m Mark done");
    screen.keys("m");
    screen.until("Mark #1 as done");
    screen.keys("Good enough\r");
    screen.wait("the refusal over the reason", |s| {
        s.contains("Good enough")
            && s.contains("Hook says no")
            && s.contains("Enter Mark done again")
    });
    screen
}

#[test]
fn each_existing_task_is_edited_under_a_name_of_its_own() {
    let world = World::new();
    world.ok(&["add", "First"]);
    world.ok(&["add", "Second"]);
    editor(
        &world,
        r#"echo "$1" >> "$FAKE/opened"; n=$(wc -l < "$FAKE/opened"); touch "$FAKE/edited.$n"
[ "$n" = 3 ] && sed -i 's/^First$/Third/' "$1""#,
    );
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("Ready.");
    // The editor returns to the place it remembers for a name, so one task's name must
    // not be another's, and must be the same each time that task is edited.
    screen.keys("2");
    screen.until("Second");
    // The first task, the second, the first again.
    for (time, key) in ["e", "\x1b[Be", "\x1b[Ae"].iter().enumerate() {
        screen.keys(key);
        world.until_exists(&format!("edited.{}", time + 1));
    }
    // Only a saved change is told, and tells that the editor has been left.
    screen.until("#1 is saved.");
    screen.quit();
    let opened = std::fs::read_to_string(world.path("fake/opened")).unwrap();
    let opened: Vec<&str> = opened.lines().collect();
    assert_eq!(opened.len(), 3, "{opened:?}");
    assert!(
        opened[0] == opened[2] && opened[1] != opened[0],
        "{opened:?}"
    );
    // A settings file is opened as `.edit-<pid>-<file name>`, so a prompt named `task-1.md`
    // must not get the name of task #1.
    assert!(opened[0].ends_with(".task-1.md"), "{opened:?}");
}

#[test]
fn the_key_a_refusal_names_works_on_the_first_press() {
    let world = stopped_delivery();
    let mut screen = refused_mark_done(&world, 120, 32);
    screen.keys("y");
    let ready = screen.until("#1 is ready again.");
    assert!(
        !ready.contains("Good enoughy") && !ready.contains("Mark done failed"),
        "{ready}"
    );
    assert!(world.ok(&["show", "1"]).contains("ready"));
    // The refusal ended with the task's state: nothing is left to send when the screens close.
    assert!(world.ok(&["shutdown"]).contains("Everything has ended."));
    assert!(!screen.closed().contains("not sent or saved"));
}

#[test]
fn a_refused_mark_done_tries_again_with_the_kept_reason_or_a_corrected_one() {
    for corrects in [false, true] {
        let world = stopped_delivery();
        let mut screen = refused_mark_done(&world, 120, 32);
        world.fake("go", "");
        if corrects {
            screen.keys("m");
            screen.wait("the reason to type in", |s| {
                s.contains("Good enough") && s.contains("Alt+Enter: new line")
            });
            screen.keys(&"\x7f".repeat(6));
            screen.keys("fine\x1b\rmore\r");
        } else {
            screen.keys("\r");
        }
        screen.until("toy #1: Marked as done. Changes delivered as");
        assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
        let shown = world.ok(&["show", "1"]);
        assert!(
            shown.contains(if corrects {
                "Good fine\nmore"
            } else {
                "Good enough"
            }),
            "{shown}"
        );
        screen.quit();
    }
}

#[test]
fn a_click_on_the_refusal_does_not_reach_what_lies_under_it() {
    let world = stopped_delivery();
    let mut screen = refused_mark_done(&world, 80, 20);
    // Every place of the box, where tabs, rows and buttons lie hidden under it.
    for row in 2..17 {
        for column in [10, 12, 14, 20, 40, 70] {
            screen.keys(&format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m"));
        }
    }
    // The refusal was still being read when all the clicks were taken in: Esc discards it, and
    // Mark done then asks for a new reason.
    screen.keys("\x1b");
    screen.without("Mark done again");
    screen.keys("m");
    let asked = screen.until("Mark #1 as done");
    assert!(!asked.contains("Hook says no"), "{asked}");
    screen.keys("\x1b");
    assert!(world.ok(&["show", "1"]).contains("blocked"));
    screen.quit();
}

#[test]
fn a_refusal_that_arrives_over_a_log_waits_and_is_read_when_the_log_is_closed() {
    let world = stopped_delivery();
    refusing_hook(&world, true);
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("m Mark done");
    screen.keys("m");
    screen.until("Mark #1 as done");
    screen.keys("Good enough\r");
    world.until_exists("pushing");
    screen.keys("o");
    screen.until("q Close");
    world.fake("release", "");
    let waiting = screen.until("toy #1: Mark done failed. Open its task and choose Mark done");
    assert!(!waiting.contains("Mark done again"), "{waiting}");
    screen.keys("q");
    screen.until("m Mark done");
    screen.keys("m");
    let read = screen.until("Hook says no");
    assert!(
        read.contains("Good enough") && !read.contains("Open its task and choose Mark done"),
        "{read}"
    );
    screen.keys("y");
    screen.until("#1 is ready again.");
    screen.quit();
}

#[test]
fn a_kept_refusal_ends_when_its_task_moves_on_by_any_way() {
    let world = stopped_delivery();
    refusing_hook(&world, true);
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("m Mark done");
    screen.keys("m");
    screen.until("Mark #1 as done");
    screen.keys("Good enough\r");
    world.until_exists("pushing");
    screen.keys("o");
    screen.until("q Close");
    world.fake("release", "");
    screen.until("toy #1: Mark done failed. Open its task and choose Mark done");
    // Another terminal takes the task on: the refusal has nothing left to say.
    world.ok(&["retry", "1"]);
    screen.without("Mark done failed");
    screen.keys("q");
    screen.until("r Run");
    assert!(world.ok(&["shutdown"]).contains("Everything has ended."));
    assert!(!screen.closed().contains("not sent or saved"));
}

#[test]
fn a_refusal_that_is_read_keeps_the_reason_until_the_task_moves_on() {
    let world = stopped_delivery();
    let mut screen = refused_mark_done(&world, 120, 32);
    // Another key of the task leaves the reading and the refusal stays for the next Mark done.
    screen.keys("o");
    screen.until("q Close");
    screen.keys("q");
    screen.until("m Mark done");
    screen.keys("m");
    screen.wait("the same refusal", |s| {
        s.contains("Good enough") && s.contains("Hook says no")
    });
    screen.keys("y");
    screen.until("#1 is ready again.");
    screen.without("Mark done failed");
    screen.quit();
}

#[test]
fn mark_done_keeps_the_reason_and_scrolls_a_long_refusal_on_repeated_tries() {
    let world = stopped_delivery();
    let hook = world.path("toy/.git/hooks/pre-push");
    std::fs::write(
        &hook,
        "#!/bin/sh\n[ -e \"$FAKE/go\" ] && exit 0\nfor n in $(seq 1 40); do echo \"Hook diagnostic $n\" >&2; done\necho 'LAST HOOK DIAGNOSTIC' >&2\nexit 1\n",
    ).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut screen = Terminal::open(&world, 80, 20);
    screen.until("m Mark done");
    screen.keys("m");
    screen.until("Mark #1 as done");
    screen.keys("Good enough\r");
    for _ in 0..2 {
        screen.wait("the reason and scrollable refusal", |s| {
            s.contains("Good enough") && s.contains("PgDn for more")
        });
        screen.keys(&"\x1b[6~".repeat(10));
        let tail = screen.until("LAST HOOK DIAGNOSTIC");
        assert!(tail.contains("Good enough"), "{tail}");
        assert!(world.published("half.txt").is_none());
        screen.keys("\r");
    }
    // The third refusal also retains the reason. Fix the hook and confirm again.
    screen.wait("the third refusal", |s| {
        s.contains("Good enough") && s.contains("PgDn for more")
    });
    world.fake("go", "");
    screen.keys("\r");
    screen.until("Marked as done. Changes delivered");
    assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
    assert!(world.ok(&["show", "1"]).contains("Good enough"));
    screen.quit();
}

#[test]
fn mark_done_does_not_wait_for_a_successful_fetch_helpers_stderr() {
    let world = stopped_delivery();
    let wrapper = world.path("bin/git");
    std::fs::write(
        &wrapper,
        r#"#!/bin/sh
PATH=${PATH#*:}; export PATH
if [ "$1" = fetch ]; then
    git "$@" || exit $?
    (while [ -d "$FAKE" ] && [ ! -e "$FAKE/release-helper" ]; do sleep 0.05; done) </dev/null >/dev/null &
    touch "$FAKE/helper-open"
    exit 0
fi
exec git "$@"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("m Mark done");
    screen.keys("m");
    screen.until("Mark #1 as done");
    screen.keys("Good enough\r");
    world.until_exists("helper-open");
    screen.until("Marked as done. Changes delivered");
    assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
    assert!(world.ok(&["shutdown"]).contains("Everything has ended."));
    assert!(screen.closed().contains("closed by `ktask-mk4 shutdown`"));
    world.fake("release-helper", "");
    world.until_gone();
}

#[test]
fn mark_done_cleanup_keeps_the_screen_responsive_and_ends_on_shutdown() {
    for interrupt in [false, true] {
        let world = stopped_delivery();
        world.other_project(0);
        world.project_setting(
            "cleanup: null",
            r#"cleanup: 'touch "$FAKE/cleaning"; while [ ! -e "$FAKE/go" ]; do sleep 0.05; done'"#,
        );
        let mut screen = Terminal::open(&world, 120, 32);
        screen.until("m Mark done");
        screen.keys("m");
        screen.until("Mark #1 as done");
        screen.keys("Good enough\r");
        world.until_exists("cleaning");
        assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
        let progress = "toy #1: Marked as done and its changes are delivered. Cleaning up";
        let current = screen.until(progress);
        assert!(
            !current.contains("Marking done and delivering"),
            "{current}"
        );
        assert!(!current.contains("r Run"), "{current}");
        screen.keys("0");
        screen.until("In/Queue/Done");
        screen.keys("\x1b[A");
        screen.until("# other");
        screen.keys("\r");
        let other = screen.wait("the other project's Current screen", |s| {
            s.starts_with(" other ") && s.contains("The queue is empty.")
        });
        assert!(other.contains(progress), "{other}");
        if interrupt {
            assert!(world.ok(&["shutdown"]).contains("Everything has ended."));
            assert!(
                screen
                    .closed()
                    .contains("Marked as done. Changes delivered as")
            );
        } else {
            world.fake("go", "");
            screen.until("toy #1: Marked as done. Changes delivered as");
            screen.quit();
        }
        world.until_gone();
        let state: String = world
            .db()
            .query_row("SELECT state FROM steps WHERE step='cleanup'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(state, if interrupt { "interrupted" } else { "passed" });
        assert!(
            world
                .ok(&["show", "1"])
                .contains("its changes were delivered")
        );
    }
}

#[test]
fn shutdown_ends_a_mark_done_waiting_for_git() {
    let world = stopped_delivery();
    let file = world.path("bin/slow");
    std::fs::write(&file, "#!/bin/sh\ntouch \"$FAKE/asking\"; sleep 600\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    world.git(
        "toy",
        &["config", "remote.origin.uploadpack", file.to_str().unwrap()],
    );
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("m Mark done");
    screen.keys("m");
    screen.until("Mark #1 as done");
    screen.keys("Good enough\r");
    world.until_exists("asking");
    screen.until("toy #1: Marking done and delivering any changes");
    let said = world.ok(&["shutdown"]);
    assert!(said.contains("Everything has ended."), "{said}");
    assert!(screen.closed().contains("Mark done failed"));
    world.until_gone();
    assert!(world.published("half.txt").is_none());
    assert!(world.ok(&["show", "1"]).contains("blocked"));
}

#[test]
fn shutdown_waits_for_a_mark_done_commit_hook_to_end() {
    let world = stopped_delivery();
    world.project_setting("deliver: push", "deliver: local");
    let hook = world.path("toy/.git/hooks/pre-commit");
    std::fs::write(
        &hook,
        "#!/bin/sh\ntouch \"$FAKE/committing\"\nwhile [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("m Mark done");
    screen.keys("m");
    screen.until("Mark #1 as done");
    screen.keys("Good enough\r");
    world.until_exists("committing");
    screen.until("toy #1: Marking done and delivering any changes");
    let mut shutdown = world
        .command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
        .arg("shutdown")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let requested = std::fs::read_dir(world.path("mk4/processes"))
            .unwrap()
            .flatten()
            .any(|entry| entry.path().extension().is_some_and(|e| e == "end"));
        if requested {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "shutdown did not begin"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(shutdown.try_wait().unwrap().is_none());
    world.fake("go", "");
    let ended = shutdown.wait_with_output().unwrap();
    assert!(ended.status.success());
    assert!(String::from_utf8_lossy(&ended.stdout).contains("Everything has ended."));
    assert!(
        screen
            .closed()
            .contains("Marked as done. Changes delivered")
    );
    world.until_gone();
    assert!(world.ok(&["show", "1"]).contains("done"));
    assert_eq!(world.git("toy", &["show", "main:half.txt"]), "half");
}
