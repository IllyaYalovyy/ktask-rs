//! The same journeys on the screens, in a real terminal, by keyboard and by mouse.
mod support;
use std::os::unix::fs::PermissionsExt;
use support::{Terminal, World};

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
        r#"printf '# Title\nGreet people\n# Goal\nMake them feel welcome\n# Complexity\nhuge\n' > "$1""#,
    );
    world.fake("work.1.sh", "touch ok");
    let mut screen = Terminal::open(&world, 120, 32);
    screen.until("The queue is empty.");
    screen.keys("a");
    screen.until("Press a to correct it");
    // The text that could not be saved is offered again.
    editor(&world, r#"sed -i 's/^huge$/L/' "$1""#);
    screen.keys("a");
    screen.until("#1 is saved.");
    screen.keys("r");
    screen.until("The queue is empty.");
    screen.keys("4");
    let history = screen.until("The user has it now.");
    assert!(
        history.contains("Delivered. Work 1 is done.") && history.contains("Demo 1."),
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
    screen.until("What happened, newest first");
    screen.keys("\x1b");
    screen.until("History, newest first");
    screen.keys("v");
    screen.until("♥");
    screen.keys("0g");
    let projects = screen.until("Results by workflow");
    assert!(projects.contains("Too early to say: 1 of 10"), "{projects}");
    assert!(
        projects.contains("Without repairs       100%"),
        "{projects}"
    );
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
    screen.until("3 Incoming 1");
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
    screen.click("6 Prompts");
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
    screen.click("[z Back to default]");
    screen.until("You are an independent reviewer of the result.");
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
    screen.click("6 Prompts");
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
