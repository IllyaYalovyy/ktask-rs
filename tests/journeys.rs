//! What the owner relies on, from a task to its delivery, through the real program.
mod support;
use support::{FILLS_THE_DISK, World, stats_without_the_day};

#[test]
fn one_developer_takes_a_task_from_the_goal_to_the_delivery() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok; echo hello > hello.txt");
    world.fake(
        "review.1.json",
        r#"{"follow_ups":[{"title":"Greet by name","location":"a","impact":"Friendlier."}]}"#,
    );
    world.fake(
        "report.1.json",
        r#"{"summary":"The program greets everyone.","memory_add":[{"section":"Decisions","text":"Greetings are short."}],
        "follow_ups":[{"title":"Use the name","why":"People feel unseen.","who":"Everyone.","if_skipped":"It stays stiff.","advice":"Do it.","technical":"src","complexity":"S","caused_by_task":true}]}"#,
    );
    world.ok(&["add", "Say hello", "--goal", "Greet the user"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("done") && shown.contains("The program greets everyone."),
        "{shown}"
    );
    assert_eq!(world.published("hello.txt").as_deref(), Some("hello\n"));
    // Nobody stands between the developer and the delivery; the Lead looks at the result.
    assert_eq!(world.prompt("decision.1") + &world.prompt("design.1"), "");
    let report = world.prompt("report.1");
    let commit = world.git("origin.git", &["rev-parse", "main"]);
    assert!(
        report.contains(&format!("git show {commit}")) && report.contains("Greet by name"),
        "{report}"
    );
    assert!(
        world
            .ok(&["files", "show", "memory.md"])
            .contains("Greetings are short.")
    );
    assert!(world.prompt("groom.1").contains("People feel unseen."));
}

#[test]
fn every_bundled_workflow_checks_the_version_of_the_integrated_result_before_delivery() {
    for workflow in ["end-to-end", "reviewed", "solo"] {
        let world = World::new();
        std::fs::write(world.path("other/VERSION"), "1.1.0\n").unwrap();
        world.git("other", &["add", "VERSION"]);
        world.git("other", &["commit", "-qm", "Release"]);
        world.git("other", &["push", "-q"]);
        // The developer forgot the bump; the dedicated step can still fix it.
        world.fake("work.1.sh", "touch ok");
        world.fake(
            "version.1.sh",
            "test \"$(cat VERSION)\" = 1.1.0; echo 1.1.1 > VERSION",
        );
        world.ok(&["add", "Fix a bug", "--workflow", workflow]);
        world.ok(&["run"]);
        let prompt = world.prompt("version.1");
        assert!(
            prompt.contains("Every delivered task") && prompt.contains("git diff"),
            "{workflow}: {prompt}"
        );
        assert!(
            prompt.contains("Do not increase the version a second time"),
            "{prompt}"
        );
        assert_eq!(world.published("VERSION").as_deref(), Some("1.1.1\n"));
        assert!(world.ok(&["show", "1"]).contains("done"));

        // The next developer remembered the bump. It should stay exactly as it is.
        world.fake("work.2.sh", "echo feature > feature; echo 1.2.0 > VERSION");
        world.fake("version.2.sh", "test \"$(cat VERSION)\" = 1.2.0");
        world.ok(&["add", "Add a feature", "--workflow", workflow]);
        world.ok(&["run"]);
        assert_eq!(world.published("VERSION").as_deref(), Some("1.2.0\n"));
        assert!(world.ok(&["show", "2"]).contains("done"));
    }
}

#[test]
fn the_version_is_checked_again_if_the_base_moves_during_delivery() {
    let world = World::new();
    std::fs::write(world.path("other/VERSION"), "1.1.0\n").unwrap();
    world.git("other", &["add", "VERSION"]);
    world.git("other", &["commit", "-qm", "Release"]);
    world.git("other", &["push", "-q"]);
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "version.1.sh",
        "echo 1.1.1 > VERSION; cd ../other; echo 1.1.1 > VERSION; git add VERSION; git commit -qm Other; git push -q",
    );
    world.fake(
        "version.2.sh",
        "test \"$(cat VERSION)\" = 1.1.1; echo 1.1.2 > VERSION",
    );
    world.ok(&["add", "Fix a bug"]);
    world.ok(&["run"]);
    let prompt = world.prompt("version.2");
    let other = world.git("other", &["rev-parse", "HEAD"]);
    assert!(
        prompt.contains(&format!("git diff {other} HEAD")),
        "{prompt}"
    );
    assert_eq!(world.published("VERSION").as_deref(), Some("1.1.2\n"));
    assert!(world.ok(&["show", "1"]).contains("done"));
}

/// A problem as a reviewer reports it.
fn problem(title: &str) -> String {
    format!(
        r#"{{"title":"{title}","location":"main","in_scope":true,"trigger":"Starting it","failure":"It stops at once.","impact":"Everyone, always.","evidence":"No file yet.","required":"It starts."}}"#
    )
}

#[test]
fn only_findings_with_a_real_impact_reach_the_developer() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    let found = [problem("Crashes on start"), problem("Needs perfect timing")].join(",");
    world.fake(
        "review.1.json",
        &format!(
            r#"{{"blockers":[{found}],"follow_ups":[{{"title":"Old manual","location":"docs","impact":"It is from 2020."}}]}}"#
        ),
    );
    // Another reviewer saw the same thing. Its findings come first: architecture, code, task, tests.
    world.fake(
        "code-review.1.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("Start is broken")),
    );
    world.fake(
        "decision.1.json",
        r#"{"sentence":"It crashes on start.","findings":[
        {"number":1,"label":"duplicate","reason":"The same as 2."},
        {"number":2,"label":"blocker","reason":"Every user sees it."},
        {"number":3,"label":"dismissed","reason":"Nobody will hit it."},
        {"number":4,"label":"follow-up","reason":"People do read it."}]}"#,
    );
    world.fake("work.2.sh", "echo fixed > fixed");
    world.fake(
        "work.2.json",
        r#"{"answers":[{"problem":"Crashes on start","answer":"It creates the file."}]}"#,
    );
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    let asked = world.prompt("decision.1");
    for part in [
        "#### 1. Start is broken (reported as a blocker by the code review)",
        "#### 3. Needs perfect timing (reported as a blocker by the task review)",
        "#### 4. Old manual (suggested for later by the task review)",
    ] {
        assert!(asked.contains(part), "{part} is missing: {asked}");
    }
    // Four reviewers looked, each with its own questions.
    for (turn, question) in [
        ("review.1", "Can the user do it now?"),
        (
            "code-review.1",
            "Which comments or duplicate code can be removed?",
        ),
        ("architecture-review.1", "Does each responsibility belong"),
        ("tests-review.1", "What regression would each one catch?"),
    ] {
        let prompt = world.prompt(turn);
        assert!(prompt.contains(question), "{turn}: {prompt}");
    }
    let repair = world.prompt("work.2");
    for part in [
        "### Crashes on start",
        "- What someone does: Starting it\n- What goes wrong: It stops at once.\n- How it affects them: Everyone, always.",
        "Must be true afterwards: It starts.",
        "Why it blocks: Every user sees it.",
        "repair 1 of 3",
    ] {
        assert!(repair.contains(part), "{part} is missing: {repair}");
    }
    assert!(!repair.contains("perfect timing") && !repair.contains("Old manual"));
    assert!(!repair.contains("Start is broken"), "a duplicate: {repair}");
    assert!(repair.starts_with("session=work-session-1\n"), "{repair}");
    // The second review looks at the repair only, with fresh eyes.
    let first = world.prompt("review.1");
    assert!(first.contains("the only complete review"), "{first}");
    let second = world.prompt("review.2");
    assert!(second.starts_with("session=None\n"), "a fresh look");
    assert_eq!(
        world.prompt("code-review.2"),
        "",
        "one reviewer checks a repair"
    );
    for part in [
        "Judge that change and nothing else",
        "### Crashes on start",
        "It creates the file.",
        "- Needs perfect timing (dismissed): Nobody will hit it.",
    ] {
        assert!(second.contains(part), "{part} is missing: {second}");
    }
    let range = second.split("See it with: git diff ").nth(1).unwrap();
    let range: Vec<&str> = range.lines().next().unwrap().split(' ').collect();
    let change = world.git("toy", &["diff", "--name-only", range[0], "HEAD"]);
    assert_eq!(change, "fixed", "only what changed since the first review");
    // Without a problem there is nothing to decide, and the Lead hears what was set aside.
    assert_eq!(world.prompt("decision.2"), "");
    let report = world.prompt("report.1");
    assert!(
        report.contains("- Old manual (follow-up): People do read it."),
        "{report}"
    );
    assert!(!report.contains("(dismissed)"), "{report}");
    assert!(world.published("fixed").is_some());
    // The review, the repair review and the Lead block by the same three rules.
    for turn in ["review.1", "review.2", "decision.1"] {
        assert_blocker_rule(&world.prompt(turn), turn);
    }
}

/// Asserts that a prompt blocks only when ordinary use fails, an explicit requirement is unmet
/// or the change breaks what worked, and shows a finding that does not block.
fn assert_blocker_rule(prompt: &str, turn: &str) {
    for part in [
        "Ordinary use fails.",
        "An explicit requirement is unmet.",
        "This change breaks what worked.",
        // How often a path runs decides only whether ordinary use fails.
        "blocks however seldom its path runs",
        "is not ordinary use, so it does not block for this reason",
        "Nothing else blocks",
        "A design preference.",
        "A fault that was there before this change",
        "Does not block: ",
    ] {
        assert!(prompt.contains(part), "{turn} lacks {part}: {prompt}");
    }
    assert!(
        !prompt.contains("the ordinary use that reaches it"),
        "{turn}: {prompt}"
    );
}

/// Asserts that a developer prompt keeps the work to the request: no unsolicited improvements,
/// speculative abstractions or exhaustive edge-case tests, and verification of what was asked.
fn assert_scope_rule(prompt: &str, turn: &str) {
    for part in [
        "## Stay inside the task",
        "No improvements nobody asked for",
        "no abstraction, option or extension point for a use that might come later",
        "Do not handle cases nobody asked for.",
        "Verify the requested behaviour and the regressions this change could cause.",
        "not every edge case needs a test",
        "When this turn names a problem to mend, that problem is the work, even if it has nothing to do with the goal, and the rest waits",
    ] {
        assert!(prompt.contains(part), "{turn} lacks {part}: {prompt}");
    }
}

#[test]
fn findings_that_cannot_explain_the_user_impact_are_rejected_and_clear_ones_go_through() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    let vague = r#"{"title":"Fragile export","location":"export","in_scope":true,"trigger":"Exporting","failure":" ","impact":"It could cause problems.","evidence":"e","required":"r"}"#;
    world.fake(
        "review.1.json",
        &format!(
            r#"{{"blockers":[{vague},{}],"follow_ups":[
            {{"title":"Messy code","location":"a","trigger":"","failure":"","impact":"It is hard to read."}},
            {{"title":"Old manual","location":"docs","trigger":"Reading the manual","failure":"It shows the old menu.","impact":"Every new user, once."}}]}}"#,
            problem("Crashes on start")
        ),
    );
    world.fake(
        "decision.1.json",
        r#"{"sentence":"It crashes on start.","findings":[
        {"number":1,"label":"blocker","reason":"Every user sees it."},
        {"number":2,"label":"follow-up","reason":"People do read it."}],
        "missing":[{"title":"Not nice","location":"main","in_scope":true,"trigger":"Using it","failure":"","impact":"","evidence":"e","required":"r"}]}"#,
    );
    world.fake("work.2.sh", "echo fixed > fixed");
    // The repair review reports only something vague: nobody decides and nothing is repaired.
    world.fake("review.2.json", &format!(r#"{{"blockers":[{vague}]}}"#));
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    // Every reviewer and the Lead are told what a finding must say.
    for turn in ["review.1", "code-review.1", "review.2", "decision.1"] {
        let prompt = world.prompt(turn);
        for part in [
            "- trigger: what someone does to reach it.",
            "- failure: what goes wrong then, as that person sees it.",
            "- impact: how it affects them:",
            "A finding that cannot say all three is vague",
        ] {
            assert!(prompt.contains(part), "{turn} lacks {part}: {prompt}");
        }
    }
    let decide = world.prompt("decision.1");
    assert!(decide.contains("without real impact, or vague"), "{decide}");
    assert!(
        decide.contains("#### 1. Crashes on start")
            && decide.contains("#### 2. Old manual (suggested for later by the task review)\n- Where: docs\n- What someone does: Reading the manual\n- What goes wrong: It shows the old menu.\n- How it affects them: Every new user, once."),
        "{decide}"
    );
    assert!(
        !decide.contains("Fragile export") && !decide.contains("Messy code"),
        "{decide}"
    );
    let repair = world.prompt("work.2");
    assert!(repair.contains("### Crashes on start"), "{repair}");
    assert!(
        !repair.contains("Fragile export") && !repair.contains("Not nice"),
        "{repair}"
    );
    assert_eq!(world.prompt("decision.2"), "");
    assert_eq!(world.prompt("work.3"), "");
    let report = world.prompt("report.1");
    assert!(
        report.contains("- Old manual (follow-up): People do read it."),
        "{report}"
    );
    assert!(
        report.contains("- why: what a person does, what goes wrong, and how that affects them.")
            && report.contains("If why cannot say all three in plain words, do not file it"),
        "{report}"
    );
    assert!(!report.contains("Messy code"), "{report}");
    assert!(world.ok(&["show", "1"]).contains("done"));
    // The owner can see what was rejected and why.
    let artifacts = world.path("mk4/projects/toy/artifacts/task-1");
    let logs: String = std::fs::read_dir(&artifacts)
        .unwrap()
        .map(|entry| {
            std::fs::read_to_string(entry.unwrap().path().join("log.txt")).unwrap_or_default()
        })
        .collect();
    for title in ["Fragile export", "Messy code", "Not nice"] {
        assert!(
            logs.contains(&format!("rejected: {title}. It does not say what someone does, what goes wrong and how that affects them.")),
            "{title}: {logs}"
        );
    }
}

#[test]
fn the_lead_judges_again_when_the_owner_writes_meanwhile() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    let say = |text: &str| format!("{} say --task 1 '{text}'", env!("CARGO_BIN_EXE_ktask-mk4"));
    world.fake("review.1.sh", &say("Make it blue."));
    world.fake("decision.1.sh", &say("No, green."));
    world.fake(
        "decision.2.json",
        &format!(r#"{{"missing":[{}]}}"#, problem("It is not green")),
    );
    world.ok(&["add", "Paint"]);
    world.ok(&["run"]);
    assert!(world.prompt("decision.1").contains("Make it blue."));
    assert!(world.prompt("decision.2").contains("No, green."));
    assert!(world.prompt("work.2").contains("### It is not green"));
    assert_eq!(world.prompt("decision.3"), "");
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn the_lead_judges_again_without_new_reviews_when_the_workflow_changed_the_files_meanwhile() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    // The version step changes a file after the review.
    world.fake("work.2.sh", "echo 2 > version");
    let say = |text: &str| format!("{} say --task 1 '{text}'", env!("CARGO_BIN_EXE_ktask-mk4"));
    world.fake("review.1.sh", &say("Make it blue."));
    world.fake("decision.1.sh", &say("No, green."));
    world.ok(&["add", "Paint"]);
    world.ok(&["run"]);
    assert!(world.prompt("decision.2").contains("No, green."));
    let shown = world.ok(&["show", "1"]);
    assert_eq!(world.prompt("review.2"), "", "{shown}");
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn the_lead_designs_a_big_task_first_and_the_result_is_published() {
    let world = World::reviewed();
    world.fake("work.1.sh", "touch ok; echo hello > hello.txt");
    world.ok(&[
        "add",
        "Say hello",
        "--goal",
        "Greet the user",
        "--complexity",
        "L",
    ]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("done") && shown.contains("The user has it now."),
        "{shown}"
    );
    assert_eq!(world.published("hello.txt").as_deref(), Some("hello\n"));
    assert!(
        world
            .git("origin.git", &["log", "-1", "--format=%B", "main"])
            .contains("ktask-mk4 task #1")
    );
    // The folder is left clean, on its branch, with what was delivered.
    assert_eq!(
        world.git("toy", &["status", "--porcelain", "--branch"]),
        "## main...origin/main"
    );
    assert!(world.path("toy/hello.txt").exists());
    assert_eq!(world.git("toy", &["branch", "--list", "ktask-mk4/*"]), "");
    assert!(world.prompt("work.1").contains("Greet the user"));
    assert!(world.prompt("work.1").contains("Keep it small."));
    // The full check had passed on the same files, so it did not run twice.
    assert!(
        shown.contains("Passed before on exactly these files."),
        "{shown}"
    );
    let stats = world.ok(&["stats"]);
    assert!(
        stats.starts_with("Too early to say: 1 of 10 tasks are delivered.\n"),
        "{stats}"
    );
    assert!(stats.contains("Without repairs        100%"), "{stats}");
    assert!(stats.contains("Written tokens per task"), "{stats}");
    // Everyone knows which check ktask-mk4 runs, so nobody runs or asks for it too.
    for turn in ["work.1", "review.1"] {
        assert!(world.prompt(turn).contains("ktask-mk4 runs `"), "{turn}");
    }
}

#[test]
fn a_check_that_never_passes_ends_the_task_and_the_lead_helps_from_the_second_fix() {
    let world = World::new();
    world.fake("work.1.sh", "touch nearly");
    world.ok(&["add", "Never works"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("failed") && shown.contains("The approach does not work."),
        "{shown}"
    );
    assert!(world.prompt("work.2").contains("fix 1 of 5"));
    assert!(!world.prompt("work.2").contains("Delete the extra code."));
    assert!(world.prompt("work.3").contains("Delete the extra code."));
    assert!(world.prompt("work.6").contains("fix 5 of 5"));
    assert_eq!(world.prompt("work.7"), "", "a sixth fix");
    assert_eq!(world.prompt("review.1"), "", "nobody reviews what fails");
    assert_eq!(
        world.prompt("design.1"),
        "",
        "only big tasks are designed first"
    );
    // The developer keeps its session during the task.
    assert!(
        world
            .prompt("work.6")
            .starts_with("session=work-session-1\n")
    );
    assert_eq!(world.published("nearly"), None);
}

#[test]
fn starting_code_that_fails_its_check_is_mended_before_the_task_begins() {
    let world = World::with_exact_checks("true", "test -f ok");
    world.fake("work.1.sh", "touch ok");
    world.fake("work.2.sh", "echo hello > hello.txt");
    world.fake("work.3.sh", "echo more > more.txt");
    world.ok(&["add", "Say hello"]);
    world.ok(&["add", "Say more"]);
    world.ok(&["run"]);
    let mend = world.prompt("work.1");
    for part in [
        "cannot start yet",
        "try 1 of 3",
        "The check `test -f ok` ended with exit code 1.",
        "Do not start the task itself.",
    ] {
        assert!(mend.contains(part), "{part} is missing: {mend}");
    }
    assert_scope_rule(&mend, "work.1");
    // Then the task begins, with the same developer.
    let begin = world.prompt("work.2");
    assert!(
        begin.starts_with("session=work-session-1\nYou are the developer. You own this task"),
        "{begin}"
    );
    assert!(world.published("ok").is_some() && world.published("hello.txt").is_some());
    // What was delivered had passed, so the next task starts at once.
    let second = world.ok(&["show", "2"]);
    assert!(second.contains("done"), "{second}");
    let start = second
        .lines()
        .find(|line| line.contains(" start "))
        .unwrap();
    assert!(
        start.contains("Passed before on exactly these files."),
        "{start}"
    );
    assert!(world.prompt("work.3").contains("You own this task"));
}

#[test]
fn a_task_does_not_begin_on_starting_code_that_cannot_be_mended() {
    let world = World::with_exact_checks("true", "test -f ok");
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("failed") && shown.contains("`test -f ok` ended with exit code 1."),
        "{shown}"
    );
    assert!(world.prompt("work.3").contains("try 3 of 3"));
    assert_eq!(
        world.prompt("work.4"),
        "",
        "a fourth try, or the task itself"
    );
    assert_eq!(world.prompt("final.1"), "", "there is no work to accept");
}

/// What a developer returns about a check that fails because the place where it runs is broken.
/// What an outage report says in place of a description of work.
const OUTAGE: &str = "The shared test service is down.";
const OUTAGE_DEMO: &str = "The service gives no answer.";

fn outside(same_as: &str) -> String {
    outside_titled(same_as, "The shared test service answers again")
}

fn outside_titled(same_as: &str, title: &str) -> String {
    format!(
        r#"{{"result":"blocked","sentence":"{OUTAGE}","demo":"{OUTAGE_DEMO}","blocked_on":"The shared test service answers again.","outside":{{"same_as":{same_as},"title":"{title}","why":"Every check that needs the service fails, so no task can be delivered.","who":"Every task, on every run.","if_skipped":"Nothing is delivered.","advice":"Restart the service; the check passes then. S.","technical":"`test -f ../fake/up` fails: the file is missing.","complexity":"S"}}}}"#
    )
}

#[test]
fn a_failure_outside_the_project_is_filed_once_and_its_tasks_wait_at_the_check() {
    let world = World::with_exact_checks("true", "test -f ../fake/up");
    world.fake("work.1.json", &outside("null"));
    world.fake("work.2.json", &outside("3"));
    world.ok(&["add", "Say hello"]);
    world.ok(&["add", "Say more"]);
    world.ok(&["run"]);
    let mend = world.prompt("work.1");
    for part in [
        "When the failure lies outside the project",
        "anything that this task's change causes is never outside",
        "do not skip, weaken or delete the check",
    ] {
        assert!(mend.contains(part), "{part} is missing: {mend}");
    }
    // The second task sees the item and only points to it.
    assert!(
        world
            .prompt("work.2")
            .contains("- #3 The shared test service answers again"),
        "{}",
        world.prompt("work.2")
    );
    assert_eq!(world.prompt("work.3"), "", "a repair of what lies outside");
    let status = world.ok(&["status"]);
    assert!(
        status.contains("#1    blocked") && status.contains("#2    blocked"),
        "{status}"
    );
    let items = world.db().query_row(
        "SELECT count(*) FROM tasks WHERE state='incoming'",
        [],
        |r| r.get::<_, i64>(0),
    );
    assert_eq!(items.unwrap(), 1, "{status}");
    let item = world.ok(&["show", "3"]);
    assert!(
        item.contains("incoming") && item.contains("Every task, on every run."),
        "{item}"
    );
    let waits = world.ok(&["show", "1"]);
    for part in [
        "outside the project",
        "What has to work again: The shared test service answers again.",
        "#3 in Incoming describes it.",
        "choose Try again on #1",
    ] {
        assert!(waits.contains(part), "{part} is missing: {waits}");
    }
    assert!(
        world
            .ok(&["discussion", "1"])
            .contains("choose Try again on #1")
    );

    // Once it works again, the check runs again and the tasks go on, with no try used up.
    world.fake("up", "");
    world.fake("work.3.sh", "echo hello > hello.txt");
    world.ok(&["retry", "1"]);
    world.ok(&["retry", "2"]);
    world.ok(&["run"]);
    assert!(world.prompt("work.3").contains("You own this task"));
    assert!(world.ok(&["show", "1"]).contains("done"));
    assert!(world.ok(&["show", "2"]).contains("done"));
    assert!(world.published("hello.txt").is_some());
    let starts = world.db().query_row(
        "SELECT group_concat(state, ' ') FROM (SELECT state FROM steps
           WHERE task=1 AND step='start' ORDER BY id)",
        [],
        |r| r.get::<_, String>(0),
    );
    assert_eq!(starts.unwrap(), "failed passed");
}

#[test]
fn finished_work_waits_at_the_check_that_meets_an_outage_and_is_delivered_once_it_passes() {
    // The starting code passes; the work of the task meets the outage in its full check.
    let world = World::with_exact_checks(
        "true",
        r#"git diff --quiet "$KTASK_MK4_BASE_COMMIT" HEAD || test -f ../fake/up"#,
    );
    world.fake("work.1.sh", "echo hello > hello.txt");
    world.fake("work.2.json", &outside("null"));
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    assert!(world.prompt("work.2").contains("fix 1 of 5"));
    let waits = world.ok(&["show", "1"]);
    for part in [
        "blocked",
        "#2 in Incoming describes it.",
        "choose Try again on #1",
    ] {
        assert!(waits.contains(part), "{part} is missing: {waits}");
    }
    let cursor = || {
        world
            .db()
            .query_row("SELECT cursor FROM tasks WHERE id=1", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap()
    };
    assert_eq!(cursor(), "full");
    assert_eq!(world.published("hello.txt"), None);

    // The owner rejects the item, and the outage goes on: the developer is asked anew, sees the
    // rejection and files nothing.
    world.ok(&["cancel", "2", "I restart it by hand."]);
    world.fake("work.3.json", &outside_titled("null", ""));
    world.ok(&["retry", "1"]);
    world.ok(&["run"]);
    let again = world.prompt("work.3");
    assert!(
        again.contains("fix 1 of 5") && !again.contains("Your turn was interrupted"),
        "{again}"
    );
    assert!(
        again.contains("- The shared test service answers again: I restart it by hand."),
        "{again}"
    );
    assert!(world.ok(&["show", "1"]).contains("blocked"));

    // It works again, and the work goes on as it was built. The service goes down once more
    // after the version step, at the last check before delivery.
    world.fake("up", "");
    world.fake("version.1.sh", r#"echo 2 > VERSION; rm "$FAKE/up""#);
    // The version step keeps what the implementation said.
    world.fake(
        "version.1.json",
        r#"{"sentence":"The user is greeted.","demo":"Demo 1."}"#,
    );
    world.fake("work.4.json", &outside_titled("null", ""));
    world.ok(&["retry", "1"]);
    world.ok(&["run"]);
    assert_eq!(cursor(), "merged");
    assert_eq!(world.published("hello.txt"), None);
    for turn in [
        "review.1",
        "code-review.1",
        "architecture-review.1",
        "tests-review.1",
        "version.1",
    ] {
        let prompt = world.prompt(turn);
        assert!(prompt.contains("Demo 1."), "{turn}: {prompt}");
        assert!(
            !prompt.contains(OUTAGE) && !prompt.contains(OUTAGE_DEMO),
            "{turn}: {prompt}"
        );
    }

    // Once it works, the last check passes on the same work, which is delivered as the work.
    world.fake("up", "");
    world.ok(&["retry", "1"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(shown.contains("done"), "{shown}");
    assert_eq!(world.published("hello.txt").as_deref(), Some("hello\n"));
    assert_eq!(world.published("VERSION").as_deref(), Some("2\n"));
    assert_eq!(
        world.prompt("work.5"),
        "",
        "the task was built or repaired again"
    );
    let message = world.git("origin.git", &["log", "-1", "--format=%B", "main"]);
    let about = shown.split(" attempt ").next().unwrap();
    assert!(message.contains("The user is greeted."), "{message}");
    assert!(
        about.contains("The user is greeted.") && about.contains("Demo 1."),
        "{about}"
    );
    for text in [&message, about] {
        assert!(
            !text.contains(OUTAGE) && !text.contains(OUTAGE_DEMO),
            "{text}"
        );
    }
    let items = world
        .db()
        .query_row("SELECT count(*) FROM tasks WHERE id > 1", [], |r| {
            r.get::<_, i64>(0)
        });
    assert_eq!(items.unwrap(), 1, "the outage was filed again");
    let checks = world.db().query_row(
        "SELECT group_concat(step || ' ' || state, ', ') FROM (SELECT step, state FROM steps
           WHERE task=1 AND step IN ('full', 'merged') ORDER BY id)",
        [],
        |r| r.get::<_, String>(0),
    );
    assert_eq!(
        checks.unwrap(),
        "full failed, full failed, full passed, merged failed, merged passed"
    );
}

#[test]
fn a_failure_caused_by_the_change_still_goes_to_repair() {
    let world = World::new();
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    let fix = world.prompt("work.2");
    assert!(fix.contains("fix 1 of 5"), "{fix}");
    assert!(
        fix.contains("anything that this task's change causes is never outside"),
        "{fix}"
    );
    assert!(world.ok(&["show", "1"]).contains("done"));
    let items = world.db().query_row(
        "SELECT count(*) FROM tasks WHERE state='incoming'",
        [],
        |r| r.get::<_, i64>(0),
    );
    assert_eq!(items.unwrap(), 0);
}

/// What a developer says about work that would let the label printing be tried on standard Linux.
fn printer_item(same_as: &str) -> String {
    format!(
        r#"{{"same_as":{same_as},"title":"Printing labels can be tried without the label printer","why":"The owner asks for a change to the labels, and nobody can see a printed label before it is delivered.","who":"Every task that changes the labels.","if_skipped":"Label changes are delivered untried.","advice":"A stand-in that records what would be printed. M.","technical":"src/print.rs talks to /dev/usb/lp0.","complexity":"M"}}"#
    )
}

#[test]
fn work_that_needs_a_special_environment_goes_to_incoming_once_and_the_task_goes_on() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok; echo labels > labels.txt");
    world.fake(
        "work.1.json",
        &format!(r#"{{"environment":[{}]}}"#, printer_item("null")),
    );
    world.fake(
        "review.1.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("Start is broken")),
    );
    world.fake(
        "decision.1.json",
        r#"{"sentence":"It crashes on start.","findings":[{"number":1,"label":"blocker","reason":"Every user sees it."}]}"#,
    );
    // The repair sees the item and only points to it.
    world.fake("work.2.sh", "echo fixed > fixed");
    world.fake(
        "work.2.json",
        &format!(r#"{{"environment":[{}]}}"#, printer_item("2")),
    );
    world.ok(&["add", "Print labels"]);
    world.ok(&["run"]);
    let build = world.prompt("work.1");
    for part in [
        "When trying it needs a special environment",
        "Do not do it in this task, and do not set up that hardware",
        "Do not skip, weaken, delete or mark as ignored a test because the environment is missing.",
        "Ordinary project dependencies are not special",
    ] {
        assert!(build.contains(part), "{part} is missing: {build}");
    }
    let review = world.prompt("review.1");
    assert!(
        review.contains("Making that testable on standard Linux is separate work")
            && review.contains("still blocks, as an unmet requirement"),
        "{review}"
    );
    let repair = world.prompt("work.2");
    assert!(
        repair.contains("repair 1 of")
            && repair.contains("- #2 Printing labels can be tried without the label printer"),
        "{repair}"
    );
    assert!(
        world
            .prompt("report.1")
            .contains("work that lets something be tried on standard Linux"),
        "{}",
        world.prompt("report.1")
    );

    assert!(world.ok(&["show", "1"]).contains("done"));
    assert_eq!(world.published("labels.txt").as_deref(), Some("labels\n"));
    assert_eq!(world.published("fixed").as_deref(), Some("fixed\n"));
    let items = world.db().query_row(
        "SELECT group_concat(id || ' ' || state, ', ') FROM tasks WHERE id > 1",
        [],
        |r| r.get::<_, String>(0),
    );
    assert_eq!(items.unwrap(), "2 incoming", "filed more than once");
    let item = world.ok(&["show", "2"]);
    for part in [
        "Printing labels can be tried without the label printer",
        "Every task that changes the labels.",
    ] {
        assert!(item.contains(part), "{part} is missing: {item}");
    }
    let filed = world.db().query_row(
        "SELECT group_concat(text, ' | ') FROM events WHERE task=2",
        [],
        |r| r.get::<_, String>(0),
    );
    assert!(
        filed
            .as_deref()
            .unwrap()
            .contains("Until it is done, part of #1 can be tried only in a special environment."),
        "{filed:?}"
    );
}

#[test]
fn a_suggestion_the_owner_rejected_long_ago_is_still_known_to_the_lead() {
    // Also where the state folder is under /tmp, which every agent sees empty.
    let world = World::with_state_under_tmp();
    world.fake("work.1.sh", "touch ok");
    let cases: Vec<String> = (1..=45)
        .map(|n| {
            format!(
                r#"{{"title":"Rare case {n}","why":"A user meets it.","who":"Some.","if_skipped":"It stays.","advice":"Fix it.","technical":"src","complexity":"S","caused_by_task":false}}"#
            )
        })
        .collect();
    world.fake(
        "report.1.json",
        &format!(
            r#"{{"summary":"Done.","edge_cases":[{}]}}"#,
            cases.join(",")
        ),
    );
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    for id in 2..=46 {
        world.ok(&["cancel", &id.to_string(), &format!("Not wanted {}", id - 1)]);
    }
    // The Lead of the next task looks up the oldest rejection, as a real one would.
    world.fake("work.2.sh", "touch ok2");
    world.fake(
        "report.2.command.1",
        r#"grep -h "Rare case 1:" "$(sed -n 's/.* is in \(.*rejected\.md\), one per line.*/\1/p' "$FAKE/report.2.prompt" | head -1)""#,
    );
    // The owner reconsiders the oldest one: the empty-queue review leaves that to the owner.
    world.ok(&["add", "Rare case 1", "--incoming"]);
    world.ok(&["add", "Second"]);
    world.ok(&["run"]);
    let groom = world.prompt("groom.1");
    assert!(
        groom.contains("### #47 Rare case 1") && !groom.contains("rejected.md"),
        "{groom}"
    );
    assert!(world.ok(&["show", "47"]).contains("incoming"));
    let report = world.prompt("report.2");
    let listed = report
        .split("### Rejected by the owner before")
        .nth(1)
        .unwrap();
    assert!(
        listed.contains("- Rare case 45: Not wanted 45")
            && listed.contains("- Rare case 6: Not wanted 6")
            && !listed.contains("- Rare case 5:"),
        "{report}"
    );
    assert!(
        listed.contains("Only the newest are listed here") && listed.contains("rejected.md"),
        "{report}"
    );
    assert_eq!(
        std::fs::read_to_string(world.path("fake/report.2.output.1")).unwrap(),
        "- Rare case 1: Not wanted 1 | Found during #1. | Why: A user meets it. | Who runs into it: Some. \
         | If it was skipped: It stays. | Details: src\n"
    );
    // The same reaches the developer, who may report work that needs a special environment.
    assert!(
        world
            .prompt("work.2")
            .contains("Only the newest are listed here"),
        "{}",
        world.prompt("work.2")
    );
}

#[test]
fn an_old_rejection_without_a_reason_still_says_what_the_case_was() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "report.1.json",
        r#"{"summary":"Done.","edge_cases":[{"title":"Labels  wrap","why":"A long label runs off the page.\nIt is cut.","who":"Owners of long names.","if_skipped":"Labels are cut.","advice":"Wrap.","technical":"src/label.rs","complexity":"S","caused_by_task":false}]}"#,
    );
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    world.ok(&["cancel", "2"]);
    world.fake("work.2.sh", "touch ok2");
    world.fake(
        "report.2.command.1",
        r#"grep -h "Labels  wrap:" "$(sed -n 's/.* is in \(.*rejected\.md\), one per line.*/\1/p' "$FAKE/report.2.prompt" | head -1)""#,
    );
    world.ok(&["add", "Second"]);
    world.ok(&["run"]);
    let report = world.prompt("report.2");
    let listed = report
        .split("### Rejected by the owner before")
        .nth(1)
        .unwrap();
    assert!(
        listed.contains("- Labels  wrap: Rejected by the owner.\n")
            && listed.contains("rejected.md"),
        "{report}"
    );
    assert!(!listed.contains("src/label.rs"), "{report}");
    assert_eq!(
        std::fs::read_to_string(world.path("fake/report.2.output.1")).unwrap(),
        "- Labels  wrap: Rejected by the owner. | Found during #1. | Why: A long label runs off the page. It is cut. \
         | Who runs into it: Owners of long names. | If it was skipped: Labels are cut. | Details: src/label.rs\n"
    );
}

#[test]
fn the_lead_keeps_what_the_owners_decisions_on_its_suggestions_have_in_common_and_files_by_it() {
    // The starting code passes until someone else pushes a file that breaks it.
    let world = World::with_exact_checks("true", "test ! -f broken");
    let item = |title: &str, advice: &str, caused: bool| {
        format!(
            r#"{{"title":"{title}","why":"A user meets it.","who":"Some.","if_skipped":"It stays.","advice":"{advice}","technical":"src","complexity":"S","caused_by_task":{caused}}}"#
        )
    };
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "report.1.json",
        &format!(
            r#"{{"summary":"Done.","follow_ups":[{}],"edge_cases":[{},{},{}]}}"#,
            item("Lead drops this", "Fix it.", true),
            item("Hand-built folder loses a file", "Fix it, small.", false),
            item(
                "Hand-edited database loses a row",
                "Fix it, it is rare.",
                false
            ),
            item("Two runners at once lose a step", "Worth doing.", false),
        ),
    );
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    // The owner approves the fault, thinks again and returns it; the rest they decide on.
    world.ok(&["promote", "2"]);
    world.ok(&["demote", "2"]);
    world.ok(&["cancel", "3", "Deliberately constructed setup"]);
    world.ok(&["cancel", "4", ""]);
    world.ok(&["promote", "5"]);
    let rule = "Rare cases that only a setup built by hand reaches are rejected: do not file them.";
    world.fake(
        "learn.1.json",
        &format!(
            r#"{{"sentence":"Hand-built setups are not wanted.","memory_add":[{{"section":"Suggestions","text":"{rule}"}}]}}"#
        ),
    );
    world.fake("work.2.sh", "touch ok2");
    world.fake("work.3.sh", "touch ok3");
    world.fake(
        "report.3.json",
        &format!(
            r#"{{"summary":"Done.","follow_ups":[{}]}}"#,
            item("Another fault", "Fix it.", true)
        ),
    );
    // With the queue empty, the Lead rejects the fault the owner returned.
    world.fake(
        "groom.2.json",
        r#"{"items":[{"id":2,"action":"reject","reason":"Too small."}]}"#,
    );
    world.ok(&["add", "Second"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "2"]).contains("The Lead rejected it"));
    // At its next turn the Lead reads what the owner decided, with its own advice at the time.
    let learn = world.prompt("learn.1");
    let decided = learn.split("## What the owner decided").nth(1).unwrap();
    let (rejected, taken) = decided.split_once("### Taken up").unwrap();
    assert!(
        rejected.contains("#### #3 Hand-built folder loses a file")
            && rejected.contains("> Deliberately constructed setup")
            && rejected.contains("#### #4 Hand-edited database loses a row")
            && rejected.contains("Fix it, it is rare.")
            && taken.contains("#### #5 Two runners at once lose a step")
            && taken.contains("Worth doing."),
        "{learn}"
    );
    assert!(!decided.contains("Rejected by the owner."), "{learn}");
    assert!(!learn.contains("Lead drops this"), "{learn}");
    // It keeps one rule for the kind, which the owner sees as any other memory entry.
    let memory = world.ok(&["files", "show", "memory.md"]);
    let suggestions = memory.split("## Suggestions").nth(1).unwrap();
    assert_eq!(suggestions.matches("- [M").count(), 1, "{memory}");
    assert!(suggestions.contains(rule), "{memory}");
    let events: String = world
        .db()
        .query_row("SELECT group_concat(text, '\n') FROM events", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(
        events.contains(&format!("The Lead will remember: {rule}")),
        "{events}"
    );
    // Someone else breaks the starting code, so the next task first mends it.
    world.git("other", &["pull", "-q"]);
    std::fs::write(world.path("other/broken"), "").unwrap();
    world.git("other", &["add", "broken"]);
    world.git("other", &["commit", "-qm", "Break"]);
    world.git("other", &["push", "-q"]);
    world.fake("work.4.sh", "rm broken");
    world.fake("work.5.sh", "touch ok4");
    world.ok(&["add", "Third"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "8"]).contains("done"));
    // Whoever files suggestions afterwards sees the rule and checks each item against it, also
    // when mending the starting code is the developer's first turn.
    let mend = world.prompt("work.4");
    assert!(mend.contains("broken"), "{mend}");
    for prompt in [world.prompt("report.2"), world.prompt("work.2"), mend] {
        assert!(prompt.contains(rule), "{prompt}");
        let asks = [
            "check each item against those entries",
            "Check each follow-up and edge case",
        ];
        assert!(
            prompt.contains("Suggestions section of the project memory")
                && asks.iter().any(|a| prompt.contains(a)),
            "{prompt}"
        );
    }
    // The owner's rejections are listed, not the one the Lead gave after the owner's approval.
    let report = world.prompt("report.4");
    let rejected = report
        .split("### Rejected by the owner before")
        .nth(1)
        .unwrap();
    assert!(
        rejected.contains("Hand-built folder loses a file: Deliberately constructed setup")
            && !rejected.contains("Lead drops this"),
        "{report}"
    );
    // With nothing decided since, no second turn learned anything.
    assert_eq!(world.prompt("learn.2"), "");
}

#[test]
fn a_rule_about_suggestions_keeps_its_number_when_the_owners_decisions_change_it() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "report.1.json",
        r#"{"summary":"Done.","edge_cases":[{"title":"Rare loss","why":"A user meets it.","who":"Few.","if_skipped":"It stays.","advice":"Fix it.","technical":"src","complexity":"S","caused_by_task":false}]}"#,
    );
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    world.ok(&["cancel", "2", "Too rare"]);
    let memory = world.path("mk4/projects/toy/memory.md");
    std::fs::write(
        &memory,
        "## Lessons\n- [M4] A refinement of the kind in M3.\n\n## Suggestions\n- [M3] Rare cases wait.\n",
    )
    .unwrap();
    world.fake(
        "learn.1.json",
        r#"{"sentence":"No rare cases.","memory_remove":["M3"],"memory_add":[{"section":"Suggestions","text":"[M3] Rare cases are rejected."}]}"#,
    );
    world.fake("work.2.sh", "touch ok2");
    world.ok(&["add", "Second"]);
    world.ok(&["run"]);
    let learn = world.prompt("learn.1");
    // The one rule that every turn of the Lead gets.
    assert_eq!(learn.matches("in memory_remove").count(), 1, "{learn}");
    assert!(
        learn.contains("the new text in memory_add, beginning with the same mark"),
        "{learn}"
    );
    assert_eq!(
        std::fs::read_to_string(memory).unwrap(),
        "## Lessons\n- [M4] A refinement of the kind in M3.\n\n## Suggestions\n- [M3] Rare cases are rejected.\n"
    );
}

