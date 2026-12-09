//! The golden screen set itself: its format, how differences read, what normalisation may
//! hide, and that tests keep screens only through the shared helper.
use crate::support::{
    self, gate,
    golden::{self, Input, Paths, Set},
    normalise::{self, Volatile},
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

const SIZE: (u16, u16) = (80, 24);

fn set(test: &str, screens: &[(&str, Input, &str)]) -> Set {
    let mut frames = Vec::new();
    for (step, input, text) in screens {
        golden::add(&mut frames, step, SIZE, *input, (*text).into()).unwrap();
    }
    Set::from([(test.into(), frames)])
}

#[test]
fn a_frame_shared_by_both_input_paths_is_stored_once_and_round_trips() {
    let recorded = set(
        "case.test",
        &[
            ("opened", Input::Keyboard, "same\n"),
            ("chosen", Input::Keyboard, "keys\n"),
            ("opened", Input::Mouse, "same\n"),
            ("chosen", Input::Mouse, "click\n"),
            ("a · label", Input::Mouse, "dotted\n"),
        ],
    );
    let frames = &recorded["case.test"];
    let paths: Vec<_> = frames.iter().map(|f| (f.step.as_str(), f.paths)).collect();
    assert_eq!(
        paths,
        [
            ("opened", Paths::Both),
            ("chosen", Paths::Keyboard),
            ("chosen", Paths::Mouse),
            ("a · label", Paths::Mouse)
        ]
    );
    let file = golden::render(frames);
    assert!(file.starts_with("@@ opened · 80x24 · keyboard+mouse\nsame\n"));
    assert_eq!(golden::parse(&file).unwrap(), *frames);
}

#[test]
fn a_repeated_step_is_numbered_so_no_screen_replaces_another() {
    let mut frames = Vec::new();
    let mut add = |input, text: &str, size| {
        golden::add(&mut frames, "step", size, input, text.into()).unwrap();
    };
    add(Input::Keyboard, "one\n", SIZE);
    add(Input::Keyboard, "two\n", SIZE);
    add(Input::Mouse, "one\n", SIZE);
    add(Input::Mouse, "other\n", SIZE);
    add(Input::Keyboard, "one\n", (120, 36));
    let stored: Vec<_> = frames
        .iter()
        .map(|f| (f.step.as_str(), f.size, f.paths, f.text.as_str()))
        .collect();
    assert_eq!(
        stored,
        [
            ("step", SIZE, Paths::Both, "one\n"),
            ("step #2", SIZE, Paths::Keyboard, "two\n"),
            ("step #2", SIZE, Paths::Mouse, "other\n"),
            ("step", (120, 36), Paths::Keyboard, "one\n"),
        ]
    );
    assert!(golden::add(&mut frames, "two\nlines", SIZE, Input::Mouse, "x\n".into()).is_err());
}

#[test]
fn changed_new_and_unproduced_screens_each_fail_with_a_readable_diff() {
    let stored = set("t", &[("a", Input::Keyboard, "title\nold line\nfoot\n")]);
    assert_eq!(golden::verify(&stored, &stored), Ok(1));

    let changed = set("t", &[("a", Input::Keyboard, "title\nnew line\nfoot\n")]);
    let error = golden::verify(&stored, &changed).unwrap_err();
    assert!(
        error.contains("CHANGED t · a · 80x24 · keyboard differs from its golden on lines 2")
            && error.contains("-   2 old line\n+   2 new line")
            && error.contains("make golden"),
        "{error}"
    );

    let error = golden::verify(&Set::new(), &changed).unwrap_err();
    assert!(
        error.contains("NEW t · a · 80x24 · keyboard has no golden") && error.contains("new line"),
        "{error}"
    );

    let error = golden::verify(&stored, &Set::new()).unwrap_err();
    assert!(
        error.contains("REMOVED t · a · 80x24 · keyboard is golden but no test produced it")
            && error.contains("old line"),
        "{error}"
    );
}

#[test]
fn screens_in_another_order_are_not_the_golden_file() {
    let one = [("a", Input::Keyboard, "a\n"), ("b", Input::Keyboard, "b\n")];
    let other = [one[1], one[0]];
    let error = golden::verify(&set("t", &one), &set("t", &other)).unwrap_err();
    assert!(error.contains("REORDERED t"), "{error}");
}

#[test]
fn the_report_holds_only_changed_screens_with_both_texts_and_counts_the_rest() {
    let approved = set(
        "t",
        &[
            ("kept", Input::Keyboard, "unchanged screen\n"),
            ("edited", Input::Keyboard, "before text\n"),
            ("gone", Input::Keyboard, "removed text\n"),
        ],
    );
    let produced = set(
        "t",
        &[
            ("kept", Input::Keyboard, "unchanged screen\n"),
            ("edited", Input::Keyboard, "after text\n"),
            ("added", Input::Mouse, "added text\n"),
        ],
    );
    let (comparison, report) = golden::report(&approved, &produced, "abc123");
    assert_eq!(
        comparison.summary(),
        "1 matched, 1 new, 1 changed, 1 removed"
    );
    let report = report.unwrap();
    for part in [
        "tests/golden at abc123",
        "1 matched, 1 new, 1 changed, 1 removed",
        "=== CHANGED t · edited · 80x24 · keyboard ===\n--- before\nbefore text\n",
        "+++ after\nafter text\n",
        "=== NEW t · added · 80x24 · mouse ===\n+++ after\nadded text\n",
        "=== REMOVED t · gone · 80x24 · keyboard ===\n--- before\nremoved text\n",
    ] {
        assert!(report.contains(part), "{part:?} missing:\n{report}");
    }
    assert!(!report.contains("unchanged screen"), "{report}");
    assert_eq!(golden::report(&approved, &approved, "abc123").1, None);
}

/// The gate of `make check` and `make golden` against a private repository: what it
/// writes, when it fails and that only `update` touches golden files.
#[test]
fn the_gate_reports_changes_against_the_committed_set_and_only_update_rewrites_it() {
    let sandbox = support::sandbox().unwrap();
    let project = sandbox.path().join("project");
    let recording = sandbox.path().join("recorded");
    let reports = sandbox.path().join("reports");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&recording).unwrap();
    support::empty_repository(&project).unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    let record = |step: &str, text: &str| {
        let frames = set("ui", &[(step, Input::Keyboard, text)]);
        std::fs::write(recording.join("ui.screens"), golden::render(&frames["ui"])).unwrap();
    };
    let none = BTreeSet::new();
    let check = || gate::check(&project, &recording, &reports, "HEAD", &none);
    let golden_file = project.join("tests/golden/ui.screens");

    // The first golden set is new against a commit that has none.
    record("opened", "first\n");
    let missing = check().unwrap_err();
    assert!(
        missing.contains("NEW ui · opened") && !golden_file.exists(),
        "{missing}"
    );
    gate::update(&project, &recording, &none).unwrap();
    let verification = check().unwrap();
    assert!(verification.has_changes);
    let said = verification.messages.join("\n");
    assert!(said.contains("0 matched, 1 new"), "{said}");
    let report = std::fs::read_to_string(reports.join(gate::REPORT)).unwrap();
    assert!(report.contains("+++ after\nfirst\n"), "{report}");

    // Committed, it is approved: an unchanged tree leaves no report.
    git(&["add", "-f", "tests/golden"]);
    git(&["commit", "-qm", "approve"]);
    let verification = check().unwrap();
    assert!(!verification.has_changes);
    let said = verification.messages.join("\n");
    assert!(
        said.contains("1 matched, 0 new, 0 changed, 0 removed"),
        "{said}"
    );
    assert_eq!(std::fs::read_dir(&reports).unwrap().count(), 0);

    // A changed screen fails, is reported, and the golden file stays as it was.
    record("opened", "second\n");
    let approved = std::fs::read_to_string(&golden_file).unwrap();
    let failed = check().unwrap_err();
    assert!(
        failed.contains("-   1 first\n+   1 second") && failed.contains("1 changed"),
        "{failed}"
    );
    assert_eq!(std::fs::read_to_string(&golden_file).unwrap(), approved);
    let report = std::fs::read_to_string(reports.join(gate::REPORT)).unwrap();
    assert!(
        report.contains("--- before\nfirst\n") && report.contains("+++ after\nsecond\n"),
        "{report}"
    );

    // Regenerated, the check passes and the change is still reported until it is committed.
    gate::update(&project, &recording, &none).unwrap();
    check().unwrap();
    assert!(reports.join(gate::REPORT).is_file());

    // A golden no test produces any more fails until it is regenerated away.
    std::fs::rename(
        recording.join("ui.screens"),
        recording.join("other.screens"),
    )
    .unwrap();
    let gone = check().unwrap_err();
    assert!(gone.contains("REMOVED ui · opened"), "{gone}");
    gate::update(&project, &recording, &none).unwrap();
    assert!(!golden_file.exists() && project.join("tests/golden/other.screens").is_file());
}