#[test]
fn starting_code_that_needs_a_special_environment_waits_until_the_work_that_makes_it_testable_is_delivered()
 {
    // The check passes once the project is formatted and has a stand-in for the printer.
    let world = World::with_exact_checks("true", "test -f formatted && test -f stand-in");
    let outside = |same_as: &str| {
        let item = printer_item(same_as);
        let item = item.strip_suffix('}').unwrap();
        format!(
            r#"{{"result":"blocked","sentence":"The tests need the label printer.","demo":"No printer here.","blocked_on":"The label printer.","outside":{item},"special_environment":true}}}}"#
        )
    };
    // The first task mends an ordinary fault of the starting code, then meets the printer.
    world.fake("work.1.sh", "touch formatted; echo kept > repair");
    world.fake("work.2.json", &outside("null"));
    world.fake("work.3.json", &outside("3"));
    world.ok(&["add", "Print labels"]);
    world.ok(&["add", "Print receipts"]);
    world.ok(&["run"]);
    let mend = world.prompt("work.2");
    for part in [
        "When trying it needs a special environment",
        "When the failure lies outside the project",
        "Making a test that needs a special environment testable on standard Linux is separate work, unless it is what this task is for.",
        "special_environment: true if the check fails only because a test needs a special environment",
        "Report this dependency only here, never also in environment",
    ] {
        assert!(mend.contains(part), "{part} is missing: {mend}");
    }
    assert!(
        world
            .prompt("work.3")
            .contains("- #3 Printing labels can be tried without the label printer")
    );
    let items = world.db().query_row(
        "SELECT count(*) FROM tasks WHERE state='incoming'",
        [],
        |r| r.get::<_, i64>(0),
    );
    assert_eq!(items.unwrap(), 1, "filed more than once");
    for task in ["1", "2"] {
        let waits = world.ok(&["show", task]);
        for part in [
            "blocked",
            "its check needs something that standard Linux does not have",
            "What it needs: The label printer.",
            &format!(
                "#3 in Incoming makes it testable: approve #3, and once it is delivered, choose Try again on #{task}"
            ),
        ] {
            assert!(waits.contains(part), "{part} is missing: {waits}");
        }
    }

    // The owner approves the item. Its own starting code fails the same check, and making the
    // printer testable is its work, so its developer mends it there.
    world.fake("work.4.sh", "touch formatted stand-in");
    world.ok(&["promote", "3"]);
    world.ok(&["run"]);
    assert!(world.prompt("work.4").contains(
        "If making a dependency testable is what this task is for, it is the work of this task"
    ));
    assert!(world.ok(&["show", "3"]).contains("done"));
    assert_eq!(world.published("stand-in").as_deref(), Some(""));

    // Try again: the check runs on the delivered stand-in together with the first task's own
    // mend, passes, and both tasks are delivered.
    world.ok(&["retry", "1"]);
    world.ok(&["retry", "2"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "1"]).contains("done"));
    assert!(world.ok(&["show", "2"]).contains("done"));
    assert_eq!(world.published("repair").as_deref(), Some("kept\n"));
    let starts = world.db().query_row(
        "SELECT group_concat(state, ' ') FROM (SELECT state FROM steps
           WHERE task=1 AND step='start' AND kind='check' ORDER BY id)",
        [],
        |r| r.get::<_, String>(0),
    );
    assert_eq!(starts.unwrap(), "failed failed passed");
    assert_eq!(world.prompt("work.8"), "", "a task was repaired again");
}

/// Sets the project's coverage command.
fn measure_coverage_with(world: &World, command: &str) {
    world.project_setting("coverage: null", &format!("coverage: '{command}'"));
}

#[test]
fn changes_nobody_committed_stop_the_run_and_stay_as_they_are() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    std::fs::write(world.path("toy/notes.txt"), "mine\n").unwrap();
    world.ok(&["add", "Start"]);
    world.refused(&["run"]);
    let status = world.ok(&["status"]);
    assert!(
        status.contains("Stopped: ")
            && status.contains("has changes that are not committed, such as notes.txt.")
            && status.contains("#1    ready"),
        "{status}"
    );
    assert_eq!(world.prompt("work.1"), "", "nothing was started");
    let notes = std::fs::read_to_string(world.path("toy/notes.txt")).unwrap();
    assert_eq!(notes, "mine\n");
    // Committed, they are the owner's own work. It is not published and not lost.
    world.git("toy", &["add", "--all"]);
    world.git("toy", &["commit", "--quiet", "-m", "Mine"]);
    world.ok(&["run"]);
    assert!(world.published("ok").is_some() && world.published("notes.txt").is_none());
    let mine = world.git("toy", &["log", "-1", "--format=%s", "main"]);
    assert_eq!(mine, "Mine");
    assert_eq!(
        world.git("toy", &["rev-parse", "HEAD"]),
        world.git("toy", &["rev-parse", "origin/main"]),
        "the folder shows what is delivered"
    );
}

#[test]
fn work_that_the_base_branch_already_has_is_delivered_without_a_commit() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok; echo same > shared.txt");
    // While the task is reviewed, the same files arrive on the base branch from elsewhere.
    world.fake(
        "review.1.sh",
        "cd ../other && touch ok && echo same > shared.txt && git add -A && git commit -qm Other && git push -q",
    );
    world.ok(&["add", "Share"]);
    world.ok(&["run"]);
    let other = world.git("other", &["rev-parse", "HEAD"]);
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains(&format!("Delivered as {}.", &other[..10])),
        "{shown}"
    );
    assert_eq!(world.git("origin.git", &["rev-parse", "main"]), other);
}

#[test]
fn local_delivery_commits_to_the_folders_branch_and_follows_the_owners_commits() {
    let world = World::new();
    world.project_setting("deliver: push", "deliver: local");
    world.setting("tidy_above_mb: 100", "tidy_above_mb: 1");
    // Something of the owner's that Git ignores.
    std::fs::write(world.path("toy/.git/info/exclude"), "mine/\n").unwrap();
    std::fs::create_dir(world.path("toy/mine")).unwrap();
    std::fs::write(world.path("toy/mine/big"), vec![7; 2_000_000]).unwrap();
    world.fake("work.1.sh", "touch ok; echo one > one");
    world.ok(&["add", "One"]);
    world.ok(&["run"]);
    let delivered = world.git("toy", &["log", "-1", "--format=%B", "main"]);
    assert!(delivered.contains("ktask-mk4 task #1"), "{delivered}");
    assert_eq!(
        world.git("toy", &["status", "--porcelain", "--branch"]),
        "## main...origin/main [ahead 1]"
    );
    assert!(world.published("one").is_none(), "nothing is pushed");
    // The operator sees only what the task left, so what lay there before is not its business.
    assert_eq!(world.prompt("tidy.1"), "");
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("Nothing to tidy up: the task left "),
        "{shown}"
    );
    assert!(world.path("toy/mine/big").exists());
    // What the owner commits there is where the next task starts.
    std::fs::write(world.path("toy/theirs.txt"), "theirs\n").unwrap();
    world.git("toy", &["add", "--all"]);
    world.git("toy", &["commit", "--quiet", "-m", "Mine"]);
    world.fake("work.2.sh", "cp theirs.txt two");
    world.ok(&["add", "Two"]);
    world.ok(&["run"]);
    let log = world.git("toy", &["log", "-3", "--format=%s", "main"]);
    let log: Vec<&str> = log.lines().collect();
    assert_eq!(log[1], "Mine", "{log:?}");
    let two = std::fs::read_to_string(world.path("toy/two")).unwrap();
    assert_eq!(two, "theirs\n");
}

#[test]
fn the_metrics_show_duplicates_the_backlog_the_check_and_the_coverage() {
    let world = World::new();
    measure_coverage_with(&world, r#"printf "LF:40\nLH:30\n" > "$KTASK_MK4_COVERAGE""#);
    world.fake("work.1.sh", "touch ok");
    // Two reviewers report the same thing.
    for review in ["review.1.json", "code-review.1.json"] {
        let blockers = problem("Start is broken");
        world.fake(review, &format!(r#"{{"blockers":[{blockers}]}}"#));
    }
    world.fake(
        "decision.1.json",
        r#"{"sentence":"It crashes on start.","findings":[
        {"number":1,"label":"duplicate","reason":"The same as 2."},
        {"number":2,"label":"blocker","reason":"Every user sees it."}]}"#,
    );
    world.ok(&["add", "Start"]);
    world.ok(&["add", "An idea", "--incoming"]);
    world.ok(&["run"]);
    // Time does not pass for a fake agent, so the check gets its ninety seconds here.
    let db = rusqlite::Connection::open(world.path("mk4/projects/toy/project.db")).unwrap();
    db.execute(
        "UPDATE steps SET finished = started + 90 WHERE kind = 'check' AND dir <> ''",
        [],
    )
    .unwrap();
    let stats = world.ok(&["stats"]);
    for line in [
        "Delivered              1",
        "Duplicate findings     50%",
        "Full check, one run    1m 30s",
        "Backlog                1",
        "Backlog growth, week",
        "Line coverage          75.0%",
    ] {
        assert!(stats.contains(line), "{line} is missing: {stats}");
    }
    let weeks = world.ok(&["stats", "week"]);
    assert!(
        weeks.contains("\nWeek of 2") && weeks.contains("Line coverage          75.0%"),
        "{weeks}"
    );
    // A Monday may begin at any point above, so no one week's growth is certain. All weeks
    // together grew from nothing to the one item that is left.
    let growth: i64 = weeks
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Backlog growth, week"))
        .map(|growth| growth.trim().parse::<i64>().unwrap())
        .sum();
    assert_eq!(growth, 1, "{weeks}");
    // Other comparisons are not periods, so they say nothing about the project as a whole.
    let workflows = world.ok(&["stats", "workflow"]);
    assert!(
        workflows.contains("Duplicate findings     50%") && !workflows.contains("Backlog"),
        "{workflows}"
    );
    // The next delivery comes too soon for another measurement.
    world.ok(&["add", "More"]);
    world.ok(&["run"]);
    let measured = |db: &rusqlite::Connection| -> Vec<(String, String)> {
        db.prepare("SELECT state, sentence FROM steps WHERE step = 'coverage' ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        measured(&db),
        [(
            "passed".to_string(),
            "Tests reach 75.0% of the lines: 30 of 40.".to_string()
        )]
    );
}

#[test]
fn a_coverage_command_that_fails_stops_nothing() {
    let world = World::new();
    measure_coverage_with(&world, "echo error: no llvm-tools >&2; exit 3");
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Start"]);
    world.ok(&["add", "More"]);
    world.ok(&["run"]);
    let status = world.ok(&["status"]);
    assert!(status.contains("The queue is empty."), "{status}");
    let stats = world.ok(&["stats"]);
    assert!(stats.contains("Delivered              2"), "{stats}");
    assert!(
        stats.contains("Line coverage          N/A, the newest measurement failed")
            && stats
                .contains("Why it failed          `echo error: no llvm-tools >&2; exit 3` ended"),
        "{stats}"
    );
    assert!(
        status.contains("The last coverage measurement did not work: `echo error: no llvm-tools"),
        "{status}"
    );
    // It is not tried again after every task.
    let db = rusqlite::Connection::open(world.path("mk4/projects/toy/project.db")).unwrap();
    let failed: Vec<String> = db
        .prepare("SELECT sentence FROM steps WHERE step = 'coverage' AND state = 'failed'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        failed,
        ["`echo error: no llvm-tools >&2; exit 3` ended with exit code 3: error: no llvm-tools"]
    );
}

#[test]
fn a_failed_command_tells_its_last_words_when_none_of_them_says_error() {
    let world = World::new();
    // Words and complaints in turn, so that lines arriving in another order would show.
    measure_coverage_with(
        &world,
        "for i in $(seq 200); do echo out $i; echo complaint $i >&2; done; no-such-tool; status=$?; echo; exit $status",
    );
    // A command of several lines that writes nothing has no words to tell.
    world.project_setting("cleanup: null", "cleanup: \"true\\nexit 4\"");
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    let status = world.ok(&["status"]);
    assert!(
        status.contains("ended with exit code 127: sh: ")
            && status.contains("no-such-tool: command not found"),
        "{status}"
    );
    assert!(
        status.contains("`true\nexit 4` ended with exit code 4."),
        "{status}"
    );
    let db = rusqlite::Connection::open(world.path("mk4/projects/toy/project.db")).unwrap();
    let folder: String = db
        .query_row("SELECT dir FROM steps WHERE step = 'coverage'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let log = std::fs::read_to_string(
        world
            .path("mk4/projects/toy/artifacts")
            .join(folder)
            .join("log.txt"),
    )
    .unwrap();
    let written: Vec<String> = (1..=200)
        .flat_map(|i| [format!("out {i}"), format!("complaint {i}")])
        .collect();
    assert!(log.contains(&written.join("\n")), "{log}");
}

#[test]
fn three_repairs_are_the_limit_and_failing_checks_do_not_count() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    for n in 1..=4 {
        let found = problem(&format!("Problem {n}"));
        world.fake(
            &format!("review.{n}.json"),
            &format!(r#"{{"blockers":[{found}]}}"#),
        );
    }
    // The first repair breaks a check, which is fixed on the side.
    world.fake("work.2.sh", "rm ok");
    world.fake("work.3.sh", "touch ok; echo 1 > fixed");
    world.fake(
        "final.1.json",
        r#"{"action":"accept","sentence":"What is left is small.","summary":"It works."}"#,
    );
    world.ok(&["add", "Good enough"]);
    world.ok(&["run"]);
    assert!(world.prompt("work.2").contains("repair 1 of 3"));
    assert!(world.prompt("work.3").contains("fix 1 of 5"));
    assert!(world.prompt("work.4").contains("repair 2 of 3"));
    assert!(world.prompt("work.5").contains("repair 3 of 3"));
    assert_eq!(world.prompt("work.6"), "", "a fourth repair");
    assert_blocker_rule(&world.prompt("final.1"), "final.1");
    // Implementation, repairs and fixes all keep to what the task asks.
    for turn in ["work.1", "work.2", "work.3"] {
        assert_scope_rule(&world.prompt(turn), turn);
    }
    assert!(world.ok(&["show", "1"]).contains("done"));
    assert!(world.published("fixed").is_some());
}

/// A full check that notes the files of each of its runs beside the project.
const NOTED: &str = "git rev-parse 'HEAD^{tree}' >> ../fake/full-runs";

/// The files of each run of the noted full check, oldest first.
fn full_runs(world: &World) -> Vec<String> {
    let noted = std::fs::read_to_string(world.path("fake/full-runs")).unwrap();
    noted.lines().map(str::to_owned).collect()
}

#[test]
fn a_repair_goes_to_review_after_the_short_check_if_the_project_has_one() {
    // The last two: the project has none, and the workflow leaves it out for a task of this size.
    for (workflow, focused, scoped, short) in [
        ("end-to-end", "test -f ok", false, true),
        // Like a formatter: it changes a file each time, and still covers the repair.
        ("reviewed", "test -f ok && echo x >> formatted", false, true),
        ("end-to-end", "", false, false),
        ("end-to-end", "test -f ok", true, false),
    ] {
        let world = World::with_exact_checks("test -f ok", NOTED);
        let setting = match focused {
            "" => "focused: null".into(),
            command => format!("focused: '{command}'"),
        };
        world.project_setting(r#"focused: "test -f ok""#, &setting);
        if scoped {
            let text = world.ok(&["files", "show", "workflows/end-to-end.yaml"]);
            let step = "    check: focused\n";
            let only = format!("{step}    only: [L, XL]\n");
            std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
            let file = world.path("mk4/workflows/end-to-end.yaml");
            std::fs::write(file, text.replace(step, &only)).unwrap();
        }
        world.fake("work.1.sh", "touch ok");
        let found = problem("Crashes on start");
        world.fake("review.1.json", &format!(r#"{{"blockers":[{found}]}}"#));
        // The repair breaks the short check, and its fix goes the same short way.
        world.fake("work.2.sh", if short { "rm ok" } else { "touch repaired" });
        world.fake("work.3.sh", "touch ok repaired");
        world.fake(
            "review.2.sh",
            "cp ../fake/full-runs ../fake/before-second-review",
        );
        world.ok(&["add", "Start", "--workflow", workflow]);
        world.ok(&["run"]);

        let shown = world.ok(&["show", "1"]);
        assert!(shown.contains("done"), "{shown}");
        let before = std::fs::read_to_string(world.path("fake/before-second-review")).unwrap();
        let runs = full_runs(&world);
        // The starting code and the first implementation, and then the repaired result.
        assert_eq!(runs.len(), 3, "{runs:?}\n{shown}");
        assert_eq!(before.lines().count(), if short { 2 } else { 3 }, "{shown}");
        let delivered = world.git("origin.git", &["rev-parse", "main^{tree}"]);
        assert_eq!(runs.last(), Some(&delivered), "{shown}");
        // Nobody takes the run on the files before the repair for one on these.
        let second = world.prompt("review.2");
        let full = second.lines().find(|line| line.starts_with("- full: "));
        let expected = if short {
            "- full: skipped. Not run yet: it runs before delivery."
        } else {
            "- full: passed. "
        };
        assert_eq!(
            full.map(str::trim_end),
            Some(expected.trim_end()),
            "{second}"
        );
    }
}

#[test]
fn a_full_check_that_fails_after_the_review_goes_back_to_the_developer() {
    let world = World::with_checks("test -f ok", "test ! -f bad");
    world.fake("work.1.sh", "touch ok");
    let found = problem("Crashes on start");
    world.fake("review.1.json", &format!(r#"{{"blockers":[{found}]}}"#));
    world.fake("work.2.sh", "touch bad");
    // Nothing was delivered when the developer hears of it.
    world.fake(
        "work.3.sh",
        "test -z \"$(git ls-tree origin/main ok bad)\"; rm bad",
    );
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    let fix = world.prompt("work.3");
    assert!(
        fix.contains("fix 1 of 5") && fix.contains("The check `{ test ! -f bad; }"),
        "{fix}"
    );
    // The reviewer of the fix is not shown the failure of files that no longer exist.
    let after = world.prompt("review.3");
    assert!(
        after.contains("- check: passed") && !after.contains("merged: failed"),
        "{after}"
    );
    assert!(world.ok(&["show", "1"]).contains("done"));
    assert!(world.published("ok").is_some() && world.published("bad").is_none());
}

#[test]
fn files_that_the_full_check_did_not_pass_on_are_not_delivered() {
    // Like a lock file, the check writes one after the version, also when it was already checked.
    let full = format!("{NOTED}; test ! -f VERSION || cp VERSION lock");
    let world = World::with_exact_checks("true", &full);
    for file in ["VERSION", "lock"] {
        std::fs::write(world.path("other").join(file), "1.1.0\n").unwrap();
    }
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "Release"]);
    world.git("other", &["push", "-q"]);
    world.fake("work.1.sh", "touch ok");
    // The last full check before delivery is the one that rewrites the lock file.
    world.fake("version.1.sh", "echo 1.1.1 > VERSION");
    world.ok(&["add", "Fix a bug"]);
    world.ok(&["run"]);
    let fix = world.prompt("work.2");
    assert!(
        fix.contains("has not passed on exactly the files to deliver") && fix.contains("M lock"),
        "{fix}"
    );
    let delivered = world.git("origin.git", &["rev-parse", "main^{tree}"]);
    assert_eq!(full_runs(&world).last(), Some(&delivered));
    assert_eq!(world.published("lock").as_deref(), Some("1.1.1\n"));
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn what_a_commit_hook_changes_is_checked_before_it_is_published() {
    for delivery in ["push", "local"] {
        let world = World::with_exact_checks("true", NOTED);
        world.project_setting("deliver: push", &format!("deliver: {delivery}"));
        // Like a formatter that stages what it changed.
        let hook = world.path("toy/.git/hooks/pre-commit");
        std::fs::write(
            &hook,
            "#!/bin/sh\nif grep -qx hi greeting; then echo 'hi!' > greeting; git add greeting; fi\n",
        )
        .unwrap();
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&hook, executable).unwrap();
        world.fake("work.1.sh", "echo hi > greeting");
        world.ok(&["add", "Greet"]);
        world.ok(&["run"]);
        let fix = world.prompt("work.2");
        assert!(
            fix.contains("has not passed on exactly the files to deliver")
                && fix.contains("M  greeting"),
            "{delivery}: {fix}"
        );
        let repository = if delivery == "push" {
            "origin.git"
        } else {
            "toy"
        };
        let delivered = world.git(repository, &["rev-parse", "main^{tree}"]);
        assert_eq!(full_runs(&world).last(), Some(&delivered), "{delivery}");
        assert_eq!(world.git(repository, &["show", "main:greeting"]), "hi!");
        assert!(world.ok(&["show", "1"]).contains("done"), "{delivery}");
    }
}

#[test]
fn a_commit_hook_that_leaves_edits_out_of_the_commit_sends_work_back_for_checking() {
    let world = World::with_exact_checks("true", NOTED);
    let hook = world.path("toy/.git/hooks/pre-commit");
    std::fs::write(
        &hook,
        "#!/bin/sh\nif grep -qx hi greeting; then echo 'hi!' > greeting; fi\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    world.fake("work.1.sh", "echo hi > greeting");
    world.fake(
        "work.2.sh",
        "test -z \"$(git ls-tree origin/main greeting)\"; grep -qx 'hi!' greeting",
    );
    world.ok(&["add", "Greet"]);
    world.ok(&["run"]);
    let fix = world.prompt("work.2");
    assert!(
        fix.contains("A commit hook left changes out of the commit") && fix.contains("M greeting"),
        "{fix}"
    );
    assert_eq!(world.published("greeting").as_deref(), Some("hi!\n"));
    let delivered = world.git("origin.git", &["rev-parse", "main^{tree}"]);
    assert_eq!(full_runs(&world).last(), Some(&delivered));
    assert!(world.ok(&["show", "1"]).contains("done"));
    assert_eq!(world.git("toy", &["status", "--porcelain"]), "");
    assert_eq!(world.git("toy", &["branch", "--show-current"]), "main");
}

#[test]
fn a_full_check_that_rewrites_a_file_does_not_pass_the_files_it_was_given() {
    // It refreshes the lock file and then tests what it wrote.
    let world = World::with_exact_checks("true", &format!("echo new > lock; {NOTED}"));
    std::fs::write(world.path("other/lock"), "old\n").unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "Lock"]);
    world.git("other", &["push", "-q"]);
    // The old file is put back twice: before the first full check of the work, and after it.
    world.fake("work.1.sh", "touch ok; echo old > lock");
    world.fake("version.1.sh", "echo old > lock");
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    assert_eq!(world.published("lock").as_deref(), Some("new\n"));
    let delivered = world.git("origin.git", &["rev-parse", "main^{tree}"]);
    assert_eq!(full_runs(&world).last(), Some(&delivered));
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn a_pass_recorded_before_the_upgrade_is_checked_again() {
    // It refreshes the lock file and then tests what it wrote.
    let world = World::with_exact_checks("true", &format!("{NOTED}; echo new > lock"));
    std::fs::write(world.path("other/lock"), "old\n").unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "Lock"]);
    world.git("other", &["push", "-q"]);
    // The first full check of the work gets the old lock file, and the task then waits.
    world.fake("work.1.sh", "touch ok; echo old > lock");
    let found = problem("Crashes on start");
    world.fake("review.1.json", &format!(r#"{{"blockers":[{found}]}}"#));
    world.fake(
        "work.2.json",
        r#"{"result":"blocked","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    let tested = full_runs(&world)[1].clone();
    // The database as 0.6.0 left it: that run passed the tree it was given, and no more.
    let db = rusqlite::Connection::open(world.path("mk4/projects/toy/project.db")).unwrap();
    db.execute("ALTER TABLE steps DROP COLUMN verified_tree", [])
        .unwrap();
    drop(db);
    // The repair puts the old lock file back, so the files are those of the old pass.
    world.fake("work.3.sh", "echo old > lock");
    world.ok(&["retry", "1"]);
    world.ok(&["run"]);
    let runs = full_runs(&world);
    assert_eq!(runs.get(2), Some(&tested), "not run again: {runs:?}");
    assert_eq!(world.published("lock").as_deref(), Some("new\n"));
    let delivered = world.git("origin.git", &["rev-parse", "main^{tree}"]);
    assert_eq!(runs.last(), Some(&delivered), "{runs:?}");
    // What has passed since the upgrade is not run again.
    world.ok(&["add", "Nothing to change"]);
    world.ok(&["run"]);
    assert_eq!(full_runs(&world), runs);
    let shown = world.ok(&["show", "2"]);
    for step in [" start ", " full ", " merged "] {
        let line = shown.lines().find(|line| line.contains(step)).unwrap();
        assert!(
            line.contains("Passed before on exactly these files."),
            "{shown}"
        );
    }
}

#[test]
fn a_project_with_only_a_short_check_delivers_once_it_has_a_full_one() {
    let world = World::with_exact_checks("true", NOTED);
    let settings = world.path("mk4/projects/toy/project.yaml");
    std::fs::copy(&settings, world.path("fake/project.yaml")).unwrap();
    let full = format!("full: {}", serde_json::to_string(NOTED).unwrap());
    world.project_setting(&full, "full: null");
    world.fake("work.1.sh", "touch ok");
    // While the next task is built, the owner sets the check and tries the first one again.
    let mk4 = env!("CARGO_BIN_EXE_ktask-mk4");
    world.fake(
        "work.2.sh",
        &format!(
            "test -z \"$(git ls-tree origin/main ok)\"
             {mk4} show 1 > ../fake/held
             cp ../fake/project.yaml ../mk4/projects/toy/project.yaml
             {mk4} retry 1
             echo two > two"
        ),
    );
    world.ok(&["add", "One"]);
    world.ok(&["add", "Two"]);
    world.ok(&["run"]);
    let held = std::fs::read_to_string(world.path("fake/held")).unwrap();
    assert!(
        held.contains("blocked") && held.contains("Set full under checks in project.yaml"),
        "{held}"
    );
    // The same runner took it up again, and nobody had to repair anything.
    assert!(world.published("ok").is_some() && world.published("two").is_some());
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("done") && !shown.contains(" fix "),
        "{shown}"
    );
    let delivered = world.git("origin.git", &["rev-parse", "main^{tree}"]);
    assert_eq!(full_runs(&world).last(), Some(&delivered));

    // A project without any check has nothing to wait for.
    world.project_setting(r#"focused: "true""#, "focused: null");
    world.project_setting(&full, "full: null");
    world.fake("work.3.sh", "echo three > three");
    world.ok(&["add", "Three"]);
    world.ok(&["run"]);
    assert!(world.published("three").is_some());
}

#[test]
fn a_check_that_fails_after_the_last_call_is_still_fixed() {
    // Newer work on the base branch breaks the check after the Lead has accepted.
    let world = World::with_checks("test -f ok", "test ! -f other || test -f both");
    world.fake("work.1.sh", "touch ok");
    for n in 1..=4 {
        let found = problem(&format!("Problem {n}"));
        world.fake(
            &format!("review.{n}.json"),
            &format!(r#"{{"blockers":[{found}]}}"#),
        );
    }
    world.fake(
        "final.1.sh",
        "cd ../other && git pull -q && touch other && git add . && git commit -qm Other && git push -q",
    );
    world.fake(
        "final.1.json",
        r#"{"action":"accept","summary":"It works."}"#,
    );
    world.fake("work.5.sh", "touch both");
    world.ok(&["add", "Late trouble"]);
    world.ok(&["run"]);
    assert!(world.prompt("work.5").contains("fix 1 of 5"));
    assert!(world.ok(&["show", "1"]).contains("done"));
    assert!(world.published("both").is_some());
}

#[test]
fn a_settled_problem_does_not_come_back_when_newer_work_breaks_the_check() {
    let world = World::with_checks("test -f ok", "test ! -f other || test -f both");
    world.fake("work.1.sh", "touch ok");
    let found = problem("Crashes on start");
    world.fake("review.1.json", &format!(r#"{{"blockers":[{found}]}}"#));
    world.fake("work.2.sh", "touch repaired");
    world.fake(
        "review.2.sh",
        "cd ../other && git pull -q && touch other && git add . && git commit -qm Other && git push -q",
    );
    world.fake("work.3.sh", "touch both");
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    assert!(world.prompt("review.2").contains("### Crashes on start"));
    assert!(world.prompt("work.3").contains("fix 1 of 5"));
    let third = world.prompt("review.3");
    assert!(
        third.contains("Judge that change") && !third.contains("### Crashes on start"),
        "{third}"
    );
    assert!(world.published("both").is_some());
}

#[test]
fn the_lead_remembers_across_tasks_and_the_owner_can_edit_it() {
    let world = World::reviewed();
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "report.1.json",
        r#"{"memory_add":[{"section":"Decisions","text":"Dates are ISO."}]}"#,
    );
    world.fake("work.2.sh", "echo 2 > two");
    world.ok(&["add", "One"]);
    world.ok(&["add", "Two", "--complexity", "L"]);
    world.ok(&["run"]);
    let second = world.prompt("design.1");
    assert!(second.contains("- [M1] Dates are ISO."), "{second}");
    assert!(
        second.starts_with("session=report-session-1\n"),
        "the Lead goes on in one session"
    );
    assert!(second.contains("- #1 One: "), "{second}");
    assert!(world.prompt("work.2").contains("Dates are ISO."));
    assert!(
        world
            .ok(&["files", "show", "memory.md"])
            .contains("- [M1] Dates are ISO.")
    );
}

#[test]
fn a_developer_asks_the_lead_in_the_middle_of_its_work() {
    let world = World::new();
    let ask = format!(
        "{} ask 'Which format?' > answer.txt; touch ok",
        env!("CARGO_BIN_EXE_ktask-mk4")
    );
    world.fake("work.1.sh", &ask);
    world.ok(&["add", "Export"]);
    world.ok(&["run"]);
    assert_eq!(
        world.published("answer.txt").as_deref(),
        Some("Do it the simple way.\n")
    );
    let talk = world.ok(&["discussion", "1"]);
    assert!(
        talk.contains("Which format?") && talk.contains("Do it the simple way."),
        "{talk}"
    );
}

/// The operator looks almost at once, so that nobody waits for minutes.
fn with_quick_operator(world: &World) {
    world.setting("stuck_after_minutes: 5", "stuck_after_minutes: 0.01");
}

const STOP: &str = r#"{"action":"stop","sentence":"It waits for a server that never answers."}"#;

#[test]
fn a_stuck_command_is_stopped_and_the_developer_reads_why_and_goes_on() {
    let world = World::new();
    with_quick_operator(&world);
    world.fake("work.1.command.1", "echo begun; sleep infinity; echo never");
    world.fake("work.1.command.2", "touch ok; echo second");
    world.fake("operator.1.json", STOP);
    world.ok(&["add", "Wait for nothing"]);
    world.ok(&["run"]);
    let asked = world.prompt("operator.1");
    assert!(asked.contains("echo begun; sleep infinity"), "{asked}");
    assert!(asked.contains("- sleep (pid "), "{asked}");
    let output = world.output("work.1", 1);
    assert!(
        output.starts_with("begun\n")
            && output.contains("It waits for a server that never answers.")
            && !output.contains("never\n"),
        "{output}"
    );
    assert_eq!(
        world.output("work.1", 2),
        "second\n",
        "the same turn goes on"
    );
    assert_eq!(world.prompt("work.2") + &world.prompt("answer.1"), "");
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("done") && shown.contains("It waits for a server that never answers."),
        "{shown}"
    );
}

#[test]
fn a_quiet_command_with_a_good_reason_runs_to_its_end() {
    let world = World::new();
    with_quick_operator(&world);
    let gate = world.path("fake/gate");
    let gate = gate.display();
    world.fake(
        "work.1.command.1",
        &format!("mkfifo {gate}; cat {gate}; touch ok"),
    );
    // It ends only after the operator has looked and let it run.
    world.fake("operator.1.sh", &format!("echo arrived > {gate}"));
    world.ok(&["add", "Wait for a download"]);
    world.ok(&["run"]);
    assert_eq!(world.output("work.1", 1), "arrived\n");
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn the_lead_is_asked_when_commands_get_stuck_again() {
    let world = World::new();
    with_quick_operator(&world);
    for m in 1..=2 {
        world.fake(&format!("work.1.command.{m}"), "touch ok; sleep infinity");
        world.fake(&format!("operator.{m}.json"), STOP);
    }
    world.fake(
        "answer.1.json",
        r#"{"answer":"Replace the server by a fake."}"#,
    );
    world.ok(&["add", "Wait twice"]);
    world.ok(&["run"]);
    assert!(!world.output("work.1", 1).contains("the Lead"));
    let output = world.output("work.1", 2);
    assert!(output.contains("Replace the server by a fake."), "{output}");
    let question = world.prompt("answer.1");
    assert!(question.contains("- It waits for a server"), "{question}");
    assert_eq!(world.prompt("answer.2"), "");
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn a_stuck_check_fails_with_the_reason_and_is_repaired() {
    let world = World::with_checks("test -f ok || sleep infinity", "test -f ok");
    with_quick_operator(&world);
    world.fake("operator.1.json", STOP);
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Check for ever"]);
    world.ok(&["run"]);
    let repair = world.prompt("work.2");
    assert!(
        repair.contains("It waits for a server that never answers."),
        "{repair}"
    );
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn work_goes_on_when_the_operator_fails() {
    let world = World::new();
    with_quick_operator(&world);
    world.fake("work.1.command.1", "touch ok; sleep infinity");
    world.fake("operator.1.sh", "exit 1");
    world.fake("operator.2.json", STOP);
    world.ok(&["add", "Nobody looks"]);
    world.ok(&["run"]);
    assert!(world.output("work.1", 1).contains("never answers."));
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn many_faults_in_delivered_work_put_a_bug_hunt_into_incoming_once() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    for n in 1..=11 {
        world.fake(
            &format!("report.{n}.json"),
            &format!(
                r#"{{"follow_ups":[{{"title":"Fault {n}","why":"It breaks.","who":"Everyone.","if_skipped":"It stays broken.","advice":"Do it.","technical":"src","complexity":"S","caused_by_task":true}}],
                "edge_cases":[{{"title":"Rare {n}","why":"It breaks.","who":"Someone who edits by hand.","if_skipped":"It stays broken.","advice":"Do it.","technical":"src","complexity":"S","caused_by_task":true}}]}}"#
            ),
        );
        world.fake(&format!("work.{}.sh", n + 1), &format!("echo {n} > file"));
        world.ok(&["add", &format!("Feature {n}")]);
    }
    world.ok(&["run"]);
    let stats = world.ok(&["stats"]);
    assert!(
        stats.starts_with(
            "Time for a bug hunt: the last 10 tasks left 10 faults in their results, and 11 known faults are without a fix.\n"
        ),
        "{stats}"
    );
    // Rare cases are not counted. Suggested after the tenth delivery, with the reason, and not
    // again after the eleventh.
    let status = world.ok(&["status"]);
    assert!(status.contains("23 in Incoming"), "{status}");
    let hunt = world.ok(&["show", "32"]);
    for part in [
        "incoming",
        "Find and fix the faults that users meet most",
        "Time for a bug hunt: the last 10 tasks left 10 faults",
    ] {
        assert!(hunt.contains(part), "{part} is missing: {hunt}");
    }
    // It waits for the owner: the Lead is not even asked about it.
    assert!(!world.prompt("groom.1").contains("Find and fix"));
}

/// A delivered task that leaves 2 MB of build results, a small report and a key file behind.
const LEAVES_A_BUILD: &str = "touch ok; printf 'build/\\nkeys\\n' > .gitignore; mkdir -p build/cache build/out
    head -c 2000000 /dev/urandom > build/cache/big; head -c 300000 /dev/urandom > build/out/report; echo secret > keys";

#[test]
fn the_operator_removes_what_a_delivered_task_left_behind() {
    let world = World::new();
    world.setting("tidy_above_mb: 100", "tidy_above_mb: 1");
    // The highest limit: the operator is told it, and no disk is above it.
    world.project_setting("disk_limit_percent: 0", "disk_limit_percent: 100");
    world.fake("work.1.sh", LEAVES_A_BUILD);
    world.fake(
        "tidy.1.json",
        r#"{"sentence":"The build cache goes, as the next build brings it back.","remove":[
        {"path":"build/cache","reason":"A cache."},
        {"path":"README.md","reason":"Not needed."},
        {"path":"../other","reason":"Old."}]}"#,
    );
    world.fake("work.2.sh", "echo 2 > two");
    world.ok(&["add", "Build"]);
    world.ok(&["add", "Again"]);
    world.ok(&["run"]);
    let asked = world.prompt("tidy.1");
    for part in [
        "Task #1 is delivered",
        "- build/ (2.",
        "  - build/cache (1.9 MB)",
        "- keys (",
        "% full, ",
        " free of ",
        "No new task starts while it is more than 100% full.",
        "- #2 Again",
    ] {
        assert!(asked.contains(part), "{part} is missing: {asked}");
    }
    assert!(
        !asked.contains("build/out") && !asked.contains("README"),
        "{asked}"
    );
    // Only what was shown can go, and nothing that Git keeps.
    let left = |name: &str| world.path("toy").join(name).exists();
    assert!(!left("build/cache"));
    assert!(left("build/out/report") && left("keys") && left("README.md"));
    assert!(world.path("other/README.md").exists());
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("done") && shown.contains("brings it back. Freed 1.9 MB."),
        "{shown}"
    );
    // What is left is not worth a question, and no branch of a delivered task stays.
    assert_eq!(world.prompt("tidy.2"), "");
    assert!(world.ok(&["show", "2"]).contains("Nothing to tidy up: "));
    let branches = world.git("toy", &["branch", "--list", "ktask-mk4/*"]);
    assert_eq!(branches, "", "{branches}");
}

#[test]
fn a_task_is_delivered_even_when_the_operator_cannot_tidy_up() {
    let world = World::new();
    world.setting("tidy_above_mb: 100", "tidy_above_mb: 1");
    world.fake("work.1.sh", LEAVES_A_BUILD);
    world.fake("tidy.1.sh", "exit 1");
    world.ok(&["add", "Build"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    let failed = |line: &str| line.contains(" tidy ") && line.contains(" error ");
    assert!(
        shown.contains("done") && shown.lines().any(failed),
        "{shown}"
    );
    assert!(world.path("toy/build/cache/big").exists());
    assert!(world.published("ok").is_some());
}

#[test]
fn a_question_for_the_owner_blocks_one_task_and_the_queue_goes_on() {
    let world = World::reviewed();
    world.fake(
        "design.1.json",
        r#"{"owner_question":"Delete old files too?"}"#,
    );
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "reply.1.json",
        r#"{"reply":"Then I keep them.","unblock":true}"#,
    );
    world.ok(&["add", "Clean up", "--complexity", "L"]);
    world.ok(&["add", "Independent"]);
    world.ok(&["run"]);
    let status = world.ok(&["status"]);
    assert!(
        status.contains("#1    blocked") && !status.contains("#2"),
        "{status}"
    );
    world.ok(&["discussion", "1"]);
    // The Lead replies in a process of its own; this one holds the same lock.
    world.ok(&["say", "--task", "1", "No, keep them."]);
    world.ok(&["__reply"]);
    world.ok(&["run"]);
    assert!(world.prompt("work.2").contains("No, keep them."));
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn the_owners_words_reach_a_working_developer() {
    let world = World::new();
    world.fake(
        "reply.1.json",
        r#"{"tell_developer":true,"note":"Change the colour first."}"#,
    );
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Paint"]);
    world.fake("work.1.sh", "touch started; sleep 600");
    world.ok(&["run", "--detach"]);
    world.began("work.1");
    world.ok(&["say", "--task", "1", "Make it blue."]);
    world.began("work.2");
    let told = world.prompt("work.2");
    assert!(
        told.contains("Make it blue.") && told.contains("Change the colour first."),
        "{told}"
    );
    assert!(told.starts_with("session=work-session-1\n"));
    finish(&world);
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn what_the_lead_tells_the_developer_reaches_a_task_that_was_blocked() {
    let world = World::reviewed();
    world.fake(
        "design.1.json",
        r#"{"owner_question":"Delete old files too?"}"#,
    );
    world.fake(
        "reply.1.json",
        r#"{"reply":"Then I keep them.","unblock":true,"tell_developer":true,"note":"Remove the --purge option."}"#,
    );
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Clean up", "--complexity", "L"]);
    world.ok(&["run"]);
    world.ok(&["say", "--task", "1", "No, keep them."]);
    world.until(&["discussion", "1"], "Then I keep them.");
    replied(&world);
    // As a version before 0.29.8 left it: the Lead's words only behind the owner's.
    world
        .db()
        .execute_batch(
            "UPDATE notes SET body = substr(body, 1, instr(body, '[lead') - 1)
               || '[lead]' || char(10) || 'Remove the --purge option.';
             ALTER TABLE notes DROP COLUMN lead",
        )
        .unwrap();
    world.ok(&["run"]);
    let told = world.prompt("work.1");
    assert!(
        told.contains("Remove the --purge option.") && told.contains("No, keep them."),
        "{told}"
    );
    assert_eq!(told.matches("No, keep them.").count(), 1, "{told}");
    // It is part of the task from then on, also for the turn that fixes the check.
    let fixes = world.prompt("work.2");
    assert!(
        fixes.contains("does not pass yet") && fixes.contains("Remove the --purge option."),
        "{fixes}"
    );
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn work_the_owner_asks_for_in_discussion_is_queued_as_theirs() {
    let world = World::new();
    world.ok(&["add", "Paint"]);
    world.ok(&["add", "Sing", "--incoming"]);
    world.fake(
        "reply.1.json",
        r#"{"reply":"I add it.","tasks":[
            {"title":"Links show\nwhether they work","goal":"A broken link looks different.","complexity":"S","project":null},
            {"title":"Old links go","goal":"","complexity":"L","project":"toy"}]}"#,
    );
    world.fake("reply.2.json", r#"{"reply":"That is #2, in Incoming."}"#);
    world.ok(&["say", "Show whether a link works, and remove old ones."]);
    let said = world.until(&["discussion"], "I add it.");
    assert!(
        said.contains("Added to the queue: #3 Links show whether they work")
            && said.contains("Added to the queue: #4 Old links go"),
        "{said}"
    );
    replied(&world);
    let status = world.ok(&["status"]);
    let places: Vec<_> = ["#1 ", "#3 ", "#4 "].map(|id| status.find(id)).into();
    assert!(places.is_sorted() && places[0].is_some(), "{status}");
    assert!(status.contains("1 in Incoming"), "{status}");
    let shown = world.ok(&["show", "3"]);
    assert!(shown.contains("A broken link looks different."), "{shown}");
    let owners: i64 = world
        .db()
        .query_row(
            "SELECT count(*) FROM tasks WHERE id > 2 AND source='owner' AND state='ready'
               AND generation=0 AND owner_decision IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(owners, 2);
    // The Lead sees what waits, so that it does not add that again.
    let asked = world.prompt("reply.1");
    assert!(
        asked.contains("- #1 Paint") && asked.contains("- #2 Sing"),
        "{asked}"
    );
    assert!(!asked.contains("other projects"), "{asked}");
    world.ok(&["say", "And let it sing."]);
    let said = world.until(&["discussion"], "That is #2, in Incoming.");
    assert_eq!(said.matches("Added to the queue").count(), 2, "{said}");
    // The number is all the owner needs to change their mind.
    world.ok(&["cancel", "4"]);
    world.fake("work.1.sh", "touch ok");
    world.fake("work.2.sh", "touch ok2");
    world.ok(&["run"]);
    assert!(world.ok(&["show", "3"]).contains("done"));
}

#[test]
fn work_for_another_project_is_queued_there() {
    let world = World::new();
    world.ok(&["init", "../other"]);
    world.ok(&["-p", "other", "add", "Dance", "--incoming"]);
    world.fake(
        "reply.1.json",
        r#"{"reply":"I add them.","tasks":[
            {"title":"The menu stays open","goal":"No crash.","complexity":"M","project":"other"},
            {"title":"Lost","goal":"","complexity":"M","project":"nowhere"}]}"#,
    );
    world.ok(&["say", "Read the report about other and add what it takes."]);
    let said = world.until(&["discussion"], "I add them.");
    assert!(
        said.contains("Added to the queue of other: #2 The menu stays open")
            && said.contains("Not added to nowhere: Lost. There is no project named nowhere."),
        "{said}"
    );
    replied(&world);
    assert!(world.ok(&["status"]).contains("The queue is empty."));
    let there = world.ok(&["-p", "other", "show", "2"]);
    assert!(
        there.contains("The menu stays open") && there.contains("No crash."),
        "{there}"
    );
    // The Lead can look up what is open there.
    let asked = world.prompt("reply.1");
    let other = format!("- other: {}", world.path("other").display());
    assert!(asked.contains(&other), "{asked}");
    let list = world.path("mk4/projects/toy/other-projects.md");
    assert!(asked.contains(list.to_str().unwrap()), "{asked}");
    let list = std::fs::read_to_string(list).unwrap();
    assert_eq!(list, "- other, Incoming: #1 Dance\n");
}

#[test]
fn an_item_in_incoming_that_the_owner_asks_for_goes_to_the_queue_with_what_they_said() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake("report.1.json", &suggestions(&["Sing", "Dance"]));
    world.ok(&["add", "Paint"]);
    world.ok(&["run"]);
    world.ok(&["add", "Rest"]);
    world.fake(
        "reply.1.json",
        r#"{"reply":"I start it.","start":[
            {"id":2,"project":null,"condition":"The owner asked in Discussion: only at night."}]}"#,
    );
    world.ok(&["say", "Yes, do #2, but only at night."]);
    let said = world.until(&["discussion"], "I start it.");
    assert!(
        said.contains("Moved from Incoming to the queue: #2 Sing"),
        "{said}"
    );
    replied(&world);
    let status = world.ok(&["status"]);
    assert!(status.find("#4 ") < status.find("#2 "), "{status}");
    // Only what the owner asked for starts.
    assert!(status.contains("1 in Incoming"), "{status}");
    let shown = world.ok(&["show", "2"]);
    assert!(
        shown.contains("The owner asked for it in Discussion.") && shown.contains("only at night."),
        "{shown}"
    );

    world.fake("work.2.sh", "touch ok2");
    world.fake("work.3.sh", "touch ok3");
    world.ok(&["run"]);
    let told = world.prompt("work.3");
    assert!(
        told.contains("Sing") && told.contains("only at night."),
        "{told}"
    );
    // The suggestion counts as taken up by the owner, so the Lead learns from it.
    let learned = world.prompt("learn.1");
    assert!(
        learned.contains("#2 Sing") && !learned.contains("#3 Dance"),
        "{learned}"
    );
}

#[test]
fn asking_for_an_item_that_needs_another_one_says_what_it_waits_for() {
    let world = World::new();
    for title in ["Sing", "Dance", "Bow"] {
        world.ok(&["add", title, "--incoming"]);
    }
    let editor = world.path("bin/editor");
    for (id, need) in [("2", "#1"), ("3", "#2")] {
        std::fs::write(
            &editor,
            format!("#!/bin/sh\nprintf '# Needs\\n{need}\\n' > \"$1\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        world.ok(&["edit", id]);
    }
    world.fake(
        "reply.1.json",
        r#"{"reply":"I start it. Start the others too?","start":[
            {"id":3,"project":null,"condition":null}]}"#,
    );
    world.ok(&["say", "Do #3."]);
    let said = world.until(&["discussion"], "Start the others too?");
    // What it needs, and what that needs in turn. The screen may break the line anywhere.
    let line = "Moved from Incoming to the queue: #3 Bow. It waits for #2 Dance (in Incoming, \
                not approved yet) and #1 Sing (in Incoming, not approved yet).";
    assert!(flat(&said).contains(line), "{said}");
    replied(&world);
    // The Lead saw what each item needs before it answered.
    let asked = world.prompt("reply.1");
    assert!(
        asked.contains("- #2 Dance (needs #1)") && asked.contains("- #3 Bow (needs #2)"),
        "{asked}"
    );
    world.fake("groom.1.json", r#"{"items":[]}"#);
    world.ok(&["run"]);
    let status = world.ok(&["status"]);
    let why = "Nothing can run. #3 is ready. The owner asked for it in Discussion. It waits \
               for #2 Dance (in Incoming, not approved yet) and #1 Sing (in Incoming, not \
               approved yet).";
    assert!(status.contains(why), "{status}");
    assert!(world.ok(&["show", "3"]).contains("It waits for #2 Dance"));

    // Asked for in one reply, the needed items are told as they are after it.
    world.fake(
        "reply.2.json",
        r#"{"reply":"All of them.","start":[
            {"id":3,"project":null,"condition":null},
            {"id":2,"project":null,"condition":null},
            {"id":1,"project":null,"condition":null}]}"#,
    );
    world.ok(&["say", "Yes, the others too."]);
    let said = flat(&world.until(&["discussion"], "All of them."));
    for line in [
        "Not started: #3 Bow is already in the queue. Nothing was changed on it. It waits for \
         #2 Dance (in the queue) and #1 Sing (in the queue).",
        "Moved from Incoming to the queue: #2 Dance. It waits for #1 Sing (in the queue).",
        "Moved from Incoming to the queue: #1 Sing",
    ] {
        assert!(said.contains(line), "{said}");
    }
    replied(&world);
    let status = world.ok(&["status"]);
    assert!(status.contains("Ready. Run starts #1."), "{status}");
}

#[test]
fn a_needed_task_that_has_begun_is_told_as_it_stands() {
    let world = World::new();
    world.ok(&["add", "Sing", "--incoming"]);
    world.ok(&["add", "Dance", "--incoming"]);
    let editor = world.path("bin/editor");
    std::fs::write(&editor, "#!/bin/sh\nprintf '# Needs\\n#1\\n' > \"$1\"\n").unwrap();
    std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    world.ok(&["edit", "2"]);
    world.ok(&["promote", "1"]);
    let start = r#"{"reply":"I start it.","start":[{"id":2,"project":null,"condition":null}]}"#;
    world.fake("reply.1.json", start);
    world.fake("reply.2.json", start);
    world.fake(
        "work.1.sh",
        "while [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done",
    );
    let told = |word: &str| {
        let shown = world.ok(&["show", "2"]);
        let line = format!("It waits for #1 Sing ({word}).");
        assert!(shown.contains(&line), "{shown}");
    };

    world.ok(&["run", "--detach"]);
    world.began("work.1");
    world.ok(&["say", "Do #2."]);
    let said = flat(&world.until(&["discussion"], "I start it."));
    assert!(
        said.contains("It waits for #1 Sing (being worked on)."),
        "{said}"
    );
    replied(&world);
    told("being worked on");

    world.ok(&["pause"]);
    finish(&world);
    told("paused");
    world.ok(&["say", "Do #2!"]);
    let said = flat(&world.until(&["discussion"], "Nothing was changed on it."));
    assert!(
        said.contains("Nothing was changed on it. It waits for #1 Sing (paused)."),
        "{said}"
    );
    replied(&world);

    world.limit("work.2");
    let mut runner = world.runner();
    world.until(&["status"], "#1 waits.");
    told("waiting");
    runner.kill().unwrap();
    runner.wait().unwrap();
    assert!(world.ok(&["status"]).contains("#1    stopped"));
    told("stopped");
}

/// Screen or command output without its line breaks.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn an_item_that_left_incoming_while_the_lead_answered_stays_as_it_is() {
    let world = World::new();
    world.ok(&["add", "Sing", "--incoming"]);
    world.ok(&["add", "Dance", "--incoming"]);
    world.fake(
        "reply.1.json",
        r#"{"reply":"I start them.","start":[
            {"id":1,"project":null,"condition":"Loud."},
            {"id":2,"project":null,"condition":"Fast."},
            {"id":9,"project":null,"condition":null}]}"#,
    );
    world.fake(
        "reply.1.sh",
        "while [ ! -e \"$FAKE/release\" ]; do sleep 0.05; done",
    );
    world.ok(&["say", "Do both."]);
    world.began("reply.1");
    world.ok(&["cancel", "1", "Changed my mind"]);
    world.ok(&["promote", "2"]);
    world.fake("release", "");
    let said = world.until(&["discussion"], "I start them.");
    for line in [
        "Not started: #1 Sing is cancelled. Nothing was changed on it.",
        "Not started: #2 Dance is already in the queue. Nothing was changed on it.",
        "Not started: There is no task #9.",
    ] {
        assert!(said.contains(line), "{said}");
    }
    replied(&world);
    let sing = world.ok(&["show", "1"]);
    assert!(
        sing.contains("Changed my mind") && !sing.contains("Loud."),
        "{sing}"
    );
    assert!(!world.ok(&["show", "2"]).contains("Fast."));
}