/// A test the run ignored records nothing: `check` keeps its approved screens without
/// reporting them removed, `update` leaves its golden file, and a changed one fails.
#[test]
fn an_ignored_test_keeps_its_approved_screens_through_check_and_update() {
    let sandbox = support::sandbox().unwrap();
    let project = sandbox.path().join("project");
    let recording = sandbox.path().join("recorded");
    let reports = sandbox.path().join("reports");
    let golden_dir = project.join("tests/golden");
    std::fs::create_dir_all(&golden_dir).unwrap();
    std::fs::create_dir_all(&recording).unwrap();
    support::empty_repository(&project).unwrap();
    let write = |directory: &Path, test: &str, text: &str| {
        let frames = set(test, &[("opened", Input::Keyboard, text)]);
        std::fs::write(
            directory.join(golden::file_name(test)),
            golden::render(&frames[test]),
        )
        .unwrap();
    };
    write(&golden_dir, "suite.runs", "runs\n");
    write(&golden_dir, "suite.flaky", "approved\n");
    write(&recording, "suite.runs", "runs\n");
    for args in [
        &["add", "-f", "tests/golden"][..],
        &["commit", "-qm", "approve"],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }
    let events = r#"{"type":"test","event":"ok","name":"ktask-rs-mk3::tui$suite::runs","exec_time":0.1}
{"type":"test","event":"ignored","name":"ktask-rs-mk3::tui$suite::flaky"}
"#;
    let ignored = gate::ignored(events);
    assert_eq!(ignored, BTreeSet::from(["suite.flaky".to_owned()]));
    let check = || gate::check(&project, &recording, &reports, "HEAD", &ignored);

    let said = check().unwrap().messages.join("\n");
    assert!(
        said.contains("1 matched, 0 new, 0 changed, 0 removed")
            && said.contains("Kept as approved, not run: the screens of ignored test suite.flaky"),
        "{said}"
    );
    // Without the run's word that it was ignored, the screen is one no test produced.
    let gone = gate::check(&project, &recording, &reports, "HEAD", &BTreeSet::new());
    assert!(gone.unwrap_err().contains("REMOVED suite.flaky · opened"));

    let flaky = golden_dir.join("suite.flaky.screens");
    let approved = std::fs::read_to_string(&flaky).unwrap();
    gate::update(&project, &recording, &ignored).unwrap();
    assert_eq!(std::fs::read_to_string(&flaky).unwrap(), approved);
    check().unwrap();

    for altered in [Some("edited\n"), None] {
        match altered {
            Some(text) => write(&golden_dir, "suite.flaky", text),
            None => std::fs::remove_file(&flaky).unwrap(),
        }
        let failed = check().unwrap_err();
        assert!(
            failed.contains("IGNORED suite.flaky differs from its approved golden"),
            "{failed}"
        );
    }
}

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// Fixture shell commands run inside a fixture supervisor and may write to its artifact
/// directory as `$NAME`. Test code itself must never learn the real one.
#[test]
fn no_test_writes_evidence_outside_the_screen_helper() {
    // Spelled apart so this file does not match itself.
    let name = ["KTASK", "ARTIFACT", "DIR"].join("_");
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"),
        &mut files,
    );
    assert!(files.len() > 20, "{files:?}");
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for (at, _) in text.match_indices(&name) {
            assert!(
                text[..at].ends_with('$'),
                "{}:{} reads {name}; keep screens with support::record and print anything else",
                file.display(),
                text[..at].lines().count()
            );
        }
    }
}