#[test]
fn an_item_in_another_projects_incoming_starts_there() {
    let world = World::new();
    world.ok(&["init", "../other"]);
    world.ok(&["-p", "other", "add", "Dance", "--incoming"]);
    world.ok(&["-p", "other", "add", "Music", "--incoming"]);
    let editor = world.path("bin/editor");
    std::fs::write(&editor, "#!/bin/sh\nprintf '# Needs\\n#2\\n' > \"$1\"\n").unwrap();
    std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    world.ok(&["-p", "other", "edit", "1"]);
    world.fake(
        "reply.1.json",
        r#"{"reply":"I start it.","start":[
            {"id":1,"project":"other","condition":"In the rain."},
            {"id":1,"project":"nowhere","condition":null}]}"#,
    );
    world.ok(&["say", "Let other dance in the rain."]);
    let said = world.until(&["discussion"], "I start it.");
    assert!(
        flat(&said).contains(
            "Moved from Incoming to the queue of other: #1 Dance. It waits for #2 Music \
             (in Incoming, not approved yet)."
        ) && said.contains("Not started in nowhere: #1. There is no project named nowhere."),
        "{said}"
    );
    replied(&world);
    let list = std::fs::read_to_string(world.path("mk4/projects/toy/other-projects.md")).unwrap();
    assert!(
        list.contains("- other, Incoming: #1 Dance (needs #2)"),
        "{list}"
    );
    let there = world.ok(&["-p", "other", "show", "1"]);
    assert!(
        there.contains("ready") && there.contains("In the rain."),
        "{there}"
    );
}

#[test]
fn the_lead_reads_what_you_wrote_about_an_item_when_it_looks_through_incoming() {
    let world = World::new();
    world.fake(
        "reply.1.json",
        r#"{"reply":"It waits.","tell_developer":true,"note":"Not before the release."}"#,
    );
    world.ok(&["add", "Sing", "--incoming"]);
    world.ok(&["add", "Dance", "--incoming"]);
    world.ok(&["say", "--task", "1", "Wait until the release is out."]);
    world.until(&["discussion", "1"], "It waits.");
    replied(&world);
    // The queue is empty, so the Lead looks through Incoming by itself.
    world.ok(&["run"]);
    let asked = world.prompt("groom.1");
    let (_, items) = asked.split_once("### #1 Sing").expect(&asked);
    let (sing, dance) = items.split_once("### #2 Dance").expect(&asked);
    assert!(
        sing.contains("Wait until the release is out.") && sing.contains("Not before the release."),
        "{asked}"
    );
    assert!(!dance.contains("What the owner wrote about it"), "{asked}");
}

#[test]
fn what_you_write_while_the_look_through_incoming_waits_counts_for_it() {
    let world = World::new();
    world.limit("groom.1");
    // Asked again after the limit, the Lead still has the text from before it.
    world.fake(
        "groom.2.json",
        r#"{"items":[{"id":1,"action":"promote","reason":"Worth it."}]}"#,
    );
    world.ok(&["add", "Sing", "--incoming"]);
    world.ok(&["run", "--detach"]);
    world.until(
        &["status"],
        "The Lead waits to look through Incoming. The claude limit is reached",
    );
    world.ok(&["say", "--task", "1", "Not before the release."]);
    world.ok(&["check-limit"]);
    finish(&world);
    replied(&world);
    let asked = world.prompt("groom.3");
    assert!(asked.contains("Not before the release."), "{asked}");
    let item = world.ok(&["show", "1"]);
    assert!(item.contains("incoming"), "{item}");
    assert_eq!(world.prompt("work.1"), "");
}

#[test]
fn words_about_a_task_nobody_works_on_are_never_lost_in_silence() {
    let world = World::new();
    let passes_on = r#"{"reply":"I pass it on.","tell_developer":true,"note":"Loud enough."}"#;
    world.fake("reply.1.json", passes_on);
    world.ok(&["add", "Sing", "--incoming"]);
    world.ok(&["say", "--task", "1", "I must hear it."]);
    let said = world.until(&["discussion", "1"], "I pass it on.");
    assert!(!said.contains("Nobody works on"), "{said}");
    replied(&world);
    // In Incoming, they stay with the item.
    world.ok(&["promote", "1"]);
    world.fake("work.1.sh", "touch ok");
    world.ok(&["run"]);
    let told = world.prompt("work.1");
    assert!(
        told.contains("I must hear it.") && told.contains("Loud enough."),
        "{told}"
    );
    // After the delivery there is nobody to tell.
    world.fake("reply.2.json", passes_on);
    world.ok(&["say", "--task", "1", "Louder."]);
    let said = world.until(&["discussion", "1"], "Nobody works on #1 any more");
    assert!(said.contains("ask for a new task."), "{said}");
    replied(&world);

    // The task ends while the Lead answers: it looks at the words again.
    world.ok(&["add", "Dance"]);
    world.fake("reply.3.json", passes_on);
    world.fake(
        "reply.3.sh",
        "while [ ! -e \"$FAKE/release\" ]; do sleep 0.05; done",
    );
    world.fake(
        "reply.4.json",
        r#"{"reply":"It gets a task.","tasks":[
            {"title":"Dance faster","goal":"Twice as fast.","complexity":"S","project":null}]}"#,
    );
    world.ok(&["say", "--task", "2", "Faster."]);
    world.began("reply.3");
    world.ok(&["done", "2", "Good enough."]);
    world.fake("release", "");
    let said = world.until(&["discussion", "2"], "It gets a task.");
    assert!(
        said.contains("Added to the queue: #3 Dance faster") && !said.contains("I pass it on."),
        "{said}"
    );
    let again = world.prompt("reply.4");
    assert!(
        again.contains("done. Marked as done: Good enough."),
        "{again}"
    );
}

#[test]
fn what_is_said_while_the_developer_waits_for_a_limit_reaches_it_when_it_goes_on() {
    let world = World::new();
    world.limit("work.1");
    world.fake(
        "reply.1.json",
        r#"{"reply":"Blue it is.","tell_developer":true,"note":"Change the colour first."}"#,
    );
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Paint"]);
    world.ok(&["run", "--detach"]);
    world.until(&["status"], "#1 waits. The claude limit is reached");
    world.ok(&["say", "--task", "1", "Make it blue."]);
    world.until(&["discussion", "1"], "Blue it is.");
    world.ok(&["check-limit"]);
    finish(&world);
    assert!(world.ok(&["show", "1"]).contains("done"));
    let told = world.prompt("work.2");
    assert!(told.starts_with("session=work-session-1\n"), "{told}");
    assert!(
        told.contains("Make it blue.") && told.contains("Change the colour first."),
        "{told}"
    );
}

#[test]
fn an_answer_cut_off_by_a_shutdown_comes_with_run_and_the_task_goes_on() {
    let world = World::reviewed();
    world.fake(
        "design.1.json",
        r#"{"owner_question":"Delete old files too?"}"#,
    );
    world.limit("reply.1");
    world.fake(
        "reply.2.json",
        r#"{"reply":"Then I keep them.","unblock":true}"#,
    );
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Clean up", "--complexity", "L"]);
    world.ok(&["run"]);
    world.ok(&["say", "--task", "1", "No, keep them."]);
    world.until(&["show", "1"], "reply      waiting");
    world.ok(&["shutdown"]);
    let talk = world.ok(&["discussion", "1"]);
    assert!(talk.contains("(not answered yet)"), "{talk}");

    // The limit is reached still when the runner starts, so it waits for the answer.
    world.limit("reply.2");
    std::fs::rename(
        world.path("fake/reply.2.json"),
        world.path("fake/reply.3.json"),
    )
    .unwrap();
    world.ok(&["run", "--detach"]);
    let status = world.until(&["status"], "Waiting for the Lead to answer you about #1.");
    assert!(status.contains("#1    blocked"), "{status}");
    world.began("reply.2");
    world.until(
        &["status"],
        "answer you about #1. The claude limit is reached for claude-",
    );
    world.ok(&["check-limit"]);
    finish(&world);

    let talk = world.ok(&["discussion", "1"]);
    assert!(
        talk.contains("Then I keep them.") && !talk.contains("(not answered yet)"),
        "{talk}"
    );
    let shown = world.ok(&["show", "1"]);
    assert!(shown.contains("done"), "{shown}");
    assert!(world.published("ok").is_some());
}

#[test]
fn a_reply_that_failed_is_told_with_its_reason_until_the_lead_answers() {
    let world = World::new();
    // Neither line has the word "error" in it.
    for turn in 1..=3 {
        world.fake(
            &format!("reply.{turn}.sh"),
            "echo 'Reading the settings' >&2; echo 'No such model: fable-9' >&2; kill $PPID",
        );
    }
    world.fake("reply.4.sh", "echo 'Error: not logged in' >&2; kill $PPID");
    world.fake("reply.5.json", r#"{"reply":"Both are fine."}"#);
    world.ok(&["say", "Is red fine?"]);
    let failed = world.until(&["discussion"], "The Lead could not reply: ");
    assert!(
        failed.contains("No such model: fable-9. Write again or press Run once that is solved"),
        "{failed}"
    );

    world.ok(&["say", "And blue?"]);
    let failed = world.until(&["discussion"], "is signed out");
    assert!(failed.contains("run `claude` and use /login."), "{failed}");
    assert!(failed.contains("Write again or press Run"), "{failed}");

    world.ok(&["say", "Well?"]);
    let answered = world.until(&["discussion"], "Both are fine.");
    assert!(!answered.contains("could not reply"), "{answered}");
    assert!(!answered.contains("not answered yet"), "{answered}");
}

#[test]
fn a_project_whose_folder_is_gone_says_so_and_goes_on_where_it_is_now() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Paint"]);
    let mk4 = |args: &[&str]| {
        let output = world
            .command(env!("CARGO_BIN_EXE_ktask-mk4"), ".")
            .args(["--project", "toy"])
            .args(args)
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        text(&output.stdout) + &text(&output.stderr)
    };
    std::fs::rename(world.path("toy"), world.path("renamed")).unwrap();
    let missing = format!(
        "The project's folder {} is not there. Put it back, or correct root in project.yaml",
        world.path("toy").display()
    );
    mk4(&["run"]);
    let status = mk4(&["status"]);
    assert!(
        status.contains(&format!("Stopped: {missing}, then press Run.")),
        "{status}"
    );
    mk4(&["say", "What now?"]);
    // The reply that `say` started tells why it failed once it is over.
    let told = format!("The Lead could not reply: {missing}. Write again");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let discussion = mk4(&["discussion"]);
        if discussion.contains(&told) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{discussion}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    world.project_setting("/toy\"\n", "/renamed\"\n");
    mk4(&["run"]);
    let status = mk4(&["show", "1"]);
    assert!(status.contains("done"), "{status}");
}

#[test]
fn agents_read_the_summary_of_a_discussion_and_the_messages_after_it() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 6");
    world.fake(
        "summary.1.json",
        r#"{"asked":"{{owner_header}} Make it blue,","summary":"The Lead agreed."}"#,
    );
    world.ok(&["add", "Paint"]);
    // Eight words of the owner and one of the Lead are more than six: the operator summarizes
    // them once the Lead has replied.
    world.ok(&[
        "say",
        "--task",
        "1",
        "Make it blue, and keep the old frame.",
    ]);
    world.ok(&["__reply"]);
    let summarized = world.prompt("summary.1");
    assert!(
        summarized.contains("Make it blue, and keep the old frame.")
            && summarized.contains("Understood."),
        "{summarized}"
    );
    world.ok(&["say", "--task", "1", "Use a darker blue."]);
    world.ok(&["__reply"]);
    let reply = world.prompt("reply.2");
    assert!(
        reply.contains("Make it blue,")
            && reply.contains("The Lead agreed.")
            && reply.contains("Use a darker blue.")
            && !reply.contains("keep the old frame"),
        "{reply}"
    );
    // Five words since the summary are not enough for a new one.
    assert_eq!(world.prompt("summary.2"), "");

    // A summary written by the preceding release has a dated quote without a message id.
    world
        .db()
        .execute_batch(
            "UPDATE topics SET asked = substr(asked, 1, instr(asked, ' · #') - 1)
         || substr(asked, instr(asked, ']'))",
        )
        .unwrap();

    // The summary moves with the project.
    let file = world.path("toy.tar.gz");
    let file = file.to_str().unwrap();
    replied(&world);
    world.ok(&["export", file]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let moved = world.path("moved");
    world.there(&["import", file, moved.to_str().unwrap(), "--name", "toy"]);
    world.fake(
        "summary.2.json",
        r#"{"asked":"{{owner_header}} Make it blue,\n{{owner_header}} keep the old frame.","summary":"The Lead answered."}"#,
    );
    let ask = format!(
        "{} ask 'Which shade?' > answer.txt; touch ok",
        env!("CARGO_BIN_EXE_ktask-mk4")
    );
    world.fake("work.1.sh", &ask);
    world.there(&["run"]);
    // The task gets what the owner asked for, not what the others said.
    let work = world.prompt("work.1");
    assert!(
        work.contains("Make it blue,")
            && work.contains("Use a darker blue.")
            && !work.contains("keep the old frame")
            && !work.contains("The Lead agreed."),
        "{work}"
    );
    let answer = world.prompt("answer.1");
    assert!(
        answer.contains("Make it blue,")
            && answer.contains("The Lead agreed.")
            && answer.contains("Use a darker blue.")
            && !answer.contains("keep the old frame"),
        "{answer}"
    );
    // The answer made the discussion long enough again: the next summary starts from this one.
    let summarized = world.prompt("summary.2");
    assert!(
        summarized.contains("Make it blue,")
            && summarized.contains("Which shade?")
            && !summarized.contains("keep the old frame"),
        "{summarized}"
    );
    let there =
        rusqlite::Connection::open(world.path("mk4-there/projects/toy/project.db")).unwrap();
    let kept: (String, bool) = there
        .query_row(
            "SELECT asked, summarized = (SELECT max(id) FROM messages) FROM topics",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        kept.0.contains("Make it blue,") && kept.0.ends_with("keep the old frame.") && kept.1,
        "{kept:?}"
    );

    // Without summaries, agents read every message again, also where there is one.
    world.setting("summarize_after_words: 6", "summarize_after_words: 0");
    world.ok(&["say", "--task", "1", "Thanks."]);
    world.ok(&["__reply"]);
    let reply = world.prompt("reply.3");
    assert!(
        reply.contains("keep the old frame") && !reply.contains("The Lead agreed."),
        "{reply}"
    );
}

#[test]
fn summaries_with_words_the_owner_did_not_write_are_refused() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 3");
    world.fake(
        "summary.1.json",
        r#"{"asked":"{{owner_header}} Paint it blue.\n{{owner_header}} Understood.","summary":"Bad first summary."}"#,
    );
    world.fake(
        "summary.2.json",
        r#"{"asked":"{{owner_header}} Paint it blue.\n{{owner_header}} Keep the old frame.","summary":"The Lead agreed."}"#,
    );
    world.fake(
        "summary.3.json",
        r#"{"asked":"{{owner_header}} Paint it blue.\n{{owner_header}} Replace the frame.","summary":"Bad replacement."}"#,
    );
    world.ok(&["say", "Paint it blue. Keep the old frame."]);
    world.ok(&["__reply"]);
    let db = world.db();
    let stored = || -> (String, String, i64) {
        db.query_row("SELECT asked, summary, summarized FROM topics", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap()
    };
    assert_eq!(stored(), (String::new(), String::new(), 0));
    world.ok(&["say", "Use a darker shade."]);
    world.ok(&["__reply"]);
    let first = stored();
    assert!(
        first.0.contains("Keep the old frame.") && first.1 == "The Lead agreed." && first.2 > 0,
        "{first:?}"
    );
    assert!(world.prompt("reply.2").contains("Keep the old frame."));
    world.ok(&["say", "Do not change anything else."]);
    world.ok(&["__reply"]);
    assert_eq!(stored(), first);
    world.ok(&["say", "Is that clear?"]);
    world.ok(&["__reply"]);
    let reply = world.prompt("reply.4");
    assert!(
        reply.contains("Keep the old frame.")
            && reply.contains("Do not change anything else.")
            && !reply.contains("Replace the frame.")
            && !reply.contains("Bad replacement."),
        "{reply}"
    );
}

#[test]
fn history_says_what_was_delivered_when_the_delivery_step_has_another_name() {
    let world = World::new();
    // The owner's workflow calls the delivery `publish`; the cleanup still follows it.
    let workflow = world.ok(&["files", "show", "workflows/end-to-end.yaml"]);
    std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
    std::fs::write(
        world.path("mk4/workflows/end-to-end.yaml"),
        workflow.replace("- id: deliver", "- id: publish"),
    )
    .unwrap();
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "One"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert_eq!(shown.lines().nth(1), Some("Work 1 is done."), "{shown}");
}

#[test]
fn history_says_what_was_delivered_when_the_delivery_step_is_renamed_after_it_ran() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake("report.1.sh", "touch \"$FAKE/reporting\"; sleep 600");
    world.ok(&["add", "One"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("reporting");
    world.ok(&["stop"]);
    finish(&world);
    // The owner renames the step that already delivered, while the report waits.
    let workflow = world.ok(&["files", "show", "workflows/end-to-end.yaml"]);
    std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
    std::fs::write(
        world.path("mk4/workflows/end-to-end.yaml"),
        workflow.replace("- id: deliver", "- id: publish"),
    )
    .unwrap();
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(shown.contains("done"), "{shown}");
    assert_eq!(shown.lines().nth(1), Some("Work 1 is done."), "{shown}");
}

#[test]
fn a_task_stopped_by_a_step_after_its_delivery_says_why_it_stopped() {
    // The focused check is never run before the delivery in this workflow, and always fails
    // when a step after the delivery runs it.
    let world = World::with_checks("test -f published", "test -f ok");
    let workflow = world.ok(&["files", "show", "workflows/end-to-end.yaml"]);
    std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
    std::fs::write(
        world.path("mk4/workflows/end-to-end.yaml"),
        workflow
            .replace(
                "- id: check\n    check: focused",
                "- id: check\n    check: full",
            )
            .replace(
                "  - id: report\n",
                "  - id: try-it\n    check: focused\n    fail: stop\n  - id: report\n",
            ),
    )
    .unwrap();
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "One"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(shown.contains("failed"), "{shown}");
    let sentence = shown.lines().nth(1).unwrap_or_default();
    assert!(
        sentence.contains("test -f published") && !sentence.contains("is done"),
        "{shown}"
    );
}

#[test]
fn a_delivery_recorded_before_the_upgrade_still_gives_history_its_sentence() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake("report.1.sh", "touch \"$FAKE/reporting\"; sleep 600");
    world.ok(&["add", "One"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("reporting");
    world.ok(&["stop"]);
    finish(&world);
    // The database as the released version left it: no record of what a git step did, and a
    // saved workflow that this version's reader refuses.
    let db = rusqlite::Connection::open(world.path("mk4/projects/toy/project.db")).unwrap();
    db.execute("ALTER TABLE steps DROP COLUMN git", []).unwrap();
    db.execute(
        "UPDATE versions SET content = content || 'repair_limit: 3\n'",
        [],
    )
    .unwrap();
    drop(db);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(shown.contains("done"), "{shown}");
    assert_eq!(shown.lines().nth(1), Some("Work 1 is done."), "{shown}");
}

#[test]
fn a_discussion_summary_uses_no_try_of_a_workflow_step_with_the_same_name() {
    let world = World::with_checks("test -f ok", "test ! -f bad");
    world.setting("summarize_after_words: 1500", "summarize_after_words: 3");
    // The owner's workflow calls its fix step `summary` and gives it one try.
    let workflow = world.ok(&["files", "show", "workflows/end-to-end.yaml"]);
    std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
    std::fs::write(
        world.path("mk4/workflows/end-to-end.yaml"),
        workflow
            .replace("- id: fix", "- id: summary")
            .replace("fail: fix", "fail: summary")
            .replace("limit: 5", "limit: 1"),
    )
    .unwrap();
    let ask = format!("{} ask 'Which file?'", env!("CARGO_BIN_EXE_ktask-mk4"));
    world.fake("work.1.sh", &ask);
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    assert!(!world.prompt("summary.1").is_empty());
    assert!(world.prompt("work.2").contains("fix 1 of 1"));
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn what_the_owner_wrote_last_in_any_topic_of_a_task_comes_last() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 3");
    world.fake(
        "summary.1.json",
        r#"{"asked":"{{owner_header}} Use green, not blue.","summary":"Green it is."}"#,
    );
    world.ok(&["add", "Paint"]);
    // Three words in the first topic are not enough for a summary.
    world.ok(&["say", "--task", "1", "Use blue."]);
    world.ok(&["__reply"]);
    // A second topic about the task, where the owner changes their mind, as the screen writes it.
    let db = world.db();
    db.execute_batch(
        "INSERT INTO topics (task, title, created) VALUES (1, 'Colour', 0);
         INSERT INTO messages (topic, author, body, created, seen, answered)
           VALUES (last_insert_rowid(), 'owner', 'Use green, not blue. Thanks for the explanation.', 0, 1, 0);",
    )
    .unwrap();
    world.ok(&["__reply"]);
    assert!(world.prompt("summary.1").contains("Use green, not blue."));
    world.fake(
        "work.1.sh",
        &format!(
            "{} ask 'Which colour?'; touch ok",
            env!("CARGO_BIN_EXE_ktask-mk4")
        ),
    );
    world.ok(&["run"]);
    for turn in ["work.1", "answer.1"] {
        let prompt = world.prompt(turn);
        let (blue, green) = (
            prompt.find("Use blue."),
            prompt.find("Use green, not blue."),
        );
        assert!(
            blue.is_some() && green.is_some() && blue < green,
            "{prompt}"
        );
        assert!(!prompt.contains("Thanks for the explanation."), "{prompt}");
        assert_eq!(
            prompt.contains("Green it is."),
            turn == "answer.1",
            "{prompt}"
        );
    }
}

#[test]
fn quotes_from_two_summarized_topics_follow_message_order_even_in_the_same_minute() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 6");
    world.fake(
        "summary.1.json",
        r#"{"asked":"{{owner_header}} Use blue, please.","summary":"Blue agreed."}"#,
    );
    world.fake(
        "summary.2.json",
        r#"{"asked":"{{last_owner_header}} Use green, please.","summary":"Green agreed."}"#,
    );
    world.ok(&["add", "Paint"]);
    // Topic order is the reverse of the order in which the owner gives their instructions.
    let db = world.db();
    db.execute_batch(
        "INSERT INTO topics (task, title, created) VALUES (1, 'First topic', 0), (1, 'Second topic', 0);
         INSERT INTO messages (topic, author, body, created, seen, answered)
           VALUES ((SELECT min(id) FROM topics), 'owner', 'Use green, please.', 0, 1, 0);",
    ).unwrap();
    world.ok(&["__reply"]);
    assert!(world.prompt("summary.1").is_empty());
    db.execute_batch(
        "INSERT INTO messages (topic, author, body, created, seen, answered)
           VALUES ((SELECT max(id) FROM topics), 'owner', 'Use blue, please. Thanks for your help.', 0, 1, 0);",
    ).unwrap();
    world.ok(&["__reply"]);
    db.execute_batch(
        "INSERT INTO messages (topic, author, body, created, seen, answered)
           VALUES ((SELECT min(id) FROM topics), 'owner', 'Use green, please. Thanks for your help.', 0, 1, 0);",
    ).unwrap();
    world.ok(&["__reply"]);
    world.fake(
        "work.1.sh",
        &format!(
            "{} ask 'Which colour?'; touch ok",
            env!("CARGO_BIN_EXE_ktask-mk4")
        ),
    );
    world.ok(&["run"]);
    for turn in ["work.1", "answer.1"] {
        let prompt = world.prompt(turn);
        let blue = prompt.find("Use blue, please.").unwrap();
        let green = prompt.find("Use green, please.").unwrap();
        assert!(
            blue < green && !prompt.contains("Thanks for your help."),
            "{prompt}"
        );
        if turn == "answer.1" {
            let earlier = prompt.split_once("### Earlier in this task").unwrap().1;
            assert!(
                earlier.find("Use blue, please.").unwrap()
                    < earlier.find("Use green, please.").unwrap(),
                "{earlier}"
            );
            assert!(
                earlier.contains("Blue agreed.") && earlier.contains("Green agreed."),
                "{earlier}"
            );
        }
    }
}

#[test]
fn a_prompt_edited_before_there_were_summaries_still_gets_every_message() {
    let world = World::new();
    world.setting("summarize_after_words: 1500", "summarize_after_words: 3");
    let editor = world.path("bin/editor");
    std::fs::write(
        &editor,
        "#!/bin/sh\nprintf 'Earlier: {{discussion}}\\nNew: {{message}}\\nReturn `reply` with reply.\\n' > \"$1\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    world.ok(&["files", "edit", "prompts/lead-reply.md"]);
    world.ok(&["say", "Make it blue, please."]);
    world.ok(&["__reply"]);
    assert!(!world.prompt("summary.1").is_empty());
    world.ok(&["say", "Darker."]);
    world.ok(&["__reply"]);
    let reply = world.prompt("reply.2");
    assert!(
        reply.contains("Earlier: [owner") && reply.contains("Make it blue, please."),
        "{reply}"
    );
}

#[test]
fn a_step_has_a_short_temporary_folder_of_its_own_that_goes_away() {
    let world = World::with_checks("test -f ok", "python3 -I socket.py");
    let name = world.dir.file_name().unwrap().to_str().unwrap();
    let left = format!("/tmp/left-by-{name}");
    world.fake(
        "work.1.sh",
        &format!(
            r#"touch ok {left}; test "$TMPDIR" = /tmp; cat > socket.py <<'EOF'
import os, socket
socket.socket(socket.AF_UNIX).bind(os.environ["TMPDIR"] + "/" + "x" * 90)
assert not os.path.exists("{left}"), "left by an earlier step"
EOF"#
        ),
    );
    world.ok(&["add", "Listen"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "1"]);
    assert!(shown.contains("done"), "{shown}");
    assert!(!std::path::Path::new(&left).exists(), "{left}");
}

#[test]
fn a_task_waits_in_the_queue_while_the_disk_is_too_full() {
    World::on_own_disk(|world| {
        world.fake("work.1.sh", FILLS_THE_DISK);
        world.fake("work.2.sh", "echo two > two");
        // The limit is lowered again while this one is worked on.
        let lowers = World::sets_disk_limit(75);
        world.fake("work.3.sh", &format!("echo three > three; {lowers}"));
        world.fake("work.4.sh", "echo four > four");
        world.fake("work.5.sh", "echo five > five");
        let held = |limit: u8| {
            format!(
                "the disk with {} is {} full, and the limit is {limit}%.",
                world.path("toy").display(),
                world.used_percent()
            )
        };
        let attempts = |id: &str| {
            let shown = world.ok(&["show", id]);
            (shown.contains("attempt 1"), shown.contains("attempt 2"))
        };
        world.ok(&["add", "One"]);
        world.ok(&["add", "Two"]);
        // The first task starts, crosses the limit and finishes all the same. The queue goes on
        // by itself and holds the second.
        let why = world.refused(&["run"]);
        assert!(why.contains(&held(75)), "{why}");
        assert!(world.ok(&["show", "1"]).contains("done"));
        let status = world.ok(&["status"]);
        assert!(
            status.contains("Stopped: The next task waits in the queue")
                && status.contains("#2    ready"),
            "{status}"
        );
        // Run looks again.
        let why = world.refused(&["run"]);
        assert!(why.contains(&held(75)), "{why}");
        assert_eq!(attempts("2"), (false, false));
        assert_eq!(world.prompt("work.2"), "", "nothing was started");
        // Space again, with the same limit.
        std::fs::remove_file(world.path("toy/fill")).unwrap();
        world.ok(&["run"]);
        assert!(world.published("two").is_some());
        assert_eq!(attempts("2"), (true, false));
        // One block above the limit is too full, and a higher limit lets the task start.
        world.fill(75);
        let fill = std::fs::OpenOptions::new()
            .append(true)
            .open(world.path("toy/fill"));
        std::io::Write::write_all(&mut fill.unwrap(), &[1; 4096]).unwrap();
        world.ok(&["add", "Three"]);
        world.ok(&["add", "Four"]);
        let why = world.refused(&["run"]);
        assert!(
            why.contains(&held(75)) && why.contains(" is 76% full"),
            "{why}"
        );
        world.project_setting("_percent: 75", "_percent: 90");
        // The limit that the third task lowers counts for the next one, without a restart.
        let why = world.refused(&["run"]);
        assert!(why.contains(&held(75)), "{why}");
        assert!(world.published("three").is_some() && world.published("four").is_none());
        // At the limit a task starts.
        world.fill(75);
        world.ok(&["run"]);
        assert!(world.published("four").is_some());
        // Turned off.
        world.fill(90);
        world.ok(&["add", "Five"]);
        world.refused(&["run"]);
        world.project_setting("_percent: 75", "_percent: 0");
        world.ok(&["run"]);
        assert!(world.published("five").is_some());
    });
}

#[test]
fn the_cleanup_command_frees_the_disk_before_a_task_has_to_wait() {
    World::on_own_disk(|world| {
        world.fake("work.1.sh", "touch ok");
        world.fake("work.2.sh", "echo two > two");
        let failed = |command: &str| {
            format!(
                "The last cleanup did not work: `{command}` ended with exit code 2: error: no permission. Fix the cleanup command in project.yaml."
            )
        };
        // It frees enough for the task to start, and the owner still reads that it failed.
        let partly = "rm -f fill; echo error: no permission >&2; exit 2";
        world.project_setting("cleanup: null", &format!("cleanup: '{partly}'"));
        world.fill(90);
        world.ok(&["add", "One"]);
        world.ok(&["run"]);
        assert!(world.published("ok").is_some());
        assert!(!world.path("toy/fill").exists());
        let status = world.ok(&["status"]);
        assert!(status.contains(&failed(partly)), "{status}");
        // One that frees too little: the task waits, and the owner reads that it ran.
        world.project_setting(partly, "rm -f other");
        world.fill(90);
        world.ok(&["add", "Two"]);
        let why = world.refused(&["run"]);
        let held = format!(
            "The next task waits in the queue: the disk with {} is {} full, and the limit is 75%, also after the cleanup command in project.yaml ran. Free space, or change",
            world.path("toy").display(),
            world.used_percent()
        );
        assert!(why.contains(&held), "{why}");
        assert!(!world.ok(&["status"]).contains("did not work"));
        // One that fails.
        let fails = "echo error: no permission >&2; exit 2";
        world.project_setting("rm -f other", fails);
        let why = world.refused(&["run"]);
        assert!(why.contains(&held), "{why}");
        let status = world.ok(&["status"]);
        assert!(
            status.contains(&held) && status.contains(&failed(fails)),
            "{status}"
        );
        assert_eq!(world.prompt("work.2"), "", "nothing was started");
        world.project_setting(fails, "rm -f fill");
        world.ok(&["run"]);
        assert!(world.published("two").is_some());
        assert!(!world.ok(&["status"]).contains("did not work"));
    });
}

#[test]
fn the_cleanup_command_runs_after_each_delivered_task_and_a_failure_stops_nothing() {
    let world = World::new();
    std::fs::write(world.path("toy/.git/info/exclude"), "build\n").unwrap();
    world.project_setting("cleanup: null", "cleanup: 'rm -r build'");
    world.fake("work.1.sh", "touch ok; mkdir build; touch build/copy");
    world.ok(&["add", "Start"]);
    world.ok(&["add", "More"]);
    world.ok(&["run"]);
    // The first cleanup removes the build, the second finds none.
    assert!(!world.path("toy/build").exists());
    let status = world.ok(&["status"]);
    assert!(
        status.contains(
            "The queue is empty. The last cleanup did not work: `rm -r build` ended with exit code 1: rm: cannot remove 'build': No such file or directory. Fix the cleanup command in project.yaml."
        ),
        "{status}"
    );
    assert!(world.ok(&["show", "2"]).contains("Delivered as "));
}

#[test]
fn a_failed_coverage_measurement_is_told_beside_the_old_number_until_it_works_or_changes() {
    let world = World::new();
    let works = r#"printf "LF:40\nLH:30\n" > "$KTASK_MK4_COVERAGE""#;
    measure_coverage_with(&world, works);
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    assert!(!world.ok(&["status"]).contains("coverage measurement"));
    // Another command is tried at once and fails; the number is the one before.
    let broken = "echo no tool >&2; exit 2";
    world.project_setting(
        &format!("coverage: '{works}'"),
        &format!("coverage: '{broken}'"),
    );
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "More"]);
    world.ok(&["run"]);
    let status = world.ok(&["status"]);
    assert!(
        status.contains("The last coverage measurement did not work: `echo no tool >&2; exit 2` ended with exit code 2: no tool."),
        "{status}"
    );
    let stats = world.ok(&["stats"]);
    assert!(
        stats.contains("Line coverage          75.0%, the newest measurement failed")
            && stats.contains("Why it failed          `echo no tool"),
        "{stats}"
    );
    // The week list tells it for the current week only.
    let weeks = world.ok(&["stats", "week"]);
    assert_eq!(weeks.matches("Why it failed").count(), 1, "{weeks}");
    // Changing the command ends the notice at once, also before it has run.
    world.project_setting(
        &format!("coverage: '{broken}'"),
        &format!("coverage: '{works} '"),
    );
    assert!(!world.ok(&["status"]).contains("coverage measurement"));
    assert!(!world.ok(&["stats"]).contains("Why it failed"));
    // A command that works again after failing ends it too.
    world.project_setting(
        &format!("coverage: '{works} '"),
        &format!("coverage: '{broken}'"),
    );
    assert!(
        world
            .ok(&["status"])
            .contains("coverage measurement did not work")
    );
    world.project_setting(
        &format!("coverage: '{broken}'"),
        &format!("coverage: '{works}'"),
    );
    let status = world.ok(&["status"]);
    assert!(!status.contains("coverage measurement"), "{status}");
}

#[test]
fn a_coverage_command_changed_while_the_queue_runs_is_the_one_tried_and_told() {
    let world = World::new();
    let broken = "echo no tool >&2; exit 2";
    let works = r#"printf "LF:40\nLH:30\n" > "$KTASK_MK4_COVERAGE""#;
    measure_coverage_with(&world, broken);
    // The owner follows the notice during the run: the second task's agent stands for them.
    let file = world.path("mk4/projects/toy/project.yaml");
    let changed = world.path("changed.yaml");
    let yaml = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &changed,
        yaml.replace(
            &format!("coverage: '{broken}'"),
            &format!("coverage: '{works}'"),
        ),
    )
    .unwrap();
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "work.2.sh",
        &format!("touch ok; cp '{}' '{}'", changed.display(), file.display()),
    );
    world.ok(&["add", "Start"]);
    world.ok(&["add", "More"]);
    world.ok(&["add", "Last"]);
    world.ok(&["run"]);
    let status = world.ok(&["status"]);
    assert!(!status.contains("coverage measurement"), "{status}");
    let stats = world.ok(&["stats"]);
    assert!(stats.contains("Line coverage          75.0%\n"), "{stats}");
}

#[test]
fn a_cleanup_or_coverage_command_the_computer_cannot_start_stops_nothing() {
    let world = World::new();
    // A zero byte is accepted in the file and by no program.
    world.project_setting("cleanup: null", "cleanup: \"echo a\\0b\"");
    world.project_setting("coverage: null", "coverage: \"echo a\\0b\"");
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Start"]);
    world.ok(&["add", "More"]);
    world.ok(&["run"]);
    let status = world.ok(&["status"]);
    assert!(
        status.contains("The queue is empty. The last cleanup did not work: `echo a\0b` could not be started: bwrap could not be started."),
        "{status}"
    );
    assert!(world.ok(&["show", "2"]).contains("Delivered as "));
    let db = rusqlite::Connection::open(world.path("mk4/projects/toy/project.db")).unwrap();
    let open: i64 = db
        .query_row(
            "SELECT count(*) FROM steps WHERE state = 'running'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(open, 0, "no step stays open");
    let coverage: String = db
        .query_row(
            "SELECT sentence FROM steps WHERE step = 'coverage'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(coverage.contains("could not be started"), "{coverage}");
}

#[test]
fn a_cleanup_that_failed_once_is_told_until_the_queue_is_started_again() {
    let world = World::new();
    std::fs::write(world.path("toy/.git/info/exclude"), "build\n").unwrap();
    world.project_setting("cleanup: null", "cleanup: 'rm -r build'");
    // The first cleanup finds no build to remove; the second one works.
    world.fake("work.1.sh", "touch ok");
    world.fake("work.2.sh", "touch ok; mkdir build");
    world.fake("work.3.sh", "touch ok; mkdir build");
    world.ok(&["add", "First"]);
    world.ok(&["add", "Second"]);
    world.ok(&["run"]);
    let status = world.ok(&["status"]);
    let told = "The queue is empty. A cleanup did not work: `rm -r build` ended with exit code 1";
    assert!(status.contains(told), "{status}");
    assert!(
        status
            .contains("The same command has worked since. This note goes away when you press Run."),
        "{status}"
    );
    assert!(!status.contains("Fix the cleanup command"), "{status}");
    // Run again: the failure was read, and the command works.
    world.ok(&["add", "Third"]);
    world.ok(&["run"]);
    assert!(!world.ok(&["status"]).contains("did not work"));
}

#[test]
fn pause_and_stop_keep_the_work_and_run_goes_on() {
    let world = World::new();
    world.fake(
        "work.1.sh",
        "echo half > half; touch \"$FAKE/working\"; sleep 600",
    );
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Long work", "--complexity", "L"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("working");
    world.ok(&["stop"]);
    finish(&world);
    assert!(world.ok(&["status"]).contains("#1    ready"));
    world.ok(&["run"]);
    let resumed = world.prompt("work.2");
    assert!(resumed.contains("Your turn was interrupted."), "{resumed}");
    assert_scope_rule(&resumed, "work.2");
    assert_eq!(
        world.prompt("design.2"),
        "",
        "finished steps are not repeated"
    );
    assert!(world.published("half").is_some() && world.published("ok").is_some());
}

#[test]
fn a_resumed_review_is_judged_on_the_files_as_they_are_now() {
    let world = World::new();
    world.fake("work.1.sh", "echo broken > file; touch ok");
    // The task reviewer finds a problem at once; the code reviewer is still reading when the
    // owner pauses.
    world.fake(
        "review.1.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("File is broken")),
    );
    world.fake("code-review.1.sh", "touch \"$FAKE/reading\"; sleep 600");
    world.ok(&["add", "Make a file"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("reading");
    let db = world.db();
    let reviewed = || -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM steps WHERE kind='reviewer' AND state='passed'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while reviewed() < 3 {
        assert!(
            std::time::Instant::now() < deadline,
            "{}",
            world.ok(&["status"])
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    world.ok(&["stop"]);
    finish(&world);
    // The owner mends what the first review found and resumes.
    std::fs::write(world.path("toy/file"), "mended\n").unwrap();
    world.ok(&["run"]);
    assert_eq!(
        world.prompt("decision.1"),
        "",
        "a finding about files that no longer exist is not judged"
    );
    assert_eq!(world.published("file").as_deref(), Some("mended\n"));
    assert!(world.ok(&["show", "1"]).contains("done"));
}

/// The bundled workflow, with the task review and the code review as steps of their own.
fn two_review_steps(world: &World) {
    let workflow = world.ok(&["files", "show", "workflows/end-to-end.yaml"]);
    let both = "    prompt: [review-task, review-code, review-architecture, review-tests]\n";
    assert!(workflow.contains(both), "{workflow}");
    let split = workflow.replace(
        &format!("{both}    again: review-repair\n    output: review\n"),
        "    prompt: [review-task]\n    again: review-repair\n    output: review\n  \
         - id: review-code\n    agent: reviewer\n    prompt: [review-code]\n    output: review\n",
    );
    assert_ne!(split, workflow);
    std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
    std::fs::write(world.path("mk4/workflows/end-to-end.yaml"), split).unwrap();
}

const DISMISS: &str =
    r#"{"sentence":"Fine.","findings":[{"number":1,"label":"dismissed","reason":"Not true."}]}"#;

#[test]
fn every_review_is_made_again_when_the_files_change_during_a_pause_in_the_second_one() {
    let world = World::new();
    two_review_steps(&world);
    world.fake("work.1.sh", "echo broken > file; touch ok");
    // The first reviewer finds a problem that the owner leaves alone; the second is still
    // reading when the owner pauses.
    world.fake(
        "review.1.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("Task problem")),
    );
    world.fake(
        "review.2.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("Same task problem")),
    );
    world.fake("code-review.1.sh", "touch \"$FAKE/reading\"; sleep 600");
    world.fake("decision.1.json", DISMISS);
    world.ok(&["add", "Make a file"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("reading");
    world.ok(&["stop"]);
    finish(&world);
    std::fs::write(world.path("toy/file"), "mended\n").unwrap();
    world.ok(&["run"]);
    assert_ne!(
        world.prompt("review.2"),
        "",
        "the first review is made again"
    );
    assert_ne!(
        world.prompt("code-review.2"),
        "",
        "the second review is made again"
    );
    let asked = world.prompt("decision.1");
    assert!(asked.contains("#### 1. Same task problem"), "{asked}");
    assert!(
        !asked.contains("Task problem (") && !asked.contains("1. Task problem"),
        "{asked}"
    );
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn every_review_is_made_again_when_the_files_change_during_a_pause_in_the_decision() {
    let world = World::new();
    two_review_steps(&world);
    world.fake("work.1.sh", "echo broken > file; touch ok");
    world.fake(
        "review.1.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("Task problem")),
    );
    world.fake(
        "review.2.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("Same task problem")),
    );
    world.fake("decision.1.sh", "touch \"$FAKE/deciding\"; sleep 600");
    world.fake("decision.2.json", DISMISS);
    world.ok(&["add", "Make a file"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("deciding");
    world.ok(&["stop"]);
    finish(&world);
    std::fs::write(world.path("toy/file"), "mended\n").unwrap();
    world.ok(&["run"]);
    assert_ne!(
        world.prompt("review.2"),
        "",
        "the first review is made again"
    );
    assert_ne!(
        world.prompt("code-review.2"),
        "",
        "the second review is made again"
    );
    let asked = world.prompt("decision.2");
    assert!(asked.contains("#### 1. Same task problem"), "{asked}");
    assert!(!asked.contains("1. Task problem"), "{asked}");
    assert_eq!(world.prompt("decision.3"), "");
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn files_restored_in_a_second_pause_are_reviewed_once_more_and_then_judged() {
    let world = World::new();
    world.fake("work.1.sh", "echo broken > file; touch ok");
    for n in 1..=3 {
        world.fake(
            &format!("review.{n}.json"),
            &format!(r#"{{"blockers":[{}]}}"#, problem("Task problem")),
        );
    }
    world.fake("decision.1.sh", "touch \"$FAKE/deciding.1\"; sleep 600");
    world.fake("decision.2.sh", "touch \"$FAKE/deciding.2\"; sleep 600");
    world.fake("decision.3.json", DISMISS);
    world.ok(&["add", "Make a file"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("deciding.1");
    world.ok(&["stop"]);
    finish(&world);
    std::fs::write(world.path("toy/file"), "mended\n").unwrap();
    world.ok(&["run", "--detach"]);
    world.until_exists("deciding.2");
    world.ok(&["stop"]);
    finish(&world);
    std::fs::write(world.path("toy/file"), "broken\n").unwrap();
    world.ok(&["run"]);
    for reviewer in [
        "review",
        "code-review",
        "architecture-review",
        "tests-review",
    ] {
        assert_ne!(world.prompt(&format!("{reviewer}.3")), "", "{reviewer}");
        assert_eq!(world.prompt(&format!("{reviewer}.4")), "", "{reviewer}");
    }
    assert!(world.prompt("decision.3").contains("1. Task problem"));
    assert_eq!(world.prompt("decision.4"), "");
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn a_stopped_check_that_restores_a_file_is_no_change_by_hand() {
    // The second run of the check, after the review, holds a temporary value until it is
    // stopped; the third puts the original back. Its count is kept inside .git.
    let check = "n=$(cat .git/runs 2>/dev/null || echo 0); n=$((n+1)); echo $n > .git/runs; \
                 if [ $n = 2 ]; then echo temporary > setting; touch ../fake/checking; sleep 600; fi; \
                 echo original > setting; test -f ok";
    let world = World::with_exact_checks(check, "test -f ok");
    let workflow = world.ok(&["files", "show", "workflows/end-to-end.yaml"]);
    let stamped = workflow.replace(
        "  - id: decide\n",
        "  - id: stamp\n    check: focused\n    fail: fix\n  - id: decide\n",
    );
    assert_ne!(stamped, workflow);
    std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
    std::fs::write(world.path("mk4/workflows/end-to-end.yaml"), stamped).unwrap();
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "review.1.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("Task problem")),
    );
    world.fake("decision.1.json", DISMISS);
    world.ok(&["add", "Make a file"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("checking");
    world.ok(&["stop"]);
    finish(&world);
    world.ok(&["run"]);
    assert!(world.prompt("decision.1").contains("1. Task problem"));
    assert_eq!(
        world.prompt("review.2"),
        "",
        "nobody changed anything by hand"
    );
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn a_check_that_changes_files_after_the_review_does_not_send_it_round_again() {
    let world = World::with_exact_checks("echo run >> build.log; test -f ok", "test -f ok");
    let workflow = world.ok(&["files", "show", "workflows/end-to-end.yaml"]);
    let stamped = workflow.replace(
        "  - id: decide\n",
        "  - id: stamp\n    check: focused\n    fail: fix\n  - id: decide\n",
    );
    assert_ne!(stamped, workflow);
    std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
    std::fs::write(world.path("mk4/workflows/end-to-end.yaml"), stamped).unwrap();
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "review.1.json",
        &format!(r#"{{"blockers":[{}]}}"#, problem("Task problem")),
    );
    world.fake("decision.1.json", DISMISS);
    world.ok(&["add", "Make a file"]);
    world.ok(&["run"]);
    assert!(world.prompt("decision.1").contains("1. Task problem"));
    assert_eq!(world.prompt("review.2"), "", "one review is enough");
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn the_lead_takes_up_only_faults_of_the_owners_tasks_by_itself() {
    let world = World::new();
    let follow_up = |title: &str, why: &str, caused: bool| {
        format!(
            r#"{{"title":"{title}","why":"{why}","who":"Everyone.","if_skipped":"They search.","advice":"Do it.","technical":"src","complexity":"S","caused_by_task":{caused}}}"#
        )
    };
    let report = |items: &[String]| format!(r#"{{"follow_ups":[{}]}}"#, items.join(","));
    world.fake(
        "report.1.json",
        &report(&[
            follow_up("First", "People lose track.", true),
            follow_up("No reason", " ", true),
            follow_up("Older trouble", "It was always slow.", false),
        ]),
    );
    world.fake(
        "report.2.json",
        &report(&[follow_up("Second", "It broke again.", true)]),
    );
    world.fake("work.1.sh", "touch ok");
    world.fake("work.2.sh", "echo 2 > two");
    world.fake(
        "groom.1.json",
        r#"{"items":[{"id":2,"action":"promote","reason":"Worth it."},{"id":3,"action":"promote","reason":"Why not."}]}"#,
    );
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    let asked = world.prompt("groom.1");
    assert!(asked.contains("People lose track."), "{asked}");
    assert!(!asked.contains("Older trouble"), "{asked}");
    let first = world.ok(&["show", "2"]);
    assert!(
        first.contains("done") && first.contains("A fault in the result of #1."),
        "{first}"
    );
    let older = world.ok(&["show", "3"]);
    assert!(
        older.contains("incoming") && older.contains("Found during #1."),
        "an older problem waits for the owner: {older}"
    );
    assert!(
        world.ok(&["show", "4"]).contains("incoming"),
        "the Lead must not feed itself"
    );
    assert_eq!(world.prompt("groom.2"), "", "nothing it may take up");
    assert!(
        world.refused(&["show", "5"]).contains("no task #5"),
        "a follow-up without a reason"
    );
    world.ok(&["cancel", "4", "Not needed"]);
    world.fake("work.3.sh", "echo 3 > three");
    world.ok(&["add", "Another"]);
    world.ok(&["run"]);
    assert!(world.prompt("report.3").contains("- Second: Not needed"));
}

#[test]
fn edge_cases_wait_in_incoming_until_the_owner_approves_them() {
    let world = World::new();
    let item = |title: &str, caused: bool| {
        format!(
            r#"{{"title":"{title}","why":"It breaks.","who":"Someone who edits the file by hand.","if_skipped":"It stays.","advice":"Do it.","technical":"src","complexity":"S","caused_by_task":{caused}}}"#
        )
    };
    world.fake(
        "review.1.json",
        r#"{"follow_ups":[{"title":"Crash after a hand edit","location":"a","impact":"Only a hand-edited file leads to it."}]}"#,
    );
    world.fake(
        "report.1.json",
        &format!(
            r#"{{"follow_ups":[{},{}],"edge_cases":[{},{},{}]}}"#,
            item("First fault", true),
            item("Older trouble", false),
            item("Crash after a hand edit", true),
            item("Lost line at midnight", true),
            item("Odd shell", false),
        ),
    );
    // The Lead tries to take up an edge case its task caused.
    world.fake(
        "groom.1.json",
        r#"{"items":[{"id":2,"action":"promote","reason":"A fault."},{"id":4,"action":"promote","reason":"Caused by #1."}]}"#,
    );
    world.fake("work.1.sh", "touch ok");
    world.fake("work.2.sh", "echo 2 > two");
    world.ok(&["add", "Start"]);
    world.ok(&["run"]);
    assert!(
        world
            .prompt("review.1")
            .contains("every edge case you can show")
    );
    let report = world.prompt("report.1");
    assert!(
        report.contains("Crash after a hand edit")
            && report.contains("How it affects them: Only a hand-edited file leads to it.")
            && report.contains("## Edge cases"),
        "{report}"
    );
    let groom = world.prompt("groom.1");
    assert!(groom.contains("First fault"), "{groom}");
    assert!(
        !groom.contains("hand edit") && !groom.contains("midnight"),
        "{groom}"
    );
    assert!(world.ok(&["show", "2"]).contains("done"));
    // Two follow-ups take the whole cap, and every edge case is still there.
    for id in ["4", "5", "6"] {
        let shown = world.ok(&["show", id]);
        assert!(
            shown.contains("incoming") && shown.contains("Only you can approve it."),
            "{shown}"
        );
    }
    assert!(
        world
            .ok(&["show", "4"])
            .contains("A rare case in the result of #1")
    );
    // With the queue empty, nothing takes them up.
    assert!(world.ok(&["show", "3"]).contains("incoming"));
    world.ok(&["run"]);
    assert_eq!(world.prompt("groom.2"), "");
    assert_eq!(world.prompt("work.3"), "");
    assert!(world.ok(&["show", "4"]).contains("incoming"));
    // The owner rejects one and approves another.
    world.ok(&["cancel", "6", "Not needed"]);
    world.ok(&["promote", "5"]);
    world.fake("work.3.sh", "echo 3 > three");
    world.ok(&["run"]);
    assert!(world.ok(&["show", "5"]).contains("done"));
    let next = world.prompt("report.3");
    assert!(next.contains("- Odd shell: Not needed"), "{next}");
    assert!(next.contains("#4 Crash after a hand edit"), "{next}");
}

#[test]
fn a_rare_case_the_lead_advises_to_leave_stays_with_the_task_and_is_not_filed_again() {
    let world = World::new();
    let left = "A name typed in an odd shell shows wrong colours; left because nobody is expected to meet it.";
    // The Lead breaks the line before its reason: it stays one limit.
    let returned = left.replace("; left", ";\\n  left");
    world.fake(
        "review.1.json",
        r#"{"follow_ups":[{"title":"Lost note after a power cut","location":"a","impact":"The note is gone."},
            {"title":"Wrong colours in an odd shell","location":"b","impact":"It looks odd."}]}"#,
    );
    world.fake(
        "report.1.json",
        &format!(
            r#"{{"edge_cases":[{{"title":"Lost note after a power cut","why":"The note you wrote is lost.","who":"A power cut while it saves.","if_skipped":"Notes go missing.","advice":"Do it.","technical":"src","complexity":"S","caused_by_task":true}}],
            "known_limits":["{returned}"]}}"#
        ),
    );
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Notes"]);
    world.ok(&["run"]);
    let report = world.prompt("report.1");
    assert!(
        report.contains("Never file one whose advice is to leave it")
            && report.contains("known_limits")
            && !report.contains("File every edge case")
            && !report.contains("it belongs in edge_cases"),
        "{report}"
    );
    assert!(world.ok(&["status"]).contains("1 in Incoming"));
    assert!(world.ok(&["show", "2"]).contains("incoming"));
    let delivered = world.ok(&["show", "1"]);
    assert!(
        delivered.contains(&format!("Known limits\n- {left}")),
        "{delivered}"
    );
    // A later task meets the same case: the Lead is told it is known, and records nothing new.
    world.fake(
        "review.2.json",
        r#"{"follow_ups":[{"title":"Wrong colours in an odd shell","location":"b","impact":"It looks odd."}]}"#,
    );
    world.fake("work.2.sh", "echo 2 > two");
    world.ok(&["add", "More notes"]);
    world.ok(&["run"]);
    let again = world.prompt("report.2");
    assert!(
        again.contains(&format!("### Known limits so far\n- #1: {left}")),
        "{again}"
    );
    assert!(world.ok(&["status"]).contains("1 in Incoming"));
    let later = world.ok(&["show", "3"]);
    assert!(
        later.contains("done") && !later.contains("Known limits"),
        "{later}"
    );
    // The export carries it.
    let file = world.path("notes.tar.gz");
    let file = file.to_str().unwrap();
    world.ok(&["export", file]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    world.ok(&["import", file, world.path("moved").to_str().unwrap()]);
    let moved = world.ok(&["-p", "moved", "show", "1"]);
    assert!(moved.contains(&format!("- {left}")), "{moved}");
}

#[test]
fn newer_work_on_the_base_branch_is_merged_and_checked_before_delivery() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok; echo mine > shared.txt");
    world.fake(
        "review.1.sh",
        "cd ../other && git pull -q && echo theirs > shared.txt && git add -A && git commit -qm Other && git push -q",
    );
    world.fake("work.2.sh", "printf 'theirs\\nmine\\n' > shared.txt");
    world.ok(&["add", "Share"]);
    world.ok(&["run"]);
    assert!(
        world.prompt("work.2").contains("shared.txt"),
        "{}",
        world.ok(&["show", "1"])
    );
    assert_eq!(
        world.published("shared.txt").as_deref(),
        Some("theirs\nmine\n")
    );
    assert_eq!(
        world.git("origin.git", &["rev-list", "--count", "main"]),
        "3"
    );
}

#[test]
fn an_edited_prompt_is_what_the_agent_gets() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    let editor = world.path("bin/editor");
    std::fs::write(
        &editor,
        "#!/bin/sh\necho 'Speak like a pirate. {{title}}' > \"$1\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    world.ok(&["files", "edit", "prompts/developer-implement.md"]);
    world.ok(&["add", "Sail"]);
    world.ok(&["run"]);
    assert_eq!(
        world.prompt("work.1"),
        "session=None\nSpeak like a pirate. Sail\n"
    );
    std::fs::write(&editor, "#!/bin/sh\necho '{{nonsense}}' > \"$1\"\n").unwrap();
    assert!(
        world
            .refused(&["files", "edit", "prompts/review-task.md"])
            .contains("nonsense")
    );
    world.ok(&["files", "reset", "prompts/developer-implement.md"]);
    assert!(
        world
            .ok(&["files", "show", "prompts/developer-implement.md"])
            .contains("You are the developer.")
    );
}

#[test]
fn prompt_edits_keep_their_starting_point_across_upgrades_and_moves() {
    use sha2::{Digest, Sha256};
    let world = World::new();
    let name = "prompts/developer-implement.md";
    let original = world.ok(&["files", "show", name]);
    let hash = |text: &str| {
        Sha256::digest(text.as_bytes())
            .iter()
            .take(6)
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let shared = world.path("mk4/prompts/developer-implement.md.base");
    let own = world.path("mk4/projects/toy/prompts/developer-implement.md.base");
    let editor = world.path("bin/editor");
    std::fs::write(&editor, "#!/bin/sh\necho 'Build {{title}}.' > \"$1\"\n").unwrap();
    std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let changed = "Built-in prompt changed since this edit";
    let listed = |text: String| {
        text.lines()
            .find(|line| line.starts_with(name))
            .unwrap()
            .to_owned()
    };
    world.ok(&["files", "edit", name]);
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), hash(&original));
    assert!(!listed(world.ok(&["files"])).contains(changed));
    // The fingerprint an earlier release would have saved for its different built-in text.
    let old = hash(&format!("{original}An earlier instruction.\n"));
    std::fs::write(&shared, &old).unwrap();
    assert!(listed(world.ok(&["files"])).contains(changed));
    assert_eq!(world.ok(&["files", "show", name]), "Build {{title}}.\n");
    std::fs::write(&editor, "#!/bin/sh\necho 'Only here {{title}}.' > \"$1\"\n").unwrap();
    world.ok(&["files", "edit", "--here", name]);
    assert_eq!(std::fs::read_to_string(&own).unwrap(), old);
    assert!(listed(world.ok(&["files"])).contains(changed));
    let archive = world.path("prompt.tar.gz");
    world.ok(&["export", archive.to_str().unwrap()]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    world.there(&[
        "import",
        archive.to_str().unwrap(),
        world.path("moved").to_str().unwrap(),
    ]);
    assert!(listed(world.there(&["files"])).contains(changed));
    assert_eq!(
        world.there(&["files", "show", name]),
        "Only here {{title}}.\n"
    );
    world.there(&["files", "reset", name]);
    assert!(listed(world.there(&["files"])).contains(changed));
    assert_eq!(world.there(&["files", "show", name]), "Build {{title}}.\n");
    world.there(&["files", "reset", name]);
    assert!(!listed(world.there(&["files"])).contains(changed));
    assert_eq!(world.there(&["files", "show", name]), original);
    world.ok(&["files", "reset", name]);
    assert!(!own.exists());
    assert!(listed(world.ok(&["files"])).contains(changed));
    // A legacy edit has no recorded starting point. It cannot be silently declared current.
    std::fs::remove_file(&shared).unwrap();
    let unknown = "Original built-in prompt unknown";
    let tracked_change = "Built-in prompt changed since tracking began (original unknown)";
    assert!(listed(world.ok(&["files"])).contains(unknown));
    let observed = format!("observed:{}", hash(&original));
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), observed);
    std::fs::write(&editor, "#!/bin/sh\necho 'Legacy {{title}}.' > \"$1\"\n").unwrap();
    world.ok(&["files", "edit", name]);
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), observed);
    // An upgrade after tracking began changes the built-in again. Keep the first observed
    // fingerprint, even when listing or editing after the upgrade.
    let observed_old = format!("observed:{old}");
    std::fs::write(&shared, &observed_old).unwrap();
    assert!(listed(world.ok(&["files"])).contains(tracked_change));
    assert_eq!(world.ok(&["files", "show", name]), "Legacy {{title}}.\n");
    std::fs::write(
        &editor,
        "#!/bin/sh\necho 'Still legacy {{title}}.' > \"$1\"\n",
    )
    .unwrap();
    world.ok(&["files", "edit", "--here", name]);
    assert_eq!(std::fs::read_to_string(&own).unwrap(), observed_old);
    assert!(listed(world.ok(&["files"])).contains(tracked_change));
    let archive = world.path("legacy.tar.gz");
    world.ok(&["export", archive.to_str().unwrap()]);
    world.there(&[
        "import",
        archive.to_str().unwrap(),
        world.path("moved").to_str().unwrap(),
        "--name",
        "legacy",
    ]);
    assert!(listed(world.there(&["-p", "legacy", "files"])).contains(tracked_change));
    world.there(&["-p", "legacy", "files", "reset", name]);
    assert!(listed(world.there(&["-p", "legacy", "files"])).contains(tracked_change));
    // Before tracking, archives had the same prompt copies without any fingerprints.
    let repacked = world.command("sh", ".").args(["-c",
        "mkdir old-prompts && tar -xzf legacy.tar.gz -C old-prompts && \
         find old-prompts -name '*.md.base' -delete && tar -czf old-prompts.tar.gz -C old-prompts ."
    ]).status().unwrap();
    assert!(repacked.success());
    world.there(&[
        "import",
        world.path("old-prompts.tar.gz").to_str().unwrap(),
        world.path("moved").to_str().unwrap(),
        "--name",
        "old",
    ]);
    let old_own = world.path(&format!("mk4-there/projects/old/{name}.base"));
    let old_shared = world.path(&format!("mk4-there/projects/old/inherited/{name}.base"));
    assert!(!old_own.exists() && !old_shared.exists());
    assert!(listed(world.there(&["-p", "old", "files"])).contains(unknown));
    assert_eq!(std::fs::read_to_string(&old_own).unwrap(), observed);
    assert!(!old_shared.exists());
    world.there(&["-p", "old", "files", "reset", name]);
    assert!(listed(world.there(&["-p", "old", "files"])).contains(unknown));
    assert_eq!(std::fs::read_to_string(&old_shared).unwrap(), observed);
    world.ok(&["files", "reset", name]);
    assert!(listed(world.ok(&["files"])).contains(tracked_change));
    world.ok(&["files", "reset", name]);
    world.ok(&["files", "edit", name]);
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), hash(&original));
    assert!(!listed(world.ok(&["files"])).contains(changed));
}

#[test]
fn prompt_changes_can_be_taken_in_without_resetting_any_copy() {
    let world = World::new();
    let name = "prompts/developer-implement.md";
    let built_in = world.ok(&["files", "show", name]);
    let editor = world.path("bin/editor");
    std::fs::write(&editor, "#!/bin/sh\necho 'Build {{title}}.' > \"$1\"\n").unwrap();
    std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    world.ok(&["files", "edit", name]);
    let shared = world.path(&format!("mk4/{name}.base"));
    let current = std::fs::read_to_string(&shared).unwrap();
    let old = "0123456789ab";
    std::fs::write(&shared, old).unwrap();
    std::fs::write(&editor, "#!/bin/sh\necho 'Only here {{title}}.' > \"$1\"\n").unwrap();
    world.ok(&["files", "edit", "--here", name]);
    let own = world.path(&format!("mk4/projects/toy/{name}.base"));
    let changed = "Built-in prompt changed since this edit";
    assert!(world.ok(&["files"]).contains(changed));
    assert_eq!(world.ok(&["files", "built-in", name]), built_in);
    assert_eq!(world.ok(&["files", "show", name]), "Only here {{title}}.\n");
    assert_eq!(std::fs::read_to_string(&own).unwrap(), old);

    world.ok(&["files", "taken-in", name]);
    assert!(!world.ok(&["files"]).contains(changed));
    assert_eq!(world.ok(&["files", "show", name]), "Only here {{title}}.\n");
    assert_eq!(std::fs::read_to_string(&own).unwrap(), current);
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), old);

    let archive = world.path("prompt.tar.gz");
    world.ok(&["export", archive.to_str().unwrap()]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    world.there(&[
        "import",
        archive.to_str().unwrap(),
        world.path("moved").to_str().unwrap(),
    ]);
    assert!(!world.there(&["files"]).contains(changed));
    world.there(&["files", "reset", name]);
    assert!(world.there(&["files"]).contains(changed));
    assert_eq!(world.there(&["files", "built-in", name]), built_in);
    world.there(&["files", "taken-in", name]);
    assert!(!world.there(&["files"]).contains(changed));
    assert_eq!(world.there(&["files", "show", name]), "Build {{title}}.\n");
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), old);

    world.ok(&["files", "reset", name]);
    assert!(world.ok(&["files"]).contains(changed));
    world.ok(&["files", "taken-in", name]);
    assert!(!world.ok(&["files"]).contains(changed));
    assert_eq!(world.ok(&["files", "show", name]), "Build {{title}}.\n");
    // A later upgrade still warns, and a legacy copy can explicitly be brought up to date.
    std::fs::write(&shared, format!("observed:{old}")).unwrap();
    assert!(
        world
            .ok(&["files"])
            .contains("Built-in prompt changed since tracking began")
    );
    world.ok(&["files", "taken-in", name]);
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), current);
    assert!(!world.ok(&["files"]).contains("Built-in prompt changed"));
    world.ok(&["add", "Sail"]);
    world.ok(&["run"]);
    assert_eq!(world.prompt("work.1"), "session=None\nBuild Sail.\n");

    world.ok(&["files", "reset", name]);
    world.refused(&["files", "taken-in", name]);
    world.refused(&["files", "taken-in", "config.yaml"]);
    world.refused(&["files", "built-in", "prompts/nonexistent.md"]);
}

#[test]
fn a_readable_prompt_needs_no_writable_upgrade_history() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new();
    let name = "prompts/lead-report.md";
    let expected = "Keep the report short.\n";
    let all_settings = world.ok(&["files"]);
    let folder = world.path("mk4/prompts");
    let prompt = folder.join("lead-report.md");
    let base = folder.join("lead-report.md.base");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&prompt, expected).unwrap();
    let mode =
        |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o555);
    // The journey runs as the ordinary user, so the directory really is unwritable.
    let probe = folder.join("probe");
    let refused = std::fs::write(&probe, "test");
    if refused.is_ok() {
        std::fs::remove_file(probe).unwrap();
    }
    let shown = world.mk4(&["files", "show", name]);
    let listed = world.mk4(&["files"]);
    let archive = world.path("readable.tar.gz");
    let exported = world.mk4(&["export", archive.to_str().unwrap()]);
    let remaining = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    mode(0o755);
    assert_eq!(
        refused.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    for output in [&shown, &listed, &exported] {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(String::from_utf8_lossy(&shown.stdout), expected);
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert_eq!(
        listed,
        all_settings.replace(
            &format!("{name:38} default"),
            &format!("{name:38} edited — Original built-in prompt unknown"),
        )
    );
    assert!(archive.exists());
    assert_eq!(remaining, ["lead-report.md"]);
    assert!(!base.exists());
    assert!(
        world
            .ok(&["files"])
            .contains("Original built-in prompt unknown")
    );
    assert!(
        std::fs::read_to_string(&base)
            .unwrap()
            .starts_with("observed:")
    );

    // A transfer into another installation also leaves its unreadable history alone.
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let there = world.path("mk4-there/prompts");
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("lead-report.md"), expected).unwrap();
    std::fs::set_permissions(&there, std::fs::Permissions::from_mode(0o555)).unwrap();
    let imported = world
        .command(env!("CARGO_BIN_EXE_ktask-mk4"), "moved")
        .env("KTASK_MK4_HOME", world.path("mk4-there"))
        .args([
            "import",
            archive.to_str().unwrap(),
            world.path("moved").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    std::fs::set_permissions(&there, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    assert!(!there.join("lead-report.md.base").exists());
    assert_eq!(world.there(&["files", "show", name]), expected);

    // An unreadable shared record is optional, just as a missing one is.
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o000)).unwrap();
    let shown = world.mk4(&["files", "show", name]);
    let listed = world.mk4(&["files"]);
    let archive = world.path("unreadable-records.tar.gz");
    let exported = world.mk4(&["export", archive.to_str().unwrap()]);
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o644)).unwrap();
    for output in [&shown, &listed, &exported] {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(String::from_utf8_lossy(&shown.stdout), expected);
    assert!(String::from_utf8_lossy(&listed.stdout).contains(&format!(
        "{name:38} edited — Original built-in prompt unknown"
    )));
}

#[test]
fn an_export_preserves_a_linked_prompts_folder_with_an_edit() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let world = World::new();
    let target = world.path("linked-prompts");
    let link = world.path("mk4/projects/toy/prompts");
    std::fs::create_dir(&target).unwrap();
    symlink(&target, &link).unwrap();
    let editor = world.path("bin/editor");
    std::fs::write(
        &editor,
        "#!/bin/sh\necho 'Keep the report short.' > \"$1\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
    let name = "prompts/lead-report.md";
    world.ok(&["files", "edit", "--here", name]);
    let record = target.join("lead-report.md.base");
    let base = std::fs::read_to_string(&record).unwrap();
    assert!(!base.is_empty());
    let archive = world.path("linked-prompts.tar.gz");
    world.ok(&["export", archive.to_str().unwrap()]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    world.there(&[
        "import",
        archive.to_str().unwrap(),
        world.path("moved").to_str().unwrap(),
    ]);
    let restored = world.path("mk4-there/projects/moved/prompts");
    assert_eq!(std::fs::read_link(&restored).unwrap(), target);
    assert_eq!(
        std::fs::read_to_string(restored.join("lead-report.md.base")).unwrap(),
        base
    );
    assert_eq!(
        world.there(&["files", "show", name]),
        "Keep the report short.\n"
    );
}

#[test]
fn an_export_preserves_an_inaccessible_link_in_prepared_tasks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let world = World::new();
    let target = world.path("unavailable-tasks");
    let folder = world.path("mk4/projects/toy/tasks");
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir(&folder).unwrap();
    symlink(&target, folder.join("extra")).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o000)).unwrap();
    let inaccessible = std::fs::read_dir(&target).err();
    let archive = world.path("linked-tasks.tar.gz");
    let exported = world.mk4(&["export", archive.to_str().unwrap()]);
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        inaccessible.unwrap().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let entries = world
        .command("tar", ".")
        .args(["-tvzf", archive.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(entries.status.success());
    let entries = String::from_utf8_lossy(&entries.stdout);
    assert!(
        entries.lines().any(|line| line.starts_with('l')
            && line.ends_with(&format!("tasks/extra -> {}", target.display()))),
        "{entries}"
    );
}

#[test]
fn a_disk_limit_that_no_disk_can_reach_is_refused_with_the_accepted_range() {
    let world = World::new();
    let range = "disk_limit_percent must be from 1 to 100, or 0 to turn the check off";
    let file = world.path("mk4/projects/toy/project.yaml");
    let good = std::fs::read_to_string(&file).unwrap();
    // Typed in the editor, it is not saved.
    let editor = world.path("bin/editor");
    std::fs::write(
        &editor,
        "#!/bin/sh\nsed -i 's/^disk_limit_percent: .*/disk_limit_percent: 175/' \"$1\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let why = world.refused(&["files", "edit", "project.yaml"]);
    assert!(why.contains(range) && why.contains("not 175"), "{why}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), good);
    // Written into the file by hand, it is named when the settings are read.
    for wrong in ["101", "175", "300", "-1"] {
        world.project_setting(
            "disk_limit_percent: 0",
            &format!("disk_limit_percent: {wrong}"),
        );
        let why = world.refused(&["run"]);
        assert!(
            why.contains("project.yaml is not valid")
                && why.contains(range)
                && why.contains(&format!("not {wrong}")),
            "{why}"
        );
        std::fs::write(&file, &good).unwrap();
    }
    for right in ["1", "100"] {
        world.project_setting(
            "disk_limit_percent: 0",
            &format!("disk_limit_percent: {right}"),
        );
        world.ok(&["status"]);
        std::fs::write(&file, &good).unwrap();
    }
}

#[test]
fn one_projects_mistyped_disk_limit_leaves_the_others_usable() {
    let world = World::new();
    let file = world.other_project(175);
    let why = format!(
        "{} is not valid: disk_limit_percent must be from 1 to 100, or 0 to turn the check off, not 175",
        file.display()
    );
    let from = |folder: &str, command: &str| {
        let mut run = world.command(env!("CARGO_BIN_EXE_ktask-mk4"), folder);
        let output = run.arg(command).output().unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (
            output.status.success(),
            text(&output.stdout),
            text(&output.stderr),
        )
    };
    // The healthy project's folder works, and says which other one does not.
    let (done, out, err) = from("toy", "status");
    assert!(done && out.contains("toy: "), "{out}{err}");
    assert!(err.contains(&why), "{err}");
    let (done, out, err) = from("toy", "projects");
    assert!(done && out.starts_with("toy "), "{out}{err}");
    assert!(err.contains(&why), "{err}");
    let (done, _, err) = from("other", "status");
    assert!(
        !done && err.contains(&why) && err.contains("No project was found for this folder."),
        "{err}"
    );
}

#[test]
fn a_protected_test_changes_only_with_the_owners_approval() {
    let world = World::new();
    let settings = world.path("mk4/projects/toy/project.yaml");
    let text = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(
        &settings,
        text.replace("protected: []", "protected: [golden]"),
    )
    .unwrap();
    world.fake(
        "work.1.sh",
        "mkdir golden; echo old > golden/screen; touch ok",
    );
    world.ok(&["add", "First screen"]);
    world.ok(&["run"]);
    assert!(
        world
            .prompt("work.1")
            .contains("protects these files: golden.")
    );
    let talk = world.ok(&["discussion", "1"]);
    assert!(talk.contains("golden/screen"), "{talk}");
    assert_eq!(world.published("golden/screen"), None);
    world.ok(&["approve", "1"]);
    world.ok(&["run"]);
    assert_eq!(world.published("golden/screen").as_deref(), Some("old\n"));
    // A refusal counts like any other word of the owner: the Lead judges again.
    world.fake("work.2.sh", "echo new > golden/screen; echo 2 > two");
    world.fake("reply.1.json", r#"{"unblock":true}"#);
    world.fake(
        "decision.1.json",
        &format!(r#"{{"missing":[{}]}}"#, problem("The screen changed")),
    );
    world.fake("work.3.sh", "echo old > golden/screen");
    world.ok(&["add", "Second"]);
    world.ok(&["run"]);
    world.ok(&["say", "--task", "2", "The screen must stay as it is."]);
    world.ok(&["__reply"]);
    assert!(world.refused(&["approve", "2"]).contains("does not wait"));
    world.ok(&["run"]);
    assert!(
        world
            .prompt("decision.1")
            .contains("The screen must stay as it is.")
    );
    assert_eq!(world.published("golden/screen").as_deref(), Some("old\n"));
    assert!(world.published("two").is_some());
}

#[test]
fn old_logs_go_and_what_happened_stays() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.ok(&["add", "Long ago"]);
    world.ok(&["run"]);
    let logs = world.path("mk4/projects/toy/artifacts/task-1/00002-implement");
    assert!(logs.join("log.txt").exists());
    world.ok(&["run"]);
    assert!(logs.exists(), "a recent log stays");
    let db = rusqlite::Connection::open(world.path("mk4/projects/toy/project.db")).unwrap();
    db.execute("UPDATE steps SET finished = finished - 31 * 86400", [])
        .unwrap();
    world.ok(&["run"]);
    assert!(!logs.exists());
    assert!(world.ok(&["show", "1"]).contains("Work 1 is done."));
}

#[test]
fn messages_sent_quickly_are_answered_once() {
    let world = World::new();
    world.fake(
        "reply.1.sh",
        "while [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done",
    );
    world.ok(&["say", "One."]);
    world.began("reply.1");
    world.ok(&["say", "Two."]);
    world.fake("go", "");
    // Waits for the others, as they hold the lock until everything is answered.
    world.ok(&["__reply"]);
    assert!(world.prompt("reply.2").contains("Two."));
    let talk = world.ok(&["discussion"]);
    assert_eq!(talk.matches("Understood.").count(), 2, "{talk}");
}

#[test]
fn scheduled_tasks_come_back_after_enough_deliveries() {
    let world = World::new();
    let settings = world.path("mk4/projects/toy/project.yaml");
    let text = std::fs::read_to_string(&settings).unwrap();
    let with = |line: &str| text.replace("schedule: {}", &format!("schedule: {{{line}}}"));
    std::fs::write(&settings, with("simplify: now and then")).unwrap();
    assert!(world.refused(&["status"]).contains("every 20 tasks"));
    std::fs::write(&settings, with("simplify: every 2 tasks")).unwrap();
    world.fake("work.1.sh", "touch ok");
    world.fake("work.2.sh", "touch two");
    world.ok(&["add", "One"]);
    world.ok(&["run"]);
    assert!(world.refused(&["show", "2"]).contains("no task #2"));
    world.ok(&["add", "Two"]);
    world.ok(&["run"]);
    let shown = world.ok(&["show", "3"]);
    assert!(
        shown.contains("done") && shown.contains("project.yaml asks for it every 2 tasks."),
        "{shown}"
    );
    assert!(world.prompt("work.3").contains("without a user noticing"));
    assert!(world.refused(&["show", "4"]).contains("no task #4"));
    // Skipping an occurrence is not rejecting a suggestion: the Lead has nothing to learn.
    world.fake("work.4.sh", "touch three");
    world.fake("work.5.sh", "touch four");
    world.fake(
        "work.6.json",
        r#"{"result":"blocked","blocked_on":"A key."}"#,
    );
    world.ok(&["add", "Three"]);
    world.ok(&["add", "Four"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "6"]).contains("blocked"));
    world.ok(&["cancel", "6", "Not this time."]);
    world.fake("work.7.sh", "touch five");
    world.ok(&["add", "Five"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "7"]).contains("done"));
    assert_eq!(world.prompt("learn.1"), "");
    let added = world.ok(&["add", "--prepared", "performance"]);
    assert!(
        world
            .ok(&["show", added.trim().trim_start_matches('#')])
            .contains("Speed up what users wait for most")
    );
}

/// A report that files these suggestions: two follow-ups at most, the others as edge cases.
fn suggestions(titles: &[&str]) -> String {
    let item = |title: &&str| {
        format!(
            r#"{{"title":"{title}","why":"A user meets it.","who":"Some.","if_skipped":"It stays.","advice":"Fix it.","technical":"src","complexity":"S","caused_by_task":true}}"#
        )
    };
    let (follow_ups, edge_cases) = titles.split_at(titles.len().min(2));
    let list = |titles: &[&str]| titles.iter().map(item).collect::<Vec<_>>().join(",");
    format!(
        r#"{{"summary":"Done.","follow_ups":[{}],"edge_cases":[{}]}}"#,
        list(follow_ups),
        list(edge_cases)
    )
}

#[test]
fn the_statistics_and_the_export_say_how_many_suggestions_the_owner_rejects() {
    let world = World::new();
    // The developer files one while it works, the report two more.
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "work.1.json",
        &format!(r#"{{"environment":[{}]}}"#, printer_item("null")),
    );
    world.fake("report.1.json", &suggestions(&["Two", "Three"]));
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    // The owner takes up the one from the developer, rejects another and leaves the third.
    world.ok(&["promote", "2"]);
    world.ok(&["cancel", "3", "Not needed"]);
    let figures = [
        "Delivered              1",
        "Suggestions per task   3.0",
        "Suggestions you reject 50%",
        "Lead's own rejections  0%",
    ];
    let stats = world.ok(&["stats"]);
    for line in figures {
        assert!(stats.contains(line), "{line} is missing: {stats}");
    }
    // A database from before the upgrade knows who filed an item only from what the events say.
    let db = world.db();
    db.execute_batch("DROP INDEX tasks_filed_by; ALTER TABLE tasks DROP COLUMN filed_by")
        .unwrap();
    drop(db);
    let upgraded = world.ok(&["stats"]);
    for line in figures {
        assert!(upgraded.contains(line), "{line} is missing: {upgraded}");
    }
    // The same follows the project to another computer, and is told for other groups, too.
    let file = world.path("toy.tar.gz");
    let file = file.to_str().unwrap();
    world.ok(&["export", file]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let moved = world.path("moved");
    world.there(&["import", file, moved.to_str().unwrap(), "--name", "toy"]);
    for by in ["all", "workflow", "prompts", "model", "week"] {
        let here = world.ok(&["stats", by]);
        assert!(here.contains("Suggestions you reject 50%"), "{by}: {here}");
        let there = world.there(&["stats", by]);
        assert_eq!(
            stats_without_the_day(&there),
            stats_without_the_day(&here),
            "{by}"
        );
    }
}

#[test]
fn suggestions_are_compared_by_the_report_prompt_and_the_model_that_made_them() {
    let world = World::new();
    let rows = || -> Vec<(String, String)> {
        let stats = world.ok(&["stats", "report"]);
        let (_, groups) = stats.split_once("\n\n").unwrap();
        let mut rows: Vec<(String, String)> = Vec::new();
        for line in groups.lines() {
            match rows.last_mut() {
                Some((_, figures)) if line.starts_with(' ') => {
                    figures.push_str(line);
                    figures.push('\n');
                }
                _ => rows.push((line.into(), String::new())),
            }
        }
        rows
    };
    let figures = |per_task: &str, share: &str| {
        format!(
            "  Delivered              1\n  Suggestions per task   {per_task}\n  \
             Suggestions you reject {share}\n  Lead's own rejections  0%\n"
        )
    };
    // What the developer files is not the report's.
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "work.1.json",
        &format!(r#"{{"environment":[{}]}}"#, printer_item("null")),
    );
    world.fake("report.1.json", &suggestions(&["One", "Two"]));
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    world.ok(&["cancel", "2", "Not needed"]);
    world.ok(&["cancel", "3", "Not needed"]);
    world.ok(&["cancel", "4", "Not needed"]);
    let first = rows();
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].0.starts_with("lead-report:"), "{first:?}");
    assert_eq!(first[0].1, figures("2.0", "100%"));

    // The owner edits only the follow-up rule, which the report prompt includes.
    let rule = world.ok(&["files", "show", "prompts/part-follow-up-rule.md"]);
    std::fs::create_dir_all(world.path("mk4/prompts")).unwrap();
    std::fs::write(
        world.path("mk4/prompts/part-follow-up-rule.md"),
        rule + "\nSuggest only what many users meet.\n",
    )
    .unwrap();
    world.fake("work.2.sh", "touch two");
    world.fake("report.2.json", &suggestions(&["Three", "Four"]));
    world.ok(&["add", "Second"]);
    world.ok(&["run"]);
    world.ok(&["cancel", "6", "Not needed"]);
    world.ok(&["promote", "7"]);
    let second = rows();
    assert_eq!(second.len(), 2, "{second:?}");
    assert_eq!(second[1], first[0]);
    assert_ne!(second[0].0, first[0].0);
    assert_eq!(second[0].1, figures("2.0", "50%"));

    // Then only the Lead gets another model. The next task is the suggestion just taken up.
    let config = world.ok(&["files", "show", "config.yaml"]);
    let other = config.replace(
        "lead:     {provider: claude, model: claude-fable-5-2, effort: high}",
        "lead:     {provider: claude, model: another-model, effort: high}",
    );
    assert_ne!(other, config);
    std::fs::write(world.path("mk4/config.yaml"), other).unwrap();
    world.fake("work.3.sh", "touch three");
    world.fake("report.3.json", &suggestions(&["Five"]));
    world.ok(&["run"]);
    let third = rows();
    assert_eq!(third.len(), 3, "{third:?}");
    assert_eq!(third[1..], second[..]);
    let (prompt, model) = third[0].0.split_once(' ').unwrap();
    assert_eq!(model, "another-model high");
    assert!(second[0].0.starts_with(prompt), "{third:?}");
    assert_eq!(third[0].1, figures("1.0", "N/A"));
    // Tasks that closed within the same second keep that order.
    world
        .db()
        .execute("UPDATE tasks SET closed = 1 WHERE state = 'done'", [])
        .unwrap();
    assert_eq!(rows(), third);
}

#[test]
fn a_replacement_for_a_stopped_task_is_not_counted_as_its_later_reports_suggestion() {
    let world = World::new();
    // A workflow in which the Lead's last call comes right after the work.
    let solo = world.ok(&["files", "show", "workflows/solo.yaml"]);
    let asked = solo
        .replace("name: solo", "name: asked")
        .replace(
            "  - id: integrate\n",
            "  - id: ask\n    agent: lead\n    prompt: lead-final\n    output: final\n    fail: stop\n  - id: integrate\n",
        )
        .replace(
            "    pass: tidy\n",
            "    pass: report\n  - id: report\n    agent: lead\n    prompt: lead-report\n    output: report\n    pass: tidy\n",
        );
    std::fs::create_dir_all(world.path("mk4/workflows")).unwrap();
    std::fs::write(world.path("mk4/workflows/asked.yaml"), asked).unwrap();
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "final.1.json",
        r#"{"action":"stop","sentence":"Too big.","replacement":{"title":"Smaller","why":"A user meets it.","who":"Some.","if_skipped":"It stays.","advice":"Do it.","technical":"src","complexity":"S","caused_by_task":false}}"#,
    );
    world.fake(
        "final.2.json",
        r#"{"action":"accept","summary":"It works."}"#,
    );
    world.fake("report.1.json", &suggestions(&["One"]));
    world.ok(&["add", "First", "--workflow", "asked"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "2"]).contains("Smaller"));
    // The owner retries a day later. An older database tells the stop from the report only by
    // these times, which are whole seconds.
    world
        .db()
        .execute_batch(
            "UPDATE steps SET started = started - 86400, finished = finished - 86400;
             UPDATE tasks SET created = created - 86400, started = started - 86400;",
        )
        .unwrap();
    world.ok(&["cancel", "2", "Not needed"]);
    world.ok(&["retry", "1"]);
    world.ok(&["run"]);
    world.ok(&["promote", "3"]);
    let check = || {
        let all = world.ok(&["stats"]);
        assert!(all.contains("Suggestions per task   2.0"), "{all}");
        assert!(all.contains("Suggestions you reject 50%"), "{all}");
        let report = world.ok(&["stats", "report"]);
        assert!(report.contains("Suggestions per task   1.0"), "{report}");
        assert!(report.contains("Suggestions you reject 0%"), "{report}");
    };
    check();
    // A database from before the upgrade does not say which answer made a suggestion.
    let db = world.db();
    db.execute("ALTER TABLE tasks DROP COLUMN suggested_in", [])
        .unwrap();
    drop(db);
    check();
}

#[test]
fn the_leads_own_rejections_are_counted_apart_from_the_owners() {
    let world = World::new();
    world.fake("work.1.sh", "touch ok");
    world.fake(
        "report.1.json",
        &suggestions(&["One", "Two", "Three", "Four"]),
    );
    world.fake(
        "groom.1.json",
        r#"{"items":[{"id":2,"action":"reject","reason":"Too small."}]}"#,
    );
    world.ok(&["add", "First"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "2"]).contains("The Lead rejected it"));
    world.ok(&["cancel", "3", "Not needed"]);
    world.ok(&["promote", "4"]);
    let stats = world.ok(&["stats"]);
    for line in [
        "Suggestions per task   4.0",
        "Suggestions you reject 50%",
        "Lead's own rejections  25%",
    ] {
        assert!(stats.contains(line), "{line} is missing: {stats}");
    }
}