/// `make check` hands the suite no artifact directory, so a test cannot write there even
/// by accident; only the gate after it writes the report.
#[test]
fn the_suite_runs_without_the_artifact_directory() {
    let makefile =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Makefile")).unwrap();
    let name = ["KTASK", "ARTIFACT", "DIR"].join("_");
    assert!(makefile.contains(&format!("env -u {name} ")), "{makefile}");
    assert_eq!(
        makefile.matches("cargo nextest run").count(),
        1,
        "{makefile}"
    );
    // Only `golden` rewrites the set, and `check` runs every test and then verifies.
    let (check, golden) = makefile
        .split_once("\ncheck:\n")
        .and_then(|(_, rest)| rest.split_once("\ngolden:\n"))
        .expect("check and golden targets");
    assert!(
        check.contains("scripts/check-tests.sh verify \"$(SCREENS)\" $(SUITE)\n"),
        "{check}"
    );
    assert!(!check.contains("update"), "{check}");
    assert!(
        golden.contains("scripts/check-tests.sh update \"$(SCREENS)\" \\\n")
            && golden.contains(
                "$(SUITE) -E 'not test(=every_screen_recorded_before_the_golden_set_is_in_it)'"
            ),
        "{golden}"
    );
}

fn committed() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// How many size and input path combinations of `step`, numbered repeats included, a
/// test's golden file holds.
fn covered(frames: &[golden::Frame], step: &str) -> usize {
    let repeat = format!("{step} #");
    frames
        .iter()
        .filter(|frame| {
            frame.step == step
                || frame
                    .step
                    .strip_prefix(&repeat)
                    .is_some_and(|n| n.parse::<u32>().is_ok())
        })
        .map(|frame| if frame.paths == Paths::Both { 2 } else { 1 })
        .sum()
}

/// `recorded-before.tsv` lists what the suite showed before the golden set existed: test,
/// step and how often. Delete a line only when its screen is deliberately gone.
#[test]
fn every_screen_recorded_before_the_golden_set_is_in_it() {
    let golden = golden::load(&committed()).unwrap();
    let list = std::fs::read_to_string(committed().join("recorded-before.tsv")).unwrap();
    let mut rows = 0;
    let mut missing = Vec::new();
    for row in list.lines().filter(|row| !row.starts_with('#')) {
        let fields: Vec<&str> = row.split('\t').collect();
        let [test, step, times] = fields[..] else {
            panic!("bad row {row:?}");
        };
        rows += 1;
        let file = golden::file_name(test);
        let have = golden
            .get(file.trim_end_matches(".screens"))
            .map_or(0, |frames| covered(frames, step));
        if have < times.parse().unwrap() {
            missing.push(format!("{test} · {step}: {have} of {times}"));
        }
    }
    assert_eq!(rows, 785);
    assert!(
        missing.is_empty(),
        "screens dropped:\n{}",
        missing.join("\n")
    );
}

/// One frame as two runs would show it: everything volatile differs, nothing else does.
struct Run {
    temporary: &'static str,
    sandbox: &'static str,
    elapsed: &'static str,
    date: &'static str,
    hash: &'static str,
    epoch: &'static str,
    free: &'static str,
    version: &'static str,
    checkout: &'static str,
    pid: &'static str,
}

impl Run {
    fn normalised(&self) -> String {
        let sandbox = format!(
            "{}/{}/{}",
            self.temporary,
            normalise::sandboxes(self.temporary),
            self.sandbox
        );
        let pane = |text: String| format!("│{text:<46}│\n");
        let path: Vec<char> = format!("{sandbox}/project").chars().collect();
        let mut screen = String::new();
        // Whole in a wide pane, then wrapped and cut in a narrow one.
        screen.push_str(&format!("│{sandbox}/cache│\n"));
        for chunk in path.chunks(46) {
            screen.push_str(&pane(chunk.iter().collect()));
        }
        screen.push_str(&pane(path[..30].iter().collect()));
        screen.push_str(&pane(format!("Project: {}", self.sandbox)));
        screen.push_str(&pane(format!("Project: {}", &self.sandbox[..6])));
        screen.push_str(&pane(format!("Active {} · waited 2s", self.elapsed)));
        screen.push_str(&pane(format!("took {} · time limit 30m 00s", self.elapsed)));
        screen.push_str(&pane(format!("Started {} · retry after 1s", self.date)));
        screen.push_str(&pane(format!("tree {} · {}", self.hash, self.epoch)));
        screen.push_str(&pane(format!("free {}", self.free)));
        // A dialog over the pane: a cut duration, and the end of a path past its border.
        screen.push_str(&format!("│waited {}│dialog│\n", &self.elapsed[..1]));
        // A scratch name wrapped inside its pane.
        screen.push_str(&pane("cache/workers/r".into()));
        screen.push_str(&pane(format!("un-{}/sdk", &self.sandbox[4..])));
        screen.push_str(&pane(format!("free bytes Ok({})", self.pid)));
        screen.push_str(&pane(format!("ktask RS · {} · ktask-dev", self.version)));
        let supervisor = format!("supervisor {}/target/debug/ktask-de", self.checkout);
        screen.push_str(&pane(supervisor.chars().take(46).collect()));
        normalise::normalise(
            &screen,
            &Volatile {
                paths: &normalise::sandbox_paths(&sandbox),
                checkout: self.checkout,
                version: self.version,
            },
        )
    }
}

#[test]
fn two_runs_of_one_screen_normalise_to_the_same_bytes() {
    let one = Run {
        temporary: "/home/etf/.cache/ktask/workers/run-AbCdEf",
        sandbox: "run-Zy98Xw",
        elapsed: "3s",
        date: "Nov 27 01:19",
        hash: "b7145bc34d3a17d2ba828c6433feca3c22ccee07",
        epoch: "1795771333141",
        free: "603.4 GiB of 951.3 GiB",
        version: "0.62.0",
        checkout: "/home/etf/Projects/ktask-rs",
        pid: "3307045",
    };
    let other = Run {
        temporary: "/tmp",
        sandbox: "run-0a4oob",
        elapsed: "1m 05s",
        date: "Dec 01 23:59",
        hash: "9200344be256f6ada601179b75d2e049933a054e",
        epoch: "1801111111111",
        free: "1.2 TiB of 1.8 TiB",
        version: "0.100.12",
        checkout: "/home/etf/work/a/longer/checkout/ktask-rs",
        pid: "41",
    };
    let (one, other) = (one.normalised(), other.normalised());
    assert_eq!(one, other, "{:?}", golden::line_diff(&one, &other).1);
    for kept in [
        "/ktask-test-scratch/run-000000/cache│",
        "Project: run-000000",
        "Project: run-00 ",
        "Active <t> · waited <t>",
        "took <t> · time limit 30m 00s",
        "Started <date> · retry after 1s",
        "tree xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx · <epoch>",
        "free <size> of <size>",
        "waited 0│dialog",
        "cache/workers/r ",
        "│un-000000/sdk",
        "free bytes Ok(<size>)",
        "ktask RS · <ver> · ktask-dev",
        "supervisor <checkout>",
    ] {
        assert!(one.contains(kept), "{kept:?} missing:\n{one}");
    }
}