#[test]
fn an_exported_project_goes_on_in_another_place() {
    let world = World::new();
    world.fake("work.1.sh", "echo half > half; sleep 600");
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Long work"]);
    world.ok(&["run", "--detach"]);
    world.began("work.1");
    let file = world.path("toy.tar.gz");
    let file = file.to_str().unwrap();
    assert!(
        world
            .refused(&["export", file])
            .contains("Pause toy first.")
    );
    while !world.path("toy/half").exists() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    world.ok(&["pause"]);
    finish(&world);
    world.ok(&["export", file]);
    assert!(
        world
            .refused(&["export", file])
            .contains("cannot be created")
    );
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let moved = world.path("moved");
    let moved = moved.to_str().unwrap();
    assert!(
        world
            .refused(&["import", "toy/README.md", moved])
            .contains("cannot be read")
    );
    assert!(
        world
            .refused(&[
                "import",
                world.path("toy/README.md").to_str().unwrap(),
                moved
            ])
            .contains("is not an exported ktask-mk4 project")
    );
    // One whose limit no disk can reach, as an earlier version let it be written, takes no name.
    let mistyped = world.archive_with_disk_limit(file, 175);
    let why = world.refused(&["import", &mistyped, moved]);
    let range = "disk_limit_percent must be from 1 to 100, or 0 to turn the check off, not 175";
    assert!(
        why.contains(&format!("The archive's project.yaml is not valid: {range}")),
        "{why}"
    );
    let listed = world.ok(&["projects"]);
    assert!(
        listed.starts_with("toy ") && listed.lines().count() == 1,
        "{listed}"
    );
    world.ok(&["import", file, moved]);
    assert!(
        world
            .ok(&["-p", "moved", "status"])
            .contains("Paused at #1.")
    );
    // A backup before the first Run there has the unfinished work too, also without origin.
    let work = world.git("toy", &["rev-parse", "ktask-mk4/task-1"]);
    let again = world.path("again.tar.gz");
    let again = again.to_str().unwrap();
    std::fs::rename(world.path("origin.git"), world.path("unreachable")).unwrap();
    world.ok(&["-p", "moved", "export", again]);
    std::fs::rename(world.path("unreachable"), world.path("origin.git")).unwrap();
    assert_eq!(world.git("moved", &["rev-parse", "ktask-mk4/task-1"]), work);
    world.git(".", &["clone", "--quiet", "origin.git", "again"]);
    world.ok(&["import", again, world.path("again").to_str().unwrap()]);
    world.ok(&["-p", "again", "run"]);
    assert_eq!(world.published("half").as_deref(), Some("half\n"));
    assert!(world.prompt("work.2").starts_with("session=None\n"));
    assert!(world.ok(&["-p", "again", "show", "1"]).contains("done"));
}