#[test]
fn workflow_active_time_normalises_when_a_modal_covers_the_attempt_label() {
    let volatile = Volatile {
        paths: &[],
        checkout: "/test/project",
        version: "test-version",
    };
    for (before, after, normalised) in [
        (
            "│Failed · 13s · attemp│Outcome: failure│\n",
            "│Failed · 14s · attemp│Outcome: failure│\n",
            "│Failed · <t> · attemp│Outcome: failure│\n",
        ),
        (
            "│Running · 1s╭ Task details ╮\n",
            "│Running · 2s╭ Task details ╮\n",
            "│Running · <t>╭ Task details ╮\n",
        ),
        // A dialog covers the end of the time.
        (
            "│Running · 5s│#1 v2 · Running · ai│\n",
            "│Running · 18│#1 v2 · Running · ai│\n",
            "│Running · <t>│#1 v2 · Running · ai│\n",
        ),
        (
            "│Needs dependency · 0│Outcome│\n",
            "│Needs dependency · 1│Outcome│\n",
            "│Needs dependency · <t>│Outcome│\n",
        ),
        (
            "│Failed · 9s │Outcome: failure│\n",
            "│Failed · 14s│Outcome: failure│\n",
            "│Failed · <t>│Outcome: failure│\n",
        ),
    ] {
        assert_eq!(normalise::normalise(before, &volatile), normalised);
        assert_eq!(normalise::normalise(after, &volatile), normalised);
    }
}

/// A project folder in a sandbox, wrapped by a pane `width` wide of which a dialog covers
/// the first `covered` columns and a scrolled pane hides the first `scrolled` lines.
fn wrapped_path(path: &str, width: usize, covered: usize, scrolled: usize) -> String {
    let path: Vec<char> = format!("{path}/alpha-app").chars().collect();
    path.chunks(width)
        .skip(scrolled)
        .map(|line| {
            let line: String = line.iter().collect();
            let shown: String = format!("{line:<width$}").chars().skip(covered).collect();
            format!("│dialog│{shown}│\n")
        })
        .collect()
}

#[test]
fn a_wrapped_path_with_its_beginning_out_of_sight_reads_the_same_in_any_temporary_directory() {
    let fixed = format!(
        "{:-<width$}/ktask-test-scratch/run-000000",
        "/tmp/ktask-screens",
        width = normalise::TEMPORARY
    );
    // Every length a temporary directory can have, and names whose end equals a character
    // of the padding, of the fixed text or of what follows the path.
    let temporaries = (2..=normalise::TEMPORARY).map(|length| {
        "/var/folders/zz/y3x_w5v7u9/T/k1/j2/h4/g6/f8"[..length]
            .trim_end_matches('/')
            .to_owned()
    });
    for temporary in temporaries.chain(["/home/etf/.cache/ktask/workers/run-AbCdEf".to_owned()]) {
        for name in [
            "run-bcc8a7",
            "run-bcc6f4",
            "run-abedec",
            "run-Zy98Xw",
            "run-kkkkkk",
        ] {
            let sandbox = format!("{temporary}/{}/{name}", normalise::sandboxes(&temporary));
            let volatile = Volatile {
                paths: &normalise::sandbox_paths(&sandbox),
                checkout: "/nowhere/to/be/seen",
                version: "9.9.9",
            };
            // The Projects pane under the help dialog, a narrow pane under a dialog, and
            // panes that scrolled the first line or two of the path away.
            for (width, covered, scrolled) in
                [(42, 27, 0), (20, 5, 0), (20, 0, 1), (42, 0, 1), (24, 0, 2)]
            {
                assert_eq!(
                    normalise::normalise(
                        &wrapped_path(&sandbox, width, covered, scrolled),
                        &volatile
                    ),
                    wrapped_path(&fixed, width, covered, scrolled),
                    "{sandbox} in {width} columns, {covered} covered, {scrolled} scrolled"
                );
            }
        }
    }
}

#[test]
fn only_the_demo_timer_progress_is_read_as_progress() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    let demo = |lines: &str| format!(" demo workspace : ▶ #1 Test\n{lines}");
    let running = demo("│Simulation · step 1/6     │\n");
    assert_eq!(
        normalise::normalise(&running, &none),
        demo("│Simulation · step <n>/6   │\n")
    );
    let statistics = demo(
        "│Execution steps: 18       │\n│Total cost: $0.20 (simulated)  │\n│#1 Done · $0.08  │\n",
    );
    assert_eq!(
        normalise::normalise(&statistics, &none),
        demo(
            "│Execution steps: <n>      │\n│Total cost: <cost> (simulated) │\n│#1 Done · $0.08  │\n"
        )
    );
    // A real project's screen has no timer of this kind: the same words are compared.
    let real = "│Simulation · step 1/6     │\n│Execution steps: 18       │\n";
    assert_eq!(normalise::normalise(real, &none), real);
}

#[test]
fn a_duration_wrapped_by_its_width_reads_like_a_short_one() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    let short = "│Active 1s · waited 2s │\n│3 calls               │\n│done                  │\n│                      │\n╰──────────────────────╯\n";
    let long = "│Active 12s · waited   │\n│10s                   │\n│3 calls               │\n│done                  │\n╰──────────────────────╯\n";
    let short = normalise::normalise(short, &none);
    assert_eq!(normalise::normalise(long, &none), short);
    assert!(short.starts_with("│Active <t> · waited <t>"), "{short}");

    // Beside a dialog, which hides the start of the line the duration wrapped onto.
    let short = "│dialog │ctive 1s · waited 2s│\n│       │3 calls             │\n│       │                    │\n╰───────╯\n";
    let long = "│dialog │ctive 12s · waited  │\n│       │                    │\n│       │3 calls             │\n╰───────╯\n";
    assert_eq!(
        normalise::normalise(long, &none),
        normalise::normalise(short, &none)
    );
    // The History pane behind task details can show only the end of "Active".
    let partial = |duration: &str| format!("│Esc close 42│ive {duration:<7}│\n");
    let expected = partial("<t>");
    assert_eq!(normalise::normalise(&partial("6s"), &none), expected);
    assert_eq!(normalise::normalise(&partial("12s"), &none), expected);

    // "Active" ends its line and the duration begins the next, whatever its length.
    let wrapped = |active: &str| {
        normalise::normalise(
            &format!(
                "││Attempt 1 · Needs input · Active  │\n││{active} · waited 3s{:<1$}│\n",
                "",
                21 - active.len()
            ),
            &none,
        )
    };
    assert_eq!(wrapped("0s"), wrapped("7s"));
    assert_eq!(wrapped("0s"), wrapped("12s"));
    assert!(
        wrapped("0s").contains("││<t> · waited <t>"),
        "{}",
        wrapped("0s")
    );
    let clipped = "│dialog │e 1s · waited 2s│\n";
    assert_eq!(
        normalise::normalise(clipped, &none),
        "│dialog │e <t> · waited <t>│\n"
    );
}

#[test]
fn a_rail_time_cut_by_a_dialog_reads_as_a_zero_time() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    let cut = |rail: &str| normalise::normalise(&format!("│{rail}│found → install│\n"), &none);
    assert_eq!(cut("✓ Setup  1"), "│✓ Setup  0│found → install│\n");
    assert_eq!(cut("✓ Setup 12"), cut("✓ Setup  0"));
    assert_eq!(cut("✗ Repair!×2 4"), cut("✗ Repair!×2  "));
    // A dialog over the beginning of the stage leaves the end of its name, or its time alone.
    let covered = |rail: &str| normalise::normalise(&format!("│#1 Deliver│{rail}│\n"), &none);
    for (shown, read) in [
        ("it  0s → ✗ Push", "it <t> → ✗ Push"),
        ("it 12s → ✗ Push", "it <t> → ✗ Push"),
        ("Commit  3s      ", "Commit <t>      "),
        ("r!×2  4s → ○ Review", "r!×2 <t> → ○ Review"),
        (" 59s → ○ Review", " <t> → ○ Review"),
        ("12s → ○ Review", "<t> → ○ Review"),
        ("2s → ○ Review", "0s → ○ Review"),
        ("s → ○ Review", "s → ○ Review"),
        ("m → ○ Review", "s → ○ Review"),
    ] {
        assert_eq!(covered(shown), format!("│#1 Deliver│{read}│\n"), "{shown}");
    }
    // Text after a border that only looks like one is compared.
    for kept in [
        "retry after  2s → next",
        "limit 30s      ",
        "wait 5s → retry",
    ] {
        assert_eq!(covered(kept), format!("│#1 Deliver│{kept}│\n"));
    }
    // A whole time is a duration, and a stage or repeat count that ends the pane is no time.
    assert_eq!(cut("✓ Setup  1s"), "│✓ Setup <t>│found → install│\n");
    for whole in ["✓ Repair×2", "✓ Setup ", "○ Verify", "✓ Setup   ?"] {
        assert_eq!(cut(whole), format!("│{whole}│found → install│\n"));
    }
}

#[test]
fn only_what_a_storage_pause_measured_reads_as_zeros() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    let pause = |needed: u64, proposal: u64| {
        normalise::normalise(
            &format!(
                "│storage_max_bytes is 1048576 bytes, needed {needed} bytes │\n\
                 │+ Raise to {proposal} and resume · needed 16…│\n\
                 │{proposal}▏   │\n"
            ),
            &none,
        )
    };
    assert_eq!(pause(1_616_555, 4_604_998), pause(1_622_017, 4_621_382));
    assert_eq!(
        pause(1_616_555, 4_604_998),
        "│storage_max_bytes is 1048576 bytes, needed 0000000 bytes │\n\
         │+ Raise to 0000000 and resume · needed 00…│\n\
         │0000000▏   │\n"
    );
    let configured = "│artifact_file_bytes is 1024 bytes, needed 3000000 bytes │\n";
    assert_eq!(normalise::normalise(configured, &none), configured);
}