#[test]
fn everything_about_a_project_reaches_another_computer() {
    let world = World::new();
    let write = |file: &str, text: &str| {
        let file = world.path(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    // Settings for all projects, for this one, and one that this one has hidden.
    let solo = world.ok(&["files", "show", "workflows/solo.yaml"]);
    write("mk4/workflows/team/mine.yaml", &solo);
    write(
        "mk4/tasks/team/paint.md",
        "# Title\nPaint it\n\n# Goal\nMake it green\n",
    );
    let prompt = world.ok(&["files", "show", "prompts/developer-implement.md"]);
    write(
        "mk4/prompts/developer-implement.md",
        &format!("{prompt}\nFor everyone here.\n"),
    );
    write(
        "mk4/tasks/simplify.md",
        "# Title\nHidden\n\n# Goal\nNothing\n",
    );
    let own = world.ok(&["files", "show", "tasks/tests.md"]);
    write("mk4/projects/toy/tasks/simplify.md", &own);
    let config = world.ok(&["files", "show", "config.yaml"]);
    write(
        "mk4/projects/toy/config.yaml",
        &config.replace("keep_logs_days: 30", "keep_logs_days: 0"),
    );

    world.fake(
        "work.1.sh",
        "touch ok; echo seen > \"$(dirname \"$KTASK_MK4_MAILBOX\")/../artifacts/task-1/demo/seen.txt\"
         ktask-mk4 ask 'Which way?'",
    );
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ktask-mk4"), world.path("bin/ktask-mk4"))
        .unwrap();
    world.fake(
        "report.1.json",
        r#"{"memory_add":[{"section":"Decisions","text":"Keep it short."}]}"#,
    );
    world.ok(&["add", "Alpha", "--workflow", "team/mine"]);
    world.ok(&["run", "--detach"]);
    world.until(&["show", "1"], "#1    done");
    finish(&world);
    world.ok(&["verdict", "1", "accepted"]);
    world.ok(&["add", "Beta", "--workflow", "team/mine"]);
    world.ok(&["add", "Gamma", "--incoming"]);
    world.ok(&["say", "--task", "2", "Make it blue."]);
    world.until(&["discussion", "2"], "Understood.");
    write("mk4/projects/toy/runner.log", "A runner's last words\n");

    let file = world.path("toy.tar.gz");
    let file = file.to_str().unwrap();
    replied(&world);
    world.ok(&["export", file]);

    // The other computer has edits of its own for its projects.
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let review = world.ok(&["files", "show", "prompts/review-task.md"]);
    write(
        "mk4-there/prompts/review-task.md",
        &format!("{review}\nOnly there.\n"),
    );
    write("mk4-there/workflows/theirs.yaml", &solo);
    let other = world.path("other");
    world.there(&["init", other.to_str().unwrap()]);
    let before = world.there(&["-p", "other", "files"]);
    let moved = world.path("moved");
    let said = world.there(&["import", file, moved.to_str().unwrap(), "--name", "toy"]);
    assert_eq!(
        said,
        "toy is imported. Settings files that it keeps, because those for all projects here \
         are different: 6.\n"
    );
    assert_eq!(world.there(&["-p", "other", "files"]), before);

    for look in [
        &["status"][..],
        &["show", "1"],
        &["show", "2"],
        &["show", "3"],
        &["stats"],
        &["stats", "week"],
        &["discussion", "1"],
        &["discussion", "2"],
        &["files", "show", "memory.md"],
        &["files", "show", "config.yaml"],
        &["files", "show", "prompts/developer-implement.md"],
        &["files", "show", "prompts/review-task.md"],
        &["files", "show", "tasks/simplify.md"],
        &["files", "show", "workflows/team/mine.yaml"],
        &["files", "show", "tasks/team/paint.md"],
    ] {
        let (mut there, mut here) = (world.there(look), world.ok(look));
        if look[0] == "stats" {
            (there, here) = (stats_without_the_day(&there), stats_without_the_day(&here));
        }
        assert_eq!(there, here, "{look:?}");
    }
    let same = world
        .command("diff", ".")
        .args(["-r", "mk4/projects/toy", "mk4-there/projects/toy"])
        .args(["project.*", "*.lock", "tmp", "inherited"].map(|name| format!("--exclude={name}")))
        .output()
        .unwrap();
    let differ = String::from_utf8_lossy(&same.stdout).into_owned();
    assert!(same.status.success(), "{differ}");
    for kept in ["artifacts/task-1/demo/seen.txt", "runner.log", "mailbox"] {
        let kept = world.path("mk4-there/projects/toy").join(kept);
        assert!(kept.exists(), "{}", kept.display());
    }

    // The rest of the queue is done there, the way it would have been here.
    world.fake("work.2.sh", "echo blue > colour");
    world.there(&["run"]);
    assert_eq!(world.published("colour").as_deref(), Some("blue\n"));
    assert!(world.prompt("work.2").contains("For everyone here."));
    world.there(&["add", "--prepared", "team/paint"]);
    assert!(world.there(&["show", "4"]).contains("Make it green"));

    // A default of another version is part of what a project was set up with, too.
    let older = world.changed_archive(
        file,
        "inherited/workflows/solo.yaml",
        "s/limit: 5/limit: 4/",
    );
    world.there(&["import", &older, moved.to_str().unwrap(), "--name", "older"]);
    let kept = world.there(&["-p", "older", "files", "show", "workflows/solo.yaml"]);
    assert!(kept.contains("limit: 4") && solo.contains("limit: 5"));

    // What cannot be read is not left out in silence.
    let prompts = world.path("mk4/prompts");
    let mode = |mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(&prompts, mode).unwrap();
    };
    mode(0o000);
    let partial = world.path("partial.tar.gz");
    let refused = world.refused(&["export", partial.to_str().unwrap()]);
    mode(0o755);
    assert!(
        refused.contains(&format!("{} cannot be read", prompts.display())) && !partial.exists(),
        "{refused}"
    );

    let bare = world.path("bare.tar.gz");
    world.ok(&["export", "--no-logs", bare.to_str().unwrap()]);
    let listed = world
        .command("tar", ".")
        .args(["-tzf", bare.to_str().unwrap()])
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(
        listed.contains("project.db")
            && !listed.contains("artifacts")
            && !listed.contains("runner.log"),
        "{listed}"
    );
}

#[test]
fn a_reset_after_a_move_returns_to_the_shared_text_of_the_first_computer() {
    let world = World::new();
    let write = |file: &str, text: &str| {
        let file = world.path(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    let (solo, review, implement) = (
        "workflows/solo.yaml",
        "prompts/review-task.md",
        "prompts/developer-implement.md",
    );
    let text = world.ok(&["files", "show", solo]);
    let limit = |n: u8| text.replace("limit: 5", &format!("limit: {n}"));
    write("mk4/workflows/solo.yaml", &limit(4));
    write("mk4/projects/toy/workflows/solo.yaml", &limit(3));
    write("mk4-there/workflows/solo.yaml", &limit(2));
    // Only the default is behind this one, which the other computer has changed.
    let default = world.ok(&["files", "show", review]);
    write("mk4/projects/toy/prompts/review-task.md", "Be strict.\n");
    write("mk4-there/prompts/review-task.md", "Be quick.\n");
    write("mk4/prompts/developer-implement.md", "Build {{title}}.\n");
    // The shared settings leave a value to the program, which chose another one there.
    let config = world.ok(&["files", "show", "config.yaml"]);
    let shared = config.replace("\nkeep_logs_days: 30\n", "\n");
    assert_ne!(shared, config);
    write("mk4/config.yaml", &shared);
    let own = config.replace("keep_logs_days: 30", "keep_logs_days: 0");
    write("mk4/projects/toy/config.yaml", &own);
    let file = world.path("toy.tar.gz");
    world.ok(&["export", file.to_str().unwrap()]);
    let older = world.changed_archive(
        file.to_str().unwrap(),
        "effective/overridden/config.yaml",
        "s/^keep_logs_days: 30/keep_logs_days: 12/",
    );

    for folder in ["moved", "again"] {
        world.git(".", &["clone", "--quiet", "origin.git", folder]);
    }
    let folder = |name: &str| world.path(name).to_str().unwrap().to_owned();
    world.there(&["init", &folder("other")]);
    let others = || {
        ["config.yaml", solo, review, implement]
            .map(|name| world.there(&["-p", "other", "files", "show", name]))
    };
    let before = others();
    world.there(&["import", &older, &folder("moved"), "--name", "moved"]);
    // Moved once more before any reset, it still has both texts.
    let second = folder("second.tar.gz");
    world.there(&["-p", "moved", "export", &second]);
    world.there(&["import", &second, &folder("again"), "--name", "again"]);

    for project in ["moved", "again"] {
        let show = |name: &str| world.there(&["-p", project, "files", "show", name]);
        let reset = |name: &str| {
            world.there(&["-p", project, "files", "reset", name]);
            show(name)
        };
        assert_eq!(show(solo), limit(3));
        assert_eq!(reset(solo), limit(4));
        assert_eq!(show(review), "Be strict.\n");
        assert_eq!(reset(review), default);
        assert_eq!(show("config.yaml"), own);
        assert_eq!(
            reset("config.yaml"),
            format!("{shared}keep_logs_days: 12\n")
        );
        // The same for what the project changes only now.
        world
            .command("sh", "moved")
            .env("KTASK_MK4_HOME", world.path("mk4-there"))
            .env("EDITOR", "echo 'Only here: {{title}}.' >")
            .args(["-c", "\"$0\" -p \"$1\" files edit --here \"$2\""])
            .args([env!("CARGO_BIN_EXE_ktask-mk4"), project, implement])
            .status()
            .unwrap();
        assert_eq!(show(implement), "Only here: {{title}}.\n");
        assert_eq!(reset(implement), "Build {{title}}.\n");
        let listed = world.there(&["-p", project, "files"]);
        for name in ["config.yaml", solo, review, implement] {
            let notice = if name == implement {
                " — Original built-in prompt unknown"
            } else {
                ""
            };
            let line = format!("{name:38} imported{notice}");
            assert!(listed.lines().any(|l| l == line), "{listed}");
        }
        // One more gives up what came with the project.
        assert_eq!(reset(solo), limit(2));
    }
    assert_eq!(others(), before);
    // What a reset returned to is what the project works with.
    world.there(&["-p", "moved", "add", "Alpha", "--workflow", "solo"]);
    world.fake("work.1.sh", "touch ok");
    world.there(&["-p", "moved", "run"]);
    assert!(world.prompt("work.1").contains("Build Alpha."));
}

#[test]
fn a_reset_after_a_move_is_safe_from_later_edits_and_for_the_other_projects() {
    let world = World::new();
    let write = |file: &str, text: &str| {
        let file = world.path(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    let (solo, review, mine) = (
        "workflows/solo.yaml",
        "prompts/review-task.md",
        "workflows/mine.yaml",
    );
    let text = world.ok(&["files", "show", solo]);
    let default = world.ok(&["files", "show", review]);
    let limit = |n: u8| text.replace("limit: 5", &format!("limit: {n}"));
    // Both computers agree on everything for all projects when the project moves.
    let config = world.ok(&["files", "show", "config.yaml"]);
    for home in ["mk4", "mk4-there"] {
        write(&format!("{home}/config.yaml"), &config);
        write(&format!("{home}/workflows/solo.yaml"), &limit(4));
    }
    write("mk4/projects/toy/workflows/solo.yaml", &limit(3));
    write("mk4/projects/toy/prompts/review-task.md", "Be strict.\n");
    write("mk4/projects/toy/workflows/mine.yaml", &limit(3));
    let file = world.path("toy.tar.gz");
    let file = file.to_str().unwrap();
    world.ok(&["export", file]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let moved = world.path("moved");
    let said = world.there(&["import", file, moved.to_str().unwrap(), "--name", "toy"]);
    assert_eq!(said, "toy is imported.\n");

    // Only then the owner changes the texts for all projects there.
    write("mk4-there/workflows/solo.yaml", &limit(2));
    write("mk4-there/prompts/review-task.md", "Be quick.\n");
    write("mk4-there/workflows/mine.yaml", &limit(1));
    world.there(&["init", world.path("other").to_str().unwrap()]);
    let show = |project: &str, name: &str| world.there(&["-p", project, "files", "show", name]);
    let reset = |name: &str| world.there(&["-p", "toy", "files", "reset", name]);
    let others = || [solo, review, mine].map(|name| show("other", name));
    let before = others();
    for (name, original, shared) in [
        (solo, limit(4), limit(2)),
        (review, default, "Be quick.\n".into()),
    ] {
        let said = reset(name);
        assert!(
            said.contains("gives that up, for this project only."),
            "{said}"
        );
        assert_eq!(show("toy", name), original);
        let said = reset(name);
        assert!(said.contains("removes it for all of them."), "{said}");
        assert_eq!(show("toy", name), shared);
    }
    // Nothing was behind this one where it came from, so the first reset already says so.
    let said = reset(mine);
    assert!(said.contains("removes it for all of them."), "{said}");
    assert_eq!(others(), before);
    assert_eq!(
        reset(mine),
        "workflows/mine.yaml is removed. It has no default.\n"
    );
}

#[test]
fn settings_that_a_file_omits_stay_what_they_were_where_the_project_came_from() {
    let world = World::new();
    // As the owner wrote them before there was an operator or a limit for logs and disks.
    let without = |text: &str, omitted: &[&str]| -> String {
        let kept = text.lines().filter(|line| {
            !omitted
                .iter()
                .any(|name| line.trim_start().starts_with(name))
        });
        kept.map(|line| format!("{line}\n")).collect()
    };
    let full = world
        .ok(&["files", "show", "config.yaml"])
        .replace("tidy_above_mb: 100", "tidy_above_mb: 0");
    let old = without(&full, &["operator:", "keep_logs_days:"]);
    std::fs::write(world.path("mk4/config.yaml"), &old).unwrap();
    let settings = world.path("mk4/projects/toy/project.yaml");
    let project = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(&settings, without(&project, &["disk_limit_percent:"])).unwrap();
    world.ok(&["add", "Alpha"]);
    let file = world.path("toy.tar.gz");
    let file = file.to_str().unwrap();
    world.ok(&["export", file]);

    // Whoever reads the archive finds the owner's text, and the values it left out.
    let read = |name: &str| std::fs::read_to_string(world.path("repacked").join(name)).unwrap();
    let older = world.changed_archive(
        file,
        "effective/config.yaml",
        "s/claude-haiku-5-5/claude-haiku-4-5/; s/^keep_logs_days: 30/keep_logs_days: 12/",
    );
    assert_eq!(read("inherited/config.yaml"), old);
    let values = read("effective/config.yaml");
    assert!(
        values.contains("  operator:\n    provider: claude\n    model: claude-haiku-4-5\n")
            && values.contains("\nkeep_logs_days: 12\n"),
        "{values}"
    );
    assert!(read("effective/project.yaml").contains("\ndisk_limit_percent: 75\n"));

    // The same settings, written out in full here, need no file of the project's own.
    std::fs::create_dir(world.path("mk4-there")).unwrap();
    std::fs::write(world.path("mk4-there/config.yaml"), &full).unwrap();
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let moved = world.path("moved");
    let moved = moved.to_str().unwrap();
    assert_eq!(
        world.there(&["import", file, moved, "--name", "same"]),
        "same is imported.\n"
    );

    // A version with other defaults wrote this one. The owner's text stays; what it leaves to
    // the program is what it was there, here also for the disk.
    world.changed_archive(
        &older,
        "effective/project.yaml",
        "s/percent: 75/percent: 100/",
    );
    let said = world.there(&["import", &older, moved, "--name", "toy"]);
    assert!(said.ends_with("are different: 1.\n"), "{said}");
    let config = world.there(&["-p", "toy", "files", "show", "config.yaml"]);
    let operator = r#"  operator: {"provider":"claude","model":"claude-haiku-4-5","effort":null}"#;
    assert_eq!(
        config,
        old.replace("models:\n", &format!("models:\n{operator}\n")) + "keep_logs_days: 12\n"
    );
    let project = world.there(&["-p", "toy", "files", "show", "project.yaml"]);
    assert!(
        project.contains(&format!("root: \"{moved}\""))
            && project.ends_with("\ndisk_limit_percent: 100\n"),
        "{project}"
    );
    world.fake("work.1.sh", "touch ok");
    world.there(&["-p", "toy", "run"]);
    let db = rusqlite::Connection::open(world.path("mk4-there/projects/toy/project.db")).unwrap();
    let model: String = db
        .query_row(
            "SELECT model FROM steps WHERE prompt='operator-tidy'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(model, "claude-haiku-4-5");
}

#[test]
fn a_restored_setting_changes_no_other_one() {
    let check = r#"test -f ok && test "$FEATURE_FLAG" = TRUE"#;
    let world = World::with_checks(check, check);
    let config = world
        .ok(&["files", "show", "config.yaml"])
        .replace("environment:\n", "environment:\n  FEATURE_FLAG: TRUE\n")
        .replace("\nkeep_logs_days: 30\n", "\n")
        .replace(
            "  operator: {provider: claude, model: claude-haiku-5-5}\n",
            "",
        );
    assert!(!config.contains("operator:"), "{config}");
    assert!(config.contains("  FEATURE_FLAG: TRUE\n") && !config.contains("\nkeep_logs_days"));
    let ended = format!("{config}...\n");
    // Models on one line, where no line can be added for the one that is left out.
    let (before, rest) = config.split_once("models:\n").unwrap();
    let (_, after) = rest.split_once("\ndefault_workflow:").unwrap();
    let model = "{provider: claude, model: claude-opus-5-5}";
    let roles = ["lead", "reviewer", "S", "M", "L", "XL"].map(|role| format!("{role}: {model}"));
    let roles = roles.join(", ");
    let dense = format!("{before}models: {{{roles}}}\n\ndefault_workflow:{after}");
    world.ok(&["add", "Alpha"]);

    for (name, text) in [("ended", &ended), ("dense", &dense)] {
        std::fs::write(world.path("mk4/config.yaml"), text).unwrap();
        let file = world.path(&format!("{name}.tar.gz"));
        let file = file.to_str().unwrap();
        world.ok(&["export", file]);
        // As a version with other defaults would have written it.
        let older = world.changed_archive(
            file,
            "effective/config.yaml",
            "s/^keep_logs_days: 30/keep_logs_days: 12/; s/claude-haiku-5-5/claude-haiku-4-5/",
        );
        world.git(".", &["clone", "--quiet", "origin.git", name]);
        let folder = world.path(name);
        world.ok(&["import", &older, folder.to_str().unwrap()]);
        let restored = world.ok(&["-p", name, "files", "show", "config.yaml"]);
        assert!(restored.contains("\nkeep_logs_days: 12\n"), "{restored}");
        assert!(restored.contains("claude-haiku-4-5"), "{restored}");
        if name == "ended" {
            // Nothing but the two lines is new.
            let kept = restored
                .lines()
                .filter(|line| *line != "keep_logs_days: 12" && !line.contains("claude-haiku-4-5"));
            assert!(kept.eq(ended.lines()), "{restored}");
        }
    }
    // Both run the project's check, which wants the exact word.
    for (turn, name) in ["ended", "dense"].into_iter().enumerate() {
        world.fake(
            &format!("work.{}.sh", turn + 1),
            &format!("touch ok; echo {name} > {name}"),
        );
        world.ok(&["-p", name, "run"]);
        let shown = world.ok(&["-p", name, "show", "1"]);
        assert!(shown.contains("#1    done"), "{shown}");
    }
}

#[test]
fn an_export_and_an_answer_of_the_lead_wait_for_each_other() {
    let world = World::new();
    world.fake(
        "reply.1.sh",
        "while [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done",
    );
    world.ok(&["say", "First?"]);
    world.began("reply.1");
    let file = world.path("toy.tar.gz");
    let refused = world.refused(&["export", file.to_str().unwrap()]);
    assert!(
        refused.contains("The Lead is answering in Discussion. Export toy when it has finished."),
        "{refused}"
    );
    assert!(!file.exists());
    world.fake("go", "");
    world.until(&["discussion"], "Understood.");
    replied(&world);

    let (mut export, mut archive) = world.busy_export();
    world.ok(&["say", "Second?"]);
    assert_eq!(world.prompt("reply.2"), "");
    std::io::copy(&mut archive, &mut std::io::sink()).unwrap();
    assert!(export.wait().unwrap().success());
    world.began("reply.2");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while world.ok(&["discussion"]).matches("Understood.").count() < 2 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn an_export_need_not_wait_for_the_limit_that_an_answer_waits_for() {
    let world = World::new();
    world.limit("reply.1");
    world.ok(&["say", "Are you there?"]);
    world.began("reply.1");
    // The reply lets go of it once it only waits for its provider.
    std::fs::File::create(world.path("mk4/projects/toy/reply-work.lock"))
        .unwrap()
        .lock()
        .unwrap();
    let file = world.path("toy.tar.gz");
    world.ok(&["export", file.to_str().unwrap()]);
    world.git(".", &["clone", "--quiet", "origin.git", "moved"]);
    let moved = world.path("moved");
    world.ok(&["import", file.to_str().unwrap(), moved.to_str().unwrap()]);
    // Nobody has answered yet; here it goes on, there it goes with the next message.
    world.ok(&["check-limit"]);
    world.until(&["discussion"], "Understood.");
    let talk = world.ok(&["-p", "moved", "discussion"]);
    assert!(
        talk.contains("Are you there?") && !talk.contains("Understood."),
        "{talk}"
    );
    world.ok(&["-p", "moved", "say", "Hello?"]);
    world.until(&["-p", "moved", "discussion"], "Understood.");
    assert!(world.prompt("reply.3").contains("Are you there?"));
}

#[test]
fn a_limit_is_shown_as_waiting_and_checked_again_when_the_owner_asks() {
    let world = World::new();
    world.limit("work.1");
    world.limit("work.2");
    world.fake("work.3.sh", "touch ok");
    world.ok(&["add", "Patience"]);
    assert!(
        world
            .refused(&["check-limit"])
            .contains("Nothing waits for a limit.")
    );
    world.ok(&["run", "--detach"]);
    let status = world.until(
        &["status"],
        "#1 waits. The claude limit is reached for claude-",
    );
    assert!(status.contains("#1    waiting"), "{status}");
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("implement  waiting") && !shown.contains("running"),
        "{shown}"
    );
    // The limit still holds, so it waits again, in the same session.
    world.ok(&["check-limit"]);
    world.began("work.2");
    world.until(&["status"], "#1 waits.");
    world.ok(&["check-limit"]);
    world.began("work.3");
    assert!(
        world
            .prompt("work.3")
            .starts_with("session=work-session-1\n")
    );
    finish(&world);
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn another_model_goes_on_at_once_when_the_first_one_reached_its_limit() {
    let world = World::new();
    world.limit("work.1");
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "Switch"]);
    world.ok(&["run", "--detach"]);
    world.until(&["status"], "#1 waits.");
    world.setting(
        "M:  {provider: claude, model: claude-opus-5-5, effort: high}",
        "M:  {provider: claude, model: another-model}",
    );
    finish(&world);
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("done") && shown.contains("The owner chose another model, which goes on."),
        "{shown}"
    );
    // A new model has not read the old one's session, so it gets the whole task.
    let asked = world.prompt("work.2");
    assert!(
        asked.starts_with("session=None\n") && asked.contains("Switch"),
        "{asked}"
    );
}

#[test]
fn a_reply_that_waits_for_a_limit_neither_hides_nor_blocks_the_work() {
    let world = World::new();
    world.limit("reply.1");
    let ask = format!(
        "{} ask 'Which way?' > answer",
        env!("CARGO_BIN_EXE_ktask-mk4")
    );
    world.fake(
        "work.1.sh",
        &format!("while [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done; {ask}"),
    );
    world.fake("work.2.sh", &format!("{ask}; touch ok"));
    world.ok(&["add", "Talk"]);
    world.ok(&["say", "--task", "1", "How is it?"]);
    world.until(&["show", "1"], "reply      waiting");
    world.ok(&["run", "--detach"]);
    world.began("work.1");
    let status = world.ok(&["status"]);
    assert!(
        status.contains("Working on #1: implement.") && status.contains("#1    active"),
        "{status}"
    );
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("reply      waiting") && shown.contains("implement  running"),
        "{shown}"
    );
    // Now the developer needs the Lead, who still waits: so does the task, and Pause works.
    world.fake("go", "");
    world.until(&["status"], "#1 waits. The claude limit is reached");
    assert!(world.ok(&["show", "1"]).contains("implement  waiting"));
    world.ok(&["pause"]);
    finish(&world);
    assert!(world.ok(&["status"]).contains("#1    paused"));
    world.ok(&["run", "--detach"]);
    world.until(&["status"], "#1 waits.");
    world.ok(&["check-limit"]);
    finish(&world);
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("done") && !shown.contains("waiting"),
        "{shown}"
    );
    assert!(world.ok(&["discussion", "1"]).contains("Understood."));
    assert_eq!(
        world.published("answer").as_deref(),
        Some("Do it the simple way.\n")
    );
}

#[test]
fn a_crash_stays_a_crash_while_the_lead_replies_and_the_project_is_exported() {
    let world = World::new();
    world.limit("work.1");
    world.fake("work.2.sh", "touch ok");
    world.fake(
        "reply.1.sh",
        "while [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done",
    );
    world.ok(&["add", "Alpha"]);
    let mut runner = world.runner();
    world.until(&["status"], "#1 waits.");
    runner.kill().unwrap();
    runner.wait().unwrap();

    // The Lead answers meanwhile. Its reply runs; what the dead runner waited for does not.
    world.ok(&["say", "--task", "1", "What happened?"]);
    world.began("reply.1");
    let stopped = || {
        let status = world.ok(&["status"]);
        assert!(
            status.contains("toy: Stopped: The work on the queue ended unexpectedly")
                && status.contains("#1    stopped"),
            "{status}"
        );
        assert!(world.ok(&["projects"]).trim_end().ends_with(" stopped"));
    };
    stopped();
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("reply      running") && shown.contains("implement  interrupted"),
        "{shown}"
    );
    assert!(
        world
            .refused(&["check-limit"])
            .contains("Nothing waits for a limit.")
    );
    world.fake("go", "");
    world.until(&["discussion", "1"], "Understood.");

    let (mut export, mut archive) = world.busy_export();
    stopped();
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("implement  interrupted") && !shown.contains("running"),
        "{shown}"
    );
    // A Run asked for now is refused at once, and nothing of it waits.
    for run in [&["run", "--detach"][..], &["run"]] {
        let refused = world.refused(run);
        assert!(refused.contains("toy is being exported."), "{refused}");
    }
    world.ok(&["stop"]);
    std::io::copy(&mut archive, &mut std::io::sink()).unwrap();
    assert!(export.wait().unwrap().success());
    let status = world.ok(&["status"]);
    assert!(
        status.contains("toy: Ready. Run starts #1.") && status.contains("#1    ready"),
        "{status}"
    );
    world.ok(&["run"]);
    assert!(world.ok(&["show", "1"]).contains("#1    done"));
}

#[test]
fn a_workflow_step_named_reply_is_the_runners() {
    let world = World::new();
    world.name_the_developer_step_reply();
    world.limit("work.1");
    world.limit("work.2");
    world.fake(
        "reply.1.sh",
        "while [ ! -e \"$FAKE/go\" ]; do sleep 0.05; done",
    );
    world.ok(&["add", "Alpha"]);
    let mut runner = world.runner();
    world.until(&["status"], "#1 waits.");
    // No reply is under way, so it is the runner that can ask again. It does, and waits again.
    world.ok(&["check-limit"]);
    world.began("work.2");
    world.until(&["status"], "#1 waits.");
    runner.kill().unwrap();
    runner.wait().unwrap();

    world.ok(&["say", "--task", "1", "What happened?"]);
    world.began("reply.1");
    let status = world.ok(&["status"]);
    assert!(
        status.contains("toy: Stopped: ") && status.contains("#1    stopped"),
        "{status}"
    );
    let shown = world.ok(&["show", "1"]);
    let steps: Vec<&str> = shown.lines().filter(|l| l.contains(" reply ")).collect();
    assert!(
        steps.len() == 2 && steps[0].contains("interrupted") && steps[1].contains("running"),
        "{shown}"
    );
    assert!(
        world
            .refused(&["check-limit"])
            .contains("Nothing waits for a limit.")
    );
    world.fake("go", "");
    world.until(&["discussion", "1"], "Understood.");
}

#[test]
fn what_version_0_8_0_recorded_reads_as_a_crash_or_a_pause_after_the_upgrade() {
    let world = World::new();
    world.name_the_developer_step_reply();
    world.fake("work.1.sh", "touch ok");
    let stopped = |when: &str| {
        let status = world.ok(&["status"]);
        assert!(
            status.contains("toy: Stopped: The work on the queue ended unexpectedly")
                && status.contains("#1    stopped"),
            "{when}: {status}"
        );
    };
    // The runner died, and nothing has looked since.
    world.left_by(include_str!("fixtures/0.8.0/died.sql"));
    stopped("died");
    // The owner asked about it first, and the reply closed the step the runner died in.
    world.left_by(include_str!("fixtures/0.8.0/died-asked.sql"));
    stopped("asked");
    stopped("looked again");
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("reply      interrupted") && !shown.contains("running"),
        "{shown}"
    );
    // A pause in the same step, after that crash, is a pause.
    world.left_by(include_str!("fixtures/0.8.0/paused.sql"));
    for _ in 0..2 {
        let status = world.ok(&["status"]);
        assert!(
            status.contains("toy: Paused at #1.") && status.contains("#1    paused"),
            "{status}"
        );
    }
    // Stop settles a crash, also as the first thing asked of the new version.
    world.left_by(include_str!("fixtures/0.8.0/died-asked.sql"));
    world.ok(&["stop"]);
    let status = world.ok(&["status"]);
    assert!(
        status.contains("toy: Ready. Run starts #1.") && status.contains("#1    ready"),
        "{status}"
    );
    world.ok(&["run"]);
    assert!(world.ok(&["show", "1"]).contains("#1    done"));
}

/// Waits for the background runner to release its lock.
fn finish(world: &World) {
    std::fs::File::create(world.path("mk4/projects/toy/runner.lock"))
        .unwrap()
        .lock()
        .unwrap();
}

/// Waits until the process that replied has ended, a moment after its answer can be read.
fn replied(world: &World) {
    std::fs::File::create(world.path("mk4/projects/toy/reply.lock"))
        .unwrap()
        .lock()
        .unwrap();
}

/// A database as the old ktask keeps it, with the tables and columns the migration reads.
fn old_ktask(world: &World, root: &str) -> std::path::PathBuf {
    let file = world.path("old.sqlite3");
    if file.exists() {
        return file;
    }
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch(
        "CREATE TABLE projects (id INTEGER PRIMARY KEY, name TEXT, root_path BLOB);
         CREATE TABLE tasks (id INTEGER PRIMARY KEY, project_id INTEGER, lifecycle TEXT,
           origin TEXT, origin_task_id INTEGER, order_key TEXT);
         CREATE TABLE task_revisions (task_id INTEGER, revision INTEGER, title TEXT, goal TEXT);
         CREATE TABLE acceptance_criteria (task_id INTEGER, revision INTEGER, ordinal INTEGER,
           description TEXT);
         CREATE TABLE discussion_messages (id INTEGER PRIMARY KEY, task_id INTEGER, author TEXT,
           body TEXT);
         CREATE TABLE project_checks (project_id INTEGER, command TEXT, enabled INTEGER,
           quick INTEGER);
         CREATE TABLE project_delivery (project_id INTEGER, mode TEXT, base_branch TEXT);
         CREATE TABLE knowledge_entries (project_id INTEGER, title TEXT, guidance TEXT,
           status TEXT);
         INSERT INTO tasks VALUES (6, 1, 'succeeded', 'planner', NULL, '1'),
           (7, 1, 'ready', 'planner', NULL, '2'), (8, 1, 'ready', 'worker', 7, '3'),
           (9, 1, 'new', 'worker', 7, '4');
         INSERT INTO task_revisions VALUES (6, 1, 'Finished long ago', 'Done.'),
           (7, 1, 'Say hallo', 'An older wording.'), (7, 2, 'Say hello', 'Greet whoever starts it.'),
           (8, 1, '[finding #7] Hello fails on a ship', 'It needs land.'),
           (9, 1, '[finding #7] Hello is slow on the moon', 'Nobody is there.');
         INSERT INTO acceptance_criteria VALUES (7, 1, 1, 'An old criterion.'),
           (7, 2, 1, 'It greets.'), (7, 2, 2, 'It is polite.');
         INSERT INTO discussion_messages VALUES (1, 7, 'owner', 'Keep it short.');
         INSERT INTO project_checks VALUES (1, 'true', 1, 0), (1, 'false', 0, 0);
         INSERT INTO project_delivery VALUES (1, 'direct', '');
         INSERT INTO knowledge_entries VALUES (1, 'Greetings', 'Always in lower case.', 'active'),
           (1, 'Withdrawn', 'Shout.', 'archived');",
    )
    .unwrap();
    db.execute(
        "INSERT INTO projects VALUES (1, 'other', ?1)",
        [root.as_bytes()],
    )
    .unwrap();
    file
}