#[test]
fn launch_storage_waits_compare_only_the_stable_numbers_at_both_sizes() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    for cols in [120, 105] {
        let frame = |used: &str, proposal: &str, minimum: &str, limit: &str| {
            let full = |body: &str| format!("┃{body:<width$}┃\n", width = cols - 2);
            let dialog = |body: &str| {
                let margin = (cols - 78) / 2;
                format!(
                    "│{:<left$}│{body:<76}│{:>right$}│\n",
                    "Budget 0 of",
                    "Proof #12",
                    left = margin - 1,
                    right = cols - 79 - margin,
                )
            };
            let mut screen = dialog(&format!(
                "Storage capacity reserve reached. {used} of {limit} bytes and 9 of 100000"
            ));
            screen += &dialog(&format!(
                "Raise storage_max_bytes from {limit} bytes to {proposal} bytes"
            ));
            screen += &full(&format!(
                "Storage reserve wait: {used} of {limit} bytes and 17 of 100000 files/directories projected at the"
            ));
            // The Workflow panel's Why line, wrapped where each width wraps it.
            let blocked = format!(
                "Why: Another project's storage_max_bytes caps the shared budget at {limit} bytes. Raise it there to at"
            );
            if cols == 105 {
                screen += &full(&blocked);
                screen += &full(&format!("least {minimum} bytes."));
            } else {
                screen += &full(&format!("{blocked} least {minimum}"));
                screen += &full("bytes.");
            }
            screen += &format!(
                "│{:<width$}│\n",
                "3133440 bytes, 12533762 bytes, 6266881 bytes",
                width = cols - 2,
            );
            screen
        };
        for limit in ["1048576", "2097152"] {
            let expected = frame("0000000", "00000000", "0000000", limit);
            for (used, proposal, minimum) in [
                ("3133440", "12533762", "6266881"),
                ("3264512", "13058050", "6529025"),
                ("5000000", "20000002", "10000001"),
                ("25000000", "100000002", "50000001"),
            ] {
                let read = normalise::normalise(&frame(used, proposal, minimum, limit), &none);
                assert_eq!(read, expected, "{cols} columns");
                assert!(read.lines().all(|line| line.chars().count() == cols));
            }
        }
    }
}

#[test]
fn a_dialog_can_cover_the_end_of_launch_storage_byte_counts() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    for cols in [120, 105] {
        let frame = |used: &str, proposal: &str| {
            let mut screen = String::new();
            for left in [
                format!("Storage reserve wait: {used}"),
                format!("Raise storage_max_bytes from 1048576 bytes to {proposal}"),
                "Raise storage_max_bytes from 1048576 bytes to".to_owned(),
                proposal.to_owned(),
            ] {
                let right = cols - 52 - 3;
                screen += &format!("│{left:>52}│{:>right$}│\n", "240 tasks");
            }
            screen
        };
        let expected = frame("000", "0000");
        for (used, proposal) in [("313", "1253"), ("326", "1305")] {
            let read = normalise::normalise(&frame(used, proposal), &none);
            assert_eq!(read, expected, "{cols} columns");
            assert!(read.lines().all(|line| line.chars().count() == cols));
        }
    }
}

#[test]
fn storage_projection_keeps_the_configured_limit_and_visible_width() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    let frame = |bytes, trailing_space, padding| {
        format!(
            "│Queue run · paused · Paused: Resource limit: shared storage capacity reserve reached (projected {bytes} / 1048576{trailing_space}…│\n\
             │  reserve reached (projected {bytes} /…{padding}││Next pane│\n\
             │Check output: projected 872448 / 1048576 bytes│\n"
        )
    };
    let short = frame(872_448, " ", "      ");
    let long = frame(1_245_184, "", "     ");
    let expected = long.replace("1245184", "0000000");
    assert_eq!(normalise::normalise(&short, &none), expected);
    assert_eq!(normalise::normalise(&long, &none), expected);
    // A wider pane wraps before the measurement, and a dialog may cover what follows it.
    let wrapped = |bytes, padding| {
        format!(
            "│  (projected {bytes} / 1048576 bytes, 18 / 100000 files);…{padding}││Next pane│\n\
             │  (projected {bytes}{padding}│Dialog│\n"
        )
    };
    let expected_wrapped = wrapped(1_245_184, "").replace("1245184", "0000000");
    assert_eq!(
        normalise::normalise(&wrapped(876_544, " "), &none),
        expected_wrapped
    );
    assert_eq!(
        normalise::normalise(&wrapped(1_245_184, ""), &none),
        expected_wrapped
    );
    let changed_limit = long.replacen("1048576", "2097152", 1);
    assert_eq!(
        normalise::normalise(&changed_limit, &none),
        expected.replacen("1048576", "2097152", 1)
    );
}

#[test]
fn a_git_rebase_error_identifies_digit_only_and_letter_only_commits() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    for hash in ["6140123", "defaced", "e03169f", "6140123456789"] {
        let screen = format!(
            "│Rebasing (1/1)error: could not apply {hash}... ktask: task #1│\n\
             │6140123 files left unchanged│\n"
        );
        assert_eq!(
            normalise::normalise(&screen, &none),
            format!(
                "│Rebasing (1/1)error: could not apply {}... ktask: task #1│\n\
                 │6140123 files left unchanged│\n",
                "x".repeat(hash.len())
            )
        );
    }
}

#[test]
fn a_hash_its_pane_wraps_reads_as_one_hash_whatever_its_rest_is() {
    let none = Volatile {
        paths: &[],
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    let key = "3f9a6c1e0b7d4825a1c3e5f70294b6d8ac0e1f3357799bbd";
    // The rest alone is digits only, letters only, mixed, or a single character.
    for rest in [
        "70823400",
        "38305277",
        "deadbeef",
        "0",
        "f",
        "7a",
        "1234567890abcdef",
    ] {
        let wide = format!("│• {key}││Goal    │\n│  {rest:<48}││Proof 12 │\n");
        assert_eq!(
            normalise::normalise(&wide, &none),
            format!(
                "│• {}││Goal    │\n│  {:<48}││Proof 12 │\n",
                "x".repeat(key.len()),
                "x".repeat(rest.len())
            ),
            "{rest}"
        );
        // Under a dialog, which leaves the beginning of the key and all of its rest.
        let covered = format!("│• {}│✓ Verify │\n│  {rest:<18}│✓ Review │\n", &key[..18]);
        assert_eq!(
            normalise::normalise(&covered, &none),
            format!(
                "│• {}│✓ Verify │\n│  {:<18}│✓ Review │\n",
                "x".repeat(18),
                "x".repeat(rest.len())
            ),
            "{rest}"
        );
    }
    // Three lines of one hash, the middle one digits only.
    let three = "│tree 0a1b2c3d4e5f6a7b│\n│12345678901234567890│\n│00112233            │\n";
    assert_eq!(
        normalise::normalise(three, &none),
        "│tree xxxxxxxxxxxxxxxx│\n│xxxxxxxxxxxxxxxxxxxx│\n│xxxxxxxx            │\n"
    );
    // What the pane wrapped is long enough to be a hash although it has only digits.
    let digits = "│• 123456789012345678│✓ Verify │\n│  70823400          │✓ Review │\n";
    assert_eq!(
        normalise::normalise(digits, &none),
        "│• xxxxxxxxxxxxxxxxxx│✓ Verify │\n│  xxxxxxxx          │✓ Review │\n"
    );
    // A fixture's commit of one repeated digit is compared when its pane does not wrap it.
    let fixture = "│Push confirmed for 2222222222222222222222222222222222222222  │\n";
    assert_eq!(normalise::normalise(fixture, &none), fixture);
    // A number that ends its pane is no hash, and neither is the number below it.
    let numbers = "│Defaults 17179869184│\n│1048576 bytes       │\n";
    assert_eq!(normalise::normalise(numbers, &none), numbers);
    // A hash that does not reach the end of its pane has no rest below.
    let ended = "│tree 0a1b2c3d4e5f6a7b │\n│1048576 bytes         │\n";
    assert_eq!(
        normalise::normalise(ended, &none),
        "│tree xxxxxxxxxxxxxxxx │\n│1048576 bytes         │\n"
    );
}

#[test]
fn normalisation_keeps_what_a_change_could_alter() {
    // A sandbox whose random name ends like the text of a help line.
    let paths =
        normalise::sandbox_paths(&format!("/tmp/{}/run-AbCdEj", normalise::sandboxes("/tmp")));
    let none = Volatile {
        paths: &paths,
        checkout: "/nowhere/to/be/seen",
        version: "9.9.9",
    };
    for screen in [
        "│Model: codex/example                      │\n",
        "│Task time limit: 30m 00s                  │\n",
        "│automatic retry 1/2 after 1s               │\n",
        "│Check saved: build (timeout 600000 ms)     │\n",
        "│Defaults 17179869184 · #12 defaced         │\n",
        "│Resume refused                             │\n",
        "│Attempt 1 · step 6/6 · Cost $2.00          │\n",
        "│Help    ╯j/k or arrows: move               │\n",
        "│0123456789 is task output                  │\n",
        "│abcdefghij is task output                  │\n",
    ] {
        assert_eq!(normalise::normalise(screen, &none), screen);
    }
}