/// Runs the migration script on the folder `other` with a stand-in for the AI.
fn migrate(world: &World, step: &str, ai: &str) -> std::process::Output {
    let reviewer = world.path("bin/reviewer");
    std::fs::write(&reviewer, format!("#!/bin/sh\n{ai}\n")).unwrap();
    std::fs::set_permissions(
        &reviewer,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let other = world.path("other");
    let old = old_ktask(world, other.to_str().unwrap());
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/migrate-from-ktask");
    world
        .command(script, ".")
        .args([step, other.to_str().unwrap()])
        .env("KTASK_DB", old)
        .env("KTASK_MK4_MIGRATION", world.path("migration"))
        .env("MIGRATE_AI", reviewer)
        .env("KTASK_MK4", env!("CARGO_BIN_EXE_ktask-mk4"))
        .output()
        .unwrap()
}

const REVIEWS: &str = r#"cat > "$MIGRATE_DIR/prompt.txt"
printf '| 7 | keep | Still wanted. | queue/01-hello.md |\n| 8 | keep | Ships are common. | incoming/01-ship.md |\n' > "$MIGRATE_DIR/table.md"
printf '# Title\nSay hello\n# Goal\nGreet whoever starts it.\n# Details\nWas #7 in the old ktask.\n# Complexity\nS\n' > "$MIGRATE_DIR/queue/01-hello.md"
printf '# Title\nSay hello on a ship\n# Goal\nIt works at sea.\n# Details\nWas #8 in the old ktask.\n# Complexity\nM\n' > "$MIGRATE_DIR/incoming/01-ship.md"
echo Kept 2."#;

#[test]
fn the_open_tasks_of_the_old_ktask_are_reviewed_and_loaded() {
    let world = World::new();
    let text = |output: &std::process::Output| {
        let both = [&output.stdout[..], &output.stderr[..]].concat();
        String::from_utf8_lossy(&both).into_owned()
    };
    let review = migrate(&world, "review", REVIEWS);
    let said = text(&review);
    for part in [
        "Added other.",
        "delivery: push   full check: true",
        "Reviewing 3 open tasks of other.",
        "The table says nothing about #9. Decide about them yourself.",
        "For the queue:  1 tasks",
        "For Incoming:   1 tasks",
        "Old project knowledge is in ",
    ] {
        assert!(said.contains(part), "{part} is missing: {said}");
    }
    assert!(review.status.success(), "{said}");
    // The AI got ktask-mk4's own prompt, the folder, and the newest wording of every open task.
    let read = |name: &str| std::fs::read_to_string(world.path("migration/other").join(name));
    let prompt = read("prompt.txt").unwrap();
    let folder = world.path("migration/other");
    assert!(
        prompt.starts_with("You prepare the open tasks of an old task queue")
            && prompt.contains(&format!("The folder to write into: {}", folder.display())),
        "{prompt}"
    );
    let exported = read("old-tasks.json").unwrap();
    for part in [
        r#""old_id":7"#,
        r#""made_by":"planner""#,
        r#""title":"Say hello""#,
        r#""criteria":"It greets.\nIt is polite.""#,
        r#""discussion":"owner: Keep it short.""#,
        r#""found_during":7"#,
        r#""state":"new""#,
    ] {
        assert!(exported.contains(part), "{part} is missing: {exported}");
    }
    assert!(!exported.contains("Finished long ago") && !exported.contains("An old"));
    assert_eq!(
        read("old-knowledge.md").unwrap(),
        "## Greetings\nAlways in lower case.\n\n"
    );
    // A second review would overwrite what the owner corrected.
    let again = text(&migrate(&world, "review", REVIEWS));
    assert!(again.contains("is already reviewed"), "{again}");
    // The owner's task goes to the queue, the finding to Incoming, each once.
    let load = text(&migrate(&world, "load", ""));
    assert!(
        load.contains("#1  queue/01-hello.md") && load.contains("#2  incoming/01-ship.md"),
        "{load}"
    );
    // What the old ktask left unfinished in the folder would stop ktask-mk4, so it is named.
    std::fs::write(world.path("other/half.txt"), "half\n").unwrap();
    let again = text(&migrate(&world, "load", ""));
    assert!(!again.contains("queue/01-hello.md"), "{again}");
    assert!(
        again.contains("has 1 files with changes that are not committed, on branch\n  main."),
        "{again}"
    );
    let status = world.ok(&["-p", "other", "status"]);
    assert!(
        status.contains("#1    ready    S  Say hello") && status.contains("1 in Incoming"),
        "{status}"
    );
    assert!(
        world
            .ok(&["-p", "other", "show", "2"])
            .contains("Was #8 in the old ktask.")
    );
}

#[test]
fn a_review_that_changes_the_project_is_refused() {
    let world = World::new();
    let review = migrate(&world, "review", "cat > /dev/null; echo oops > changed.txt");
    let said = String::from_utf8_lossy(&review.stderr);
    assert!(
        !review.status.success() && said.contains("The review changed files in "),
        "{said}"
    );
}

#[test]
fn the_program_works_under_another_name() {
    let world = World::new();
    let link = world.path("bin/tasks");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ktask-mk4"), &link).unwrap();
    let run = |args: &[&str]| {
        let output = world
            .command(link.to_str().unwrap(), "toy")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    // Help speaks of the name that was typed.
    assert!(run(&["--help"]).contains("Usage: tasks "));
    world.ok(&["add", "Say hello", "--goal", "Greet."]);
    assert!(run(&["status"]).contains("toy: Ready. Run starts #1."));
}

#[test]
fn shutdown_pauses_every_project_and_run_goes_on() {
    let world = World::new();
    // The second project is in its full check, the first one at its developer.
    let full = r#"[ ! -e late ] || { cat late >> "$FAKE/checks"; [ -e "$FAKE/go" ] || { touch "$FAKE/checking"; sleep 600; }; }"#;
    world.ok(&["init", "../other", "--full", full]);
    world.fake(
        "work.1.sh",
        "echo half > half; touch \"$FAKE/working\"; sleep 600",
    );
    world.fake("work.2.sh", "echo late work > late");
    for title in ["Long work", "Second", "Third"] {
        world.ok(&["add", title]);
    }
    world.ok(&["move", "3", "1"]);
    world.ok(&["-p", "other", "add", "Slow check"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("working");
    world.ok(&["-p", "other", "run", "--detach"]);
    world.until_exists("checking");
    let before = world.ok(&["status"]);

    let anywhere = |args: &[&str]| {
        let program = env!("CARGO_BIN_EXE_ktask-mk4");
        let output = world.command(program, ".").args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let said = anywhere(&["shutdown"]);
    assert_eq!(world.processes(), Vec::<String>::new());
    assert!(
        said.contains("toy: Paused at #1.") && said.contains("other: Paused at #1."),
        "{said}"
    );
    assert!(anywhere(&["shutdown"]).contains("Nothing was running."));
    let after = world.ok(&["status"]);
    let order = |text: &str| {
        let lines = text.lines().filter(|l| l.starts_with('#'));
        lines.map(|l| l[..5].to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(order(&before), ["#1   ", "#3   ", "#2   "]);
    assert_eq!(order(&before), order(&after));
    assert!(after.contains("#1    paused") && after.contains("#3    ready"));

    // The second project goes on at the check that was cut off, on the file of its developer.
    let checks = || std::fs::read_to_string(world.path("fake/checks")).unwrap();
    assert_eq!(checks(), "late work\n");
    assert!(anywhere(&["-p", "other", "status"]).contains("#1    paused"));
    world.fake("go", "");
    world.ok(&["-p", "other", "run"]);
    assert_eq!(checks(), "late work\nlate work\n");
    let shown = world.ok(&["-p", "other", "show", "1"]);
    let steps: Vec<String> = shown
        .lines()
        .filter(|line| line.contains(" attempt "))
        .map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            words[7..9].join(" ")
        })
        .collect();
    assert_eq!(
        steps[..4],
        [
            "start passed",
            "implement passed",
            "full interrupted",
            "full passed"
        ],
        "{shown}"
    );
    assert!(shown.contains("done"), "{shown}");
    assert_eq!(world.git("other", &["show", "main:late"]), "late work");
    world.ok(&["stop-after", "1"]);
    world.fake("work.3.sh", "touch ok");
    world.ok(&["run"]);
    let asked = world.prompt("work.3");
    assert!(asked.contains("Your turn was interrupted."), "{asked}");
    assert!(world.published("half").is_some() && world.published("ok").is_some());
}

#[test]
fn shutdown_ends_what_waits_for_a_limit_the_lead_or_a_lock() {
    let world = World::new();
    world.limit("reply.1");
    let ask = format!("{} ask 'Which way?'", env!("CARGO_BIN_EXE_ktask-mk4"));
    world.fake("work.1.sh", &ask);
    world.ok(&["add", "Talk"]);
    world.ok(&["say", "--task", "1", "How is it?"]);
    world.until(&["show", "1"], "reply      waiting");
    // This one waits for the first reply, and the runner for the Lead.
    world.ok(&["say", "--task", "1", "Are you there?"]);
    world.ok(&["run", "--detach"]);
    world.until(&["status"], "#1 waits.");
    let said = world.ok(&["shutdown"]);
    assert_eq!(world.processes(), Vec::<String>::new());
    assert!(
        said.contains("toy: Paused at #1.")
            && said.matches("toy: ended a reply of the Lead.").count() == 2,
        "{said}"
    );
    let talk = world.ok(&["discussion", "1"]);
    assert_eq!(talk.matches("(not answered yet)").count(), 2, "{talk}");
    world.ok(&["say", "--task", "1", "And now?"]);
    let talk = world.until(&["discussion", "1"], "Understood.");
    assert!(!talk.contains("(not answered yet)"), "{talk}");
    let asked = world.prompt("reply.2");
    assert!(
        asked.contains("How is it?") && asked.contains("Are you there?"),
        "{asked}"
    );
    // A runner that waits for its own limit.
    world.limit("work.2");
    world.ok(&["run", "--detach"]);
    world.until(&["status"], "for claude-");
    assert!(world.ok(&["shutdown"]).contains("toy: Paused at #1."));
    assert_eq!(world.processes(), Vec::<String>::new());
}

#[test]
fn shutdown_asks_everything_at_once_and_names_what_does_not_end() {
    let world = World::new();
    // A project whose delivery takes its time, and one that could end at once.
    world.ok(&["init", "../other"]);
    world.fake("work.1.sh", "touch \"$FAKE/working\"; sleep 600");
    world.ok(&["-p", "other", "add", "Long"]);
    world.ok(&["-p", "other", "run", "--detach"]);
    world.until_exists("working");
    world.limit("reply.1");
    world.ok(&["-p", "other", "say", "Hello?"]);
    world.began("reply.1");
    let hook = world.path("toy/.git/hooks/pre-commit");
    let wait = r#"touch "$FAKE/committing"; while [ ! -e "$FAKE/go" ]; do sleep 0.05; done"#;
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\n{wait}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    world.fake("work.2.sh", "touch ok");
    world.ok(&["add", "First"]);
    world.ok(&["add", "Second"]);
    world.ok(&["run", "--detach"]);
    world.until_exists("committing");
    // A mistake in settings is no reason to leave anything running or unnamed.
    let settings = world.path("mk4/projects/other/project.yaml");
    let good = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(&settings, "deliver: [").unwrap();

    let shutdown = world
        .command(env!("CARGO_BIN_EXE_ktask-mk4"), ".")
        .arg("shutdown")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // While it waits for the delivery, nothing starts and nobody is told that it did. Until
    // the shutdown has begun, a run is refused because the runner works.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let refused = world.refused(&["-p", "toy", "run", "--detach"]);
        if refused.contains("is being shut down") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{refused}");
    }
    let output = shutdown.wait_with_output().unwrap();
    let said = String::from_utf8(output.stdout).unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        !output.status.success() && error.contains("toy: the runner (process "),
        "{error}"
    );
    assert!(
        said.contains("other: ended the runner. Its work is kept.")
            && said.contains("other: ended a reply of the Lead."),
        "the others did not wait for the delivery: {said}{error}"
    );
    // The one that is left remembers that it was asked, and ends by itself.
    world.fake("go", "");
    world.until_gone();
    assert!(world.ok(&["shutdown"]).contains("Nothing was running."));
    std::fs::write(&settings, good).unwrap();
    let other = world.ok(&["-p", "other", "status"]);
    assert!(other.contains("other: Paused at #1."), "{other}");
    assert!(world.published("ok").is_some());
    assert!(world.ok(&["status"]).contains("#2    ready"));
    assert_eq!(world.prompt("work.3"), "");
    let talk = world.ok(&["-p", "other", "discussion"]);
    assert!(talk.contains("(not answered yet)"), "{talk}");
}

#[test]
fn shutdown_ends_commands_that_wait_for_input_output_or_a_server() {
    let world = World::new();
    world.ok(&["add", "Again"]);
    // Git asks a server that never answers.
    let slow = "#!/bin/sh\ntouch \"$FAKE/asking\"; sleep 600\n";
    let file = world.path("bin/slow");
    std::fs::write(&file, slow).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pack = file.to_str().unwrap();
    world.git("toy", &["config", "remote.origin.uploadpack", pack]);
    // Large enough to fill the pipe that nobody reads.
    world.ok(&["init", "../other"]);
    std::fs::create_dir_all(world.path("mk4/projects/other/artifacts")).unwrap();
    let mut noise = std::fs::File::open("/dev/urandom").unwrap();
    let mut log = std::fs::File::create(world.path("mk4/projects/other/artifacts/log")).unwrap();
    std::io::copy(&mut std::io::Read::take(&mut noise, 1 << 20), &mut log).unwrap();
    let start = |args: &[&str]| {
        world
            .command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    // A runner that waits for the same server, in a project of its own.
    world.git(".", &["clone", "--quiet", "origin.git", "third"]);
    world.git("third", &["config", "remote.origin.uploadpack", pack]);
    world.ok(&["init", "../third", "--deliver", "push"]);
    world.ok(&["-p", "third", "add", "Fetch"]);
    world.ok(&["-p", "third", "run", "--detach"]);
    world.until_exists("asking");
    std::fs::remove_file(world.path("fake/asking")).unwrap();
    let mut waiting = [
        start(&["add", "-"]),
        start(&["retry", "1", "--fresh"]),
        start(&["import", "-", "../toy", "--name", "new"]),
        start(&["-p", "other", "export", "-"]),
    ];
    world.until_exists("asking");
    let staged = || {
        let all = std::fs::read_dir(world.path("mk4")).unwrap().flatten();
        all.filter(|e| e.file_name().to_string_lossy().starts_with("new-"))
            .count()
    };
    world.until_started(5, &["tar --extract", "tar --create"]);
    let said = world.ok(&["shutdown"]);
    assert_eq!(world.processes(), Vec::<String>::new());
    for part in [
        "new: ended an import. Nothing was added.",
        "other: ended an export.",
        "toy: ended a command that had not finished.",
        "toy: ended an `add` that had no task yet.",
    ] {
        assert!(said.contains(part), "{said}");
    }
    for child in &mut waiting {
        assert!(!child.wait().unwrap().success());
    }
    assert!(
        said.contains("third: Ready. Run starts #1."),
        "being cut off is not a failure of the runner: {said}"
    );
    assert_eq!(staged(), 0);
    assert!(!world.path("mk4/projects/new").exists());
    assert!(!world.path("mk4/projects/other/tmp/export").exists());
    assert_eq!(world.ok(&["status"]).matches('#').count(), 2);
}

#[test]
fn marking_the_current_task_done_delivers_its_changes_as_they_are() {
    let world = World::new();
    std::fs::write(world.path("toy/.git/info/exclude"), "build\n").unwrap();
    world.project_setting(
        "cleanup: null",
        "cleanup: 'test -f mine.txt && test -f theirs.txt && rm -r build'",
    );
    // Unfinished work, without the file that the full check asks for.
    world.fake(
        "work.1.sh",
        "echo half > half.txt; mkdir build; touch build/copy",
    );
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "1"]).contains("blocked"));
    // The owner finishes it by hand, and someone else delivers meanwhile.
    std::fs::write(world.path("toy/mine.txt"), "mine\n").unwrap();
    std::fs::write(world.path("other/theirs.txt"), "theirs\n").unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "Theirs"]);
    world.git("other", &["push", "-q"]);
    world.ok(&["done", "1", "Good enough"]);
    for (file, text) in [
        ("half.txt", "half\n"),
        ("mine.txt", "mine\n"),
        ("theirs.txt", "theirs\n"),
    ] {
        assert_eq!(world.published(file).as_deref(), Some(text), "{file}");
    }
    // A blocked turn gave no work to describe, so the owner's reason does.
    let message = world.git("origin.git", &["log", "-1", "--format=%B", "main"]);
    assert!(
        message.contains("Say hello") && message.contains("Good enough"),
        "{message}"
    );
    assert!(!world.path("toy/build").exists());
    // Nothing is left behind in the folder, which is back on the base branch.
    assert_eq!(world.git("toy", &["status", "--porcelain"]), "");
    assert_eq!(world.git("toy", &["branch", "--show-current"]), "main");
    let shown = world.ok(&["show", "1"]);
    assert!(
        shown.contains("done")
            && shown.contains("its changes were delivered as they were: Good enough"),
        "{shown}"
    );
}

#[test]
fn marking_done_reports_cleanup_failure_and_skips_cleanup_without_delivery() {
    let world = World::new();
    world.project_setting(
        "cleanup: null",
        "cleanup: 'echo cleanup failed >&2; exit 2'",
    );
    world.fake("work.1.sh", "echo half > half.txt");
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Say hello"]);
    world.ok(&["add", "Never started"]);
    world.ok(&["stop-after", "1"]);
    world.ok(&["run"]);
    world.ok(&["done", "2", "Not needed"]);
    assert!(!world.ok(&["status"]).contains("cleanup did not work"));
    world.ok(&["done", "1", "Good enough"]);
    assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
    assert!(
        world
            .ok(&["show", "1"])
            .contains("its changes were delivered")
    );
    let status = world.ok(&["status"]);
    assert!(
        status.contains("The last cleanup did not work") && status.contains("cleanup failed"),
        "{status}"
    );
}

#[test]
fn shutdown_ends_the_done_commands_cleanup_after_delivery() {
    let world = World::new();
    world.project_setting(
        "cleanup: null",
        r#"cleanup: 'touch "$FAKE/cleaning"; sleep 600'"#,
    );
    world.fake("work.1.sh", "echo half > half.txt");
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    let mut done = world
        .command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
        .args(["done", "1", "Good enough"])
        .spawn()
        .unwrap();
    world.until_exists("cleaning");
    assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
    assert!(
        world
            .ok(&["show", "1"])
            .contains("its changes were delivered")
    );
    assert!(world.ok(&["shutdown"]).contains("Everything has ended."));
    assert!(done.wait().unwrap().success());
    world.until_gone();
    let state: String = world
        .db()
        .query_row("SELECT state FROM steps WHERE step='cleanup'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(state, "interrupted");
}

#[test]
fn marking_done_keeps_edits_left_by_a_commit_hook_on_the_task_until_retry() {
    for delivery in ["local", "push"] {
        let world = World::new();
        world.project_setting("deliver: push", &format!("deliver: {delivery}"));
        world.fake("work.1.sh", "echo half > half.txt");
        world.fake(
            "work.1.json",
            r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
        );
        world.ok(&["add", "Say hello"]);
        world.ok(&["run"]);
        let hook = world.path("toy/.git/hooks/pre-commit");
        std::fs::write(
            &hook,
            "#!/bin/sh\nif grep -qx half half.txt; then echo 'half!' > half.txt; fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let repository = if delivery == "local" {
            "toy"
        } else {
            "origin.git"
        };
        let base = world.git(repository, &["rev-parse", "main"]);
        let refused = world.refused(&["done", "1", "Good enough"]);
        assert!(
            refused.contains("A commit hook left changes out of the commit")
                && refused.contains("M half.txt"),
            "{refused}"
        );
        assert_eq!(world.git(repository, &["rev-parse", "main"]), base);
        assert!(world.ok(&["show", "1"]).contains("blocked"));
        assert_eq!(
            world.git("toy", &["branch", "--show-current"]),
            "ktask-mk4/task-1"
        );
        assert_eq!(
            std::fs::read_to_string(world.path("toy/half.txt")).unwrap(),
            "half!\n"
        );

        world.ok(&["done", "1", "Good enough"]);
        assert_eq!(world.git(repository, &["show", "main:half.txt"]), "half!");
        assert_eq!(
            world.git(
                repository,
                &["rev-list", "--count", &format!("{base}..main")]
            ),
            "1"
        );
        assert!(world.ok(&["show", "1"]).contains("done"));
        assert_eq!(world.git("toy", &["status", "--porcelain"]), "");
        assert_eq!(world.git("toy", &["branch", "--show-current"]), "main");
    }
}

fn stopped_parent_with_submodule() -> World {
    let world = World::new();
    world.git(".", &["init", "--quiet", "dependency"]);
    std::fs::write(world.path("dependency/file"), "original\n").unwrap();
    world.git("dependency", &["add", "file"]);
    world.git("dependency", &["commit", "-qm", "Start"]);
    world.git(
        "toy",
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "../dependency",
            "dependency",
        ],
    );
    world.git("toy", &["commit", "-qm", "Add dependency"]);
    world.git("toy", &["push", "-q"]);
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Waiting.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Edit the parent"]);
    world.ok(&["run"]);
    assert!(world.ok(&["show", "1"]).contains("blocked"));
    std::fs::write(world.path("toy/README.md"), "parent edit\n").unwrap();
    world
}

#[test]
fn marking_done_can_deliver_parent_changes_while_a_submodule_has_uncommitted_work() {
    let world = stopped_parent_with_submodule();
    let revision = world.git("toy/dependency", &["rev-parse", "HEAD"]);
    std::fs::write(world.path("toy/dependency/file"), "unfinished edit\n").unwrap();

    world.ok(&["done", "1", "Good enough"]);
    assert_eq!(
        world.published("README.md").as_deref(),
        Some("parent edit\n")
    );
    assert_eq!(
        world.git("origin.git", &["rev-parse", "main:dependency"]),
        revision
    );
    assert_eq!(
        world.git("toy/dependency", &["rev-parse", "HEAD"]),
        revision
    );
    assert_eq!(
        std::fs::read_to_string(world.path("toy/dependency/file")).unwrap(),
        "unfinished edit\n"
    );
    assert_eq!(
        world.git("toy/dependency", &["status", "--porcelain"]),
        "M file"
    );
    assert_eq!(world.git("toy", &["branch", "--show-current"]), "main");
    assert_eq!(world.git("toy", &["status", "--porcelain"]), "M dependency");
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn marking_done_respects_an_ignored_submodules_local_revision() {
    let world = stopped_parent_with_submodule();
    world.git("toy", &["config", "submodule.dependency.ignore", "all"]);
    std::fs::write(world.path("toy/dependency/file"), "local revision\n").unwrap();
    world.git("toy/dependency", &["add", "file"]);
    world.git("toy/dependency", &["commit", "-qm", "Local revision"]);
    let revision = world.git("toy/dependency", &["rev-parse", "HEAD"]);

    world.ok(&["done", "1", "Good enough"]);
    assert_eq!(
        world.published("README.md").as_deref(),
        Some("parent edit\n")
    );
    assert_eq!(
        world.git("toy/dependency", &["rev-parse", "HEAD"]),
        revision
    );
    assert!(world.ok(&["show", "1"]).contains("done"));
}

#[test]
fn marking_done_reports_only_new_commit_hook_edits() {
    let world = stopped_parent_with_submodule();
    std::fs::write(world.path("toy/dependency/file"), "unfinished edit\n").unwrap();
    let hook = world.path("toy/.git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\necho 'hook edit' > README.md\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let base = world.git("origin.git", &["rev-parse", "main"]);
    let refused = world.refused(&["done", "1", "Good enough"]);
    assert!(
        refused.contains("A commit hook left changes out of the commit")
            && refused.contains("M README.md")
            && !refused.contains("dependency"),
        "{refused}"
    );
    assert_eq!(world.git("origin.git", &["rev-parse", "main"]), base);
    assert!(world.ok(&["show", "1"]).contains("blocked"));
    assert_eq!(
        std::fs::read_to_string(world.path("toy/README.md")).unwrap(),
        "hook edit\n"
    );
    assert_eq!(
        std::fs::read_to_string(world.path("toy/dependency/file")).unwrap(),
        "unfinished edit\n"
    );
}

#[test]
fn marking_done_delivers_nothing_when_newer_work_conflicts() {
    let world = World::new();
    world.project_setting("cleanup: null", "cleanup: 'touch \"$FAKE/cleaned\"'");
    world.fake("work.1.sh", "echo half > half.txt");
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    std::fs::write(world.path("other/half.txt"), "theirs\n").unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "Theirs"]);
    world.git("other", &["push", "-q"]);
    let refused = world.refused(&["done", "1", "Good enough"]);
    assert!(
        refused.contains("conflicts with its changes. Choose Try again"),
        "{refused}"
    );
    assert_eq!(world.published("half.txt").as_deref(), Some("theirs\n"));
    assert!(world.ok(&["show", "1"]).contains("blocked"));
    assert!(!world.path("fake/cleaned").exists());
    // The work stays as it was, with no merge left half done.
    assert_eq!(world.git("toy", &["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read_to_string(world.path("toy/half.txt")).unwrap(),
        "half\n"
    );
}

#[test]
fn a_conflict_while_marking_done_names_the_approval_the_task_waits_for() {
    let world = World::new();
    world.project_setting("protected: []", "protected: [golden]");
    world.fake(
        "work.1.sh",
        "echo new > golden; echo half > half.txt; touch ok",
    );
    world.fake("work.2.sh", "echo both > half.txt");
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    std::fs::write(world.path("other/half.txt"), "theirs\n").unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "Theirs"]);
    world.git("other", &["push", "-q"]);
    let refused = world.refused(&["done", "1", "Good enough"]);
    assert!(
        refused.contains("conflicts with its changes. Choose Approve the change,")
            && !refused.contains("Try again"),
        "{refused}"
    );
    // What the message promises happens: approving lets the developer bring both together.
    world.ok(&["approve", "1"]);
    world.ok(&["run"]);
    let asked = world.prompt("work.2");
    assert!(
        asked.contains("Resolve the conflict markers") && asked.contains("half.txt"),
        "{asked}"
    );
    assert_eq!(world.published("half.txt").as_deref(), Some("both\n"));
    assert_eq!(world.published("golden").as_deref(), Some("new\n"));
    assert!(world.ok(&["show", "1"]).contains("done"));
}

const CONFLICT_GUIDE: &str =
    "How a conflict looks:\n<<<<<<< ours\none\n=======\ntwo\n>>>>>>> theirs\n";

#[test]
fn a_project_with_a_conflict_example_in_its_files_delivers_by_the_workflow_and_by_mark_done() {
    let world = World::new();
    std::fs::write(world.path("other/guide.md"), CONFLICT_GUIDE).unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "A guide"]);
    world.git("other", &["push", "-q"]);
    world.fake("work.1.sh", "echo hello > hello.txt; touch ok");
    world.fake("work.2.sh", "echo half > half.txt");
    world.fake(
        "work.2.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    assert_eq!(world.published("hello.txt").as_deref(), Some("hello\n"));
    assert!(world.ok(&["show", "1"]).contains("done"));
    // A task that stopped is delivered as it is, and the example is not an open conflict.
    world.ok(&["add", "Say half"]);
    world.ok(&["run"]);
    world.ok(&["done", "2", "Good enough"]);
    assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
    assert_eq!(world.published("guide.md").as_deref(), Some(CONFLICT_GUIDE));
}

#[test]
fn conflict_free_work_is_delivered_while_git_prints_trace_lines() {
    let mut world = World::new();
    world.fake("work.1.sh", "echo hello > hello.txt; touch ok");
    world.fake("work.2.sh", "echo half > half.txt");
    world.fake(
        "work.2.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.trace_git();
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    assert_eq!(world.published("hello.txt").as_deref(), Some("hello\n"));
    assert!(world.ok(&["show", "1"]).contains("done"));
    world.ok(&["add", "Say half"]);
    world.ok(&["run"]);
    world.ok(&["done", "2", "Good enough"]);
    assert_eq!(world.published("half.txt").as_deref(), Some("half\n"));
}

#[test]
fn removing_a_conflict_example_does_not_hide_a_real_conflict_in_the_same_file() {
    let world = World::new();
    // An example that carries the labels a real merge writes, in a file whose patch is hidden.
    let example = "<<<<<<< HEAD\none\n=======\ntwo\n>>>>>>> origin/main\n";
    let guide = |paragraph: &str| format!("Intro\n{paragraph}\n{example}");
    std::fs::write(world.path("other/.gitattributes"), "guide.md -diff\n").unwrap();
    std::fs::write(world.path("other/guide.md"), guide("old")).unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "A guide"]);
    world.git("other", &["push", "-q"]);
    // Git colours what it prints, wherever the owner asked for it.
    world.git("toy", &["config", "color.ui", "always"]);
    world.fake("work.1.sh", "printf 'Intro\\nmine\\n' > guide.md");
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Reword the guide"]);
    world.ok(&["run"]);
    std::fs::write(world.path("other/guide.md"), guide("theirs")).unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "Theirs"]);
    world.git("other", &["push", "-q"]);
    world.git("toy", &["fetch", "-q"]);
    assert!(
        !world
            .command("git", "toy")
            .args(["merge", "origin/main"])
            .status()
            .unwrap()
            .success()
    );
    let refused = world.refused(&["done", "1", "Good enough"]);
    assert!(
        refused.contains("still contain conflict markers") && refused.contains("guide.md"),
        "{refused}"
    );
    assert_eq!(world.published("guide.md"), Some(guide("theirs")));
}

#[test]
fn marking_done_publishes_nothing_that_it_cannot_close() {
    let world = World::new();
    world.fake("work.1.sh", "echo half > half.txt");
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Half of it works.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Say hello"]);
    world.ok(&["run"]);
    // A conflict that was left open in the folder.
    std::fs::write(world.path("other/half.txt"), "theirs\n").unwrap();
    world.git("other", &["add", "--all"]);
    world.git("other", &["commit", "-qm", "Theirs"]);
    world.git("other", &["push", "-q"]);
    world.git("toy", &["fetch", "-q"]);
    assert!(
        !world
            .command("git", "toy")
            .args(["merge", "origin/main"])
            .status()
            .unwrap()
            .success()
    );
    let refused = world.refused(&["done", "1", "Good enough"]);
    assert!(
        refused.contains("still contain conflict markers") && refused.contains("half.txt"),
        "{refused}"
    );
    assert_eq!(world.published("half.txt").as_deref(), Some("theirs\n"));
    assert!(world.ok(&["show", "1"]).contains("blocked"));
    // A canceled task is not delivered, though the folder is still on its branch.
    world.ok(&["cancel", "1", "Not wanted"]);
    let refused = world.refused(&["done", "1", "Good enough"]);
    assert!(refused.contains("cannot become done"), "{refused}");
    assert_eq!(world.published("half.txt").as_deref(), Some("theirs\n"));
    assert_eq!(
        world.git("toy", &["branch", "--show-current"]),
        "ktask-mk4/task-1"
    );
}

#[test]
fn a_task_without_changes_is_marked_done_without_origin_or_its_folder() {
    let world = World::new();
    world.fake(
        "work.1.json",
        r#"{"result":"blocked","sentence":"Nothing yet.","blocked_on":"a key"}"#,
    );
    world.ok(&["add", "Say hello"]);
    world.ok(&["add", "Say goodbye"]);
    world.ok(&["stop-after", "1"]);
    world.ok(&["run"]);
    assert_eq!(
        world.git("toy", &["branch", "--show-current"]),
        "ktask-mk4/task-1"
    );
    std::fs::rename(world.path("origin.git"), world.path("away.git")).unwrap();
    world.ok(&["done", "1", "Not needed"]);
    assert!(
        world
            .ok(&["show", "1"])
            .contains("Marked as done: Not needed")
    );
    // The task that never ran, after its checkout is gone.
    std::fs::rename(world.path("toy"), world.path("gone")).unwrap();
    let output = world
        .command(env!("CARGO_BIN_EXE_ktask-mk4"), "other")
        .args(["--project", "toy", "done", "2", "Not needed"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn marking_done_without_delivery_closes_after_an_unrelated_database_write() {
    let world = World::new();
    world.ok(&["add", "Nothing to publish"]);
    // Pause the checkout probe after Mark done has read its task, before it closes it.
    let wrapper = world.path("bin/git");
    std::fs::write(
        &wrapper,
        r#"#!/bin/sh
PATH=${PATH#*:}; export PATH
if [ "$1" = symbolic-ref ]; then
    touch "$FAKE/probing"
    while [ ! -e "$FAKE/go" ]; do sleep 0.05; done
    git "$@"
    status=$?
    touch "$FAKE/probed"
    exit "$status"
fi
exec git "$@"
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let done = world
        .command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
        .args(["done", "1", "No work needed"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    world.until_exists("probing");
    let db = world.db();
    db.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO events (at, text) VALUES (0, 'An unrelated event');",
    )
    .unwrap();
    world.fake("go", "");
    world.until_exists("probed");
    db.execute_batch("COMMIT").unwrap();
    let output = done.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let task: (String, bool) = db
        .query_row("SELECT state, manual FROM tasks WHERE id=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(task, ("done".into(), true));
    assert!(world.ok(&["show", "1"]).contains("No work needed"));
}
