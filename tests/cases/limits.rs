//! Resource limits: they stop a runaway producer and nothing else, they are stored settings,
//! and a pause they cause is not repeated unchanged. Every limit here is small and explicit.
use super::*;

const ESCALATE: &str = "The use is not something a worker repair would change";

fn escalate(f: &Fixture) -> Result {
    f.breach_judgment(serde_json::json!({"action": "escalate", "reason": ESCALATE}))
}

/// How often the project check ran.
fn check_runs(f: &Fixture) -> String {
    fs::read_to_string(f.scratch.path().join("check-runs")).unwrap_or_default()
}

fn check(f: &Fixture, command: &str) -> Result {
    f.ok(&["check-set", "build", "--command", command])?;
    Ok(())
}

fn setting(f: &Fixture, limit: &str) -> Result<Value> {
    Ok(f.ok(&["limits", limit])?["limits"][0].clone())
}

/// A passing check whose transcript is larger than twice a 1 KiB per-file limit.
fn pending_transcript_fixture(title: &str) -> Result<Fixture> {
    let f = Fixture::new()?;
    escalate(&f)?;
    check(
        &f,
        "printf x >> \"$HOME/check-runs\"; head -c 3000 /dev/zero | tr '\\000' y; test -f result.txt",
    )?;
    f.ok(&["limits", "artifact_file_bytes", "--value", "1024"])?;
    f.add(title)?;
    Ok(f)
}

fn paused_producer_fixture(title: &str) -> Result<Fixture> {
    let f = Fixture::new()?;
    escalate(&f)?;
    check(
        &f,
        "printf x >> \"$HOME/check-runs\"; head -c 3000000 /dev/zero > \"$TMPDIR/flood.bin\"; if [ ! -f \"$HOME/flooded\" ]; then touch \"$HOME/flooded\"; exec sleep infinity; fi; test -f result.txt",
    )?;
    f.ok(&["limits", "scratch_bytes", "--value", "1048576"])?;
    f.add(title)?;
    Ok(f)
}

const SIZES: [(u16, u16); 2] = [(120, 36), (80, 24)];

#[test]
fn a_passing_check_with_too_much_evidence_completes_with_a_full_manifest() -> Result {
    let f = Fixture::new()?;
    f.keep_evidence_packets()?;
    f.ok(&[
        "limits",
        "artifact_attempt_files",
        "--value",
        "3",
        "--ceiling",
        "3",
    ])?;
    // 305 files: more than the 256 entries a separate scan limit once allowed.
    check(
        &f,
        "printf x >> \"$HOME/check-runs\"; d=\"$KTASK_ARTIFACT_DIR\"; printf '\\211PNG\\r\\n\\032\\n' > \"$d/a-screen.png\"; head -c 64 /dev/zero > \"$d/b.bin\"; printf 'notes\\n' > \"$d/notes.txt\"; printf 'other\\n' > \"$d/other.txt\"; printf 'ran\\n' > \"$d/z-check.log\"; i=0; while [ $i -lt 300 ]; do : > \"$d/zz-$i\"; i=$((i+1)); done; test -f result.txt",
    )?;
    f.add("Keep more check evidence than allowed")?;
    let run = f.process().args(["run"]).output()?;
    assert!(run.status.success(), "{run:?}");
    let task = f.ok(&["show", "1", "--manifest"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert_eq!(check_runs(&f), "x");
    let truncated = &task["attempts"][0]["truncated_evidence"];
    assert_eq!(truncated["total_files"], 305, "{truncated}");
    assert_eq!(truncated["archived_files"], 3, "{truncated}");
    let files = task["evidence_manifest"][0]["files"].as_array().unwrap();
    assert_eq!(files.len(), 305);
    assert!(
        files.iter().all(|file| file["size_bytes"].is_u64()
            && file["checksum_sha256"]
                .as_str()
                .is_some_and(|sum| sum.len() == 64)),
        "every file has a size and checksum, archived or not"
    );
    let archived: Vec<_> = files
        .iter()
        .filter(|file| file["omitted"].is_null())
        .map(|file| file["name"].as_str().unwrap())
        .collect();
    assert_eq!(archived, ["z-check.log", "notes.txt", "other.txt"]);
    // Text before images before anything else.
    let order: Vec<_> = files
        .iter()
        .map(|file| file["name"].as_str().unwrap())
        .collect();
    assert_eq!(order[303..], ["a-screen.png", "b.bin"]);
    let shown = f.process().args(["show", "1"]).output()?;
    let shown = String::from_utf8(shown.stdout)?;
    assert!(
        shown.contains("Evidence truncated: 3 of 305 files archived"),
        "{shown}"
    );
    for role in ["review", "validation"] {
        let prompt = fs::read_to_string(f.scratch.path().join(format!("prompt-{role}")))?;
        assert!(
            prompt.contains("Supervisor fact: Evidence truncated: 3 of 305 files archived"),
            "{role}: {prompt}"
        );
        assert_eq!(f.packet_text(role, "manifest.jsonl")?.lines().count(), 305);
    }
    assert!(breaches(&f)?.is_empty());
    f.guardian_finished()?;
    f.no_scratch()?;
    Ok(())
}

#[test]
fn an_unchanged_deterministic_breach_is_refused_until_the_limit_is_raised() -> Result {
    let f = Fixture::new()?;
    escalate(&f)?;
    check(
        &f,
        "printf x >> \"$HOME/check-runs\"; head -c 3000000 /dev/zero > \"$TMPDIR/flood.bin\"; if [ ! -f \"$HOME/flooded\" ]; then touch \"$HOME/flooded\"; exec sleep infinity; fi; test -f result.txt",
    )?;
    f.ok(&["limits", "scratch_bytes", "--value", "1048576"])?;
    f.add("Repeat no deterministic breach")?;
    let run = f.process().args(["run"]).output()?;
    assert!(run.status.success(), "{run:?}");
    let task = f.ok(&["show", "1"])?;
    let pause = &task["attempts"][0]["resource_pause"];
    assert_eq!(pause["limit"], "scratch_bytes", "{task}");
    assert_eq!(pause["value"], 1_048_576);
    assert!(pause["measured"].as_u64().unwrap() >= 3_000_000, "{pause}");
    assert_eq!(pause["deterministic"], true);
    assert_eq!(pause["proposal"], 4_194_304, "the ceiling covers the need");
    assert_eq!(check_runs(&f), "x");

    let refused = f.process().args(["run"]).output()?;
    assert_eq!(refused.status.code(), Some(4), "{refused:?}");
    let error = String::from_utf8(refused.stderr)?;
    assert!(
        error.contains("Resume refused: scratch_bytes is 1048576 bytes, needed")
            && error.contains("ktask run --raise"),
        "{error}"
    );
    assert_eq!(check_runs(&f), "x", "the check is not re-run");
    for (value, expected) in [("100", "must be above"), ("999999999", "owner ceiling")] {
        let rejected = f.process().args(["run", "--raise", value]).output()?;
        assert_eq!(rejected.status.code(), Some(4), "{rejected:?}");
        assert!(
            String::from_utf8(rejected.stderr)?.contains(expected),
            "{value}"
        );
    }

    let raised = f.process().args(["run", "--raise"]).output()?;
    assert!(raised.status.success(), "{raised:?}");
    assert!(String::from_utf8(raised.stdout)?.contains("Raised scratch_bytes from 1048576"),);
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(check_runs(&f), "xx");
    let limit = setting(&f, "scratch_bytes")?;
    assert_eq!(
        (limit["value"].as_u64(), limit["source"].as_str()),
        (Some(4_194_304), Some("project"))
    );
    f.guardian_finished()?;
    f.no_scratch()?;
    Ok(())
}

#[test]
fn an_oversized_transcript_stays_pending_without_pausing_the_finished_check() -> Result {
    let f = pending_transcript_fixture("Archive the recorded check later")?;
    f.keep_evidence_packets()?;
    f.provider("read-pending-check")?;
    f.ok(&["run"])?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert!(task["attempts"][0]["resource_pause"].is_null(), "{task}");
    let path = f.packet_text("review", "steps.jsonl")?;
    assert!(
        path.contains("artifact_file_bytes") && path.contains("per-artifact limit"),
        "{path}"
    );
    let references = pending_references(&f, "review")?;
    assert_eq!(references.len(), 1);
    assert_eq!(read_transcript(&f, &references[0])?, "y".repeat(3000));
    let from_sandbox: Value =
        serde_json::from_slice(&fs::read(f.scratch.path().join("read-pending-check.json"))?)?;
    assert_eq!(from_sandbox["text"], "y".repeat(37));
    assert_eq!(from_sandbox["next_offset"], 74);
    assert!(f.packet_artifact("review", "build").is_err());

    f.ok(&["limits", "artifact_file_bytes", "--value", "8192"])?;
    f.ok(&["run"])?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(check_runs(&f), "x", "the passed check is not run again");
    assert_eq!(
        f.db()?.connection().query_row(
            "SELECT count(*) FROM attempt_steps WHERE role='check'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    assert!(
        task["attempts"][0]["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|artifact| artifact["name"] == "build" && artifact["size_bytes"] == 3000),
        "{task}"
    );
    // The same reference reads the archive even after the database rows are gone.
    f.db()?.connection().execute(
        "DELETE FROM attempt_output WHERE attempt_id=1 AND stream='stdout' AND length(content)=3000",
        [],
    )?;
    assert_eq!(read_transcript(&f, &references[0])?, "y".repeat(3000));
    f.ok(&["retention", "0"])?;
    f.ok(&["storage", "--apply"])?;
    let pruned = f.process().arg("evidence").arg(&references[0]).output()?;
    assert!(!pruned.status.success());
    assert!(String::from_utf8(pruned.stderr)?.contains("was pruned"));
    f.guardian_finished()?;
    f.no_scratch()?;
    Ok(())
}

fn pending_references(f: &Fixture, role: &str) -> Result<Vec<PathBuf>> {
    let packet = fs::read_to_string(f.scratch.path().join(format!("packet-{role}")))?;
    let steps = fs::read_to_string(Path::new(&packet).join("steps.jsonl"))?;
    let mut references = Vec::new();
    for line in steps.lines() {
        let item: Value = serde_json::from_str(line)?;
        if let Some(reference) = item["pending_transcript"]["path"].as_str() {
            let name = Path::new(reference).file_name().unwrap();
            references.push(Path::new(&packet).join(name));
        }
    }
    Ok(references)
}

fn read_transcript(f: &Fixture, path: &Path) -> Result<String> {
    let path = path.to_str().unwrap();
    let mut text = String::new();
    let mut offset = 0;
    loop {
        let page = f.ok(&[
            "evidence",
            path,
            "--offset",
            &offset.to_string(),
            "--limit",
            "37",
        ])?;
        text.push_str(page["text"].as_str().unwrap());
        if page["eof"] == true {
            return Ok(text);
        }
        let next = page["next_offset"].as_u64().unwrap();
        assert!(next > offset);
        offset = next;
    }
}

#[test]
fn a_limit_raised_from_the_cli_is_honoured_by_a_tui_started_resume() -> Result {
    let f = paused_producer_fixture("Resume from the terminal")?;
    f.ok(&["run"])?;
    f.state("paused")?;
    f.supervisor_stopped()?;
    let attempt = f.ok(&["show", "1"])?["attempts"][0]["id"].clone();
    f.ok(&[
        "limits",
        "scratch_bytes",
        "--value",
        "4194304",
        "--ceiling",
        "8388608",
    ])?;
    let raised_pause = f.scratch.snapshot()?;
    for (cols, rows) in SIZES {
        for mouse in [false, true] {
            raised_pause.restore()?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            let resumed_bar = "[r Resume] [+ Raise and resume]";
            let raised = t.screen("Resume leads after an external increase", |s| {
                s.contains("│Why: Limit scratch_bytes")
                    && s.lines()
                        .nth(usize::from(rows - 3))
                        .is_some_and(|line| line.starts_with(resumed_bar))
            })?;
            crate::support::record("RESUME AND OPTIONAL RAISE", mouse, &raised);
            let raise_button = if cols == 80 {
                "+ Raise"
            } else {
                "+ Raise and resume"
            };
            if cols == 80 {
                t.resize(70, 22)?;
                let closed = t.screen("minimum size with output closed", |s| {
                    s.lines().count() == 22 && s.contains("[o Log]")
                })?;
                assert!(
                    closed
                        .lines()
                        .rev()
                        .nth(2)
                        .unwrap()
                        .starts_with("[r Resume] [+ Raise and resume] [p Pause] [s Stop] [o Log]"),
                    "{closed}"
                );
                support::record("RESUME WITH OUTPUT CLOSED", mouse, &closed);
            }
            press(&mut t, mouse, "o Log", "o")?;
            let opened = t.screen("open capacity log", |s| s.contains("╭ Log · following"))?;
            assert!(!opened.contains("[End Follow]"), "{opened}");
            support::record("RESUME WITH LOG OPEN", mouse, &opened);
            if mouse {
                let (_, row) = support::location(&opened, "╭ Log · following")?;
                t.wheel(false, 2, row as u16 + 1)?;
            } else {
                t.send("\x1b[A")?;
            }
            let scrolled = t.screen("capacity log offers Follow", |s| {
                s.contains("╭ Log · scrolled")
            })?;
            assert_eq!(scrolled.matches("[End Follow]").count(), 1, "{scrolled}");
            assert_eq!(scrolled.matches("[Enter Details]").count(), 1, "{scrolled}");
            let bar = scrolled.lines().rev().nth(2).unwrap();
            assert!(
                bar.starts_with(&format!("[r Resume] [{raise_button}] [p Pause]"))
                    && bar.contains("[o Report]"),
                "{scrolled}"
            );
            support::record("RESUME WITH LOG SCROLLED", mouse, &scrolled);
            if mouse {
                t.click("[End Follow]")?;
            } else {
                t.send("\x1b[F")?;
            }
            let following = t.screen("capacity log follows again", |s| {
                s.contains("╭ Log · following")
            })?;
            assert!(!following.contains("[End Follow]"), "{following}");
            support::record("RESUME WITH LOG FOLLOWING", mouse, &following);
            assert!(
                following
                    .lines()
                    .rev()
                    .nth(2)
                    .unwrap()
                    .starts_with(&format!(
                        "[r Resume] [{raise_button}] [p Pause] [s Stop] [o Report]"
                    )),
                "{following}"
            );
            if mouse {
                t.click("[s Stop]")?;
            } else {
                t.send("s")?;
            }
            let stop = t.screen("Stop opens from the capacity log", |s| {
                s.contains("Stop #1 Resume from the terminal") && s.contains("Reason (optional)")
            })?;
            if cols == 80 {
                support::record("STOP FROM CAPACITY LOG", mouse, &stop);
            }
            press(&mut t, mouse, "Cancel", "\x1b")?;
            t.screen("Stop closes without changing the capacity wait", |s| {
                !s.contains("Reason (optional)") && s.contains("╭ Log · following")
            })?;
            if cols == 80 {
                press(&mut t, mouse, raise_button, "+")?;
                t.screen("Compact raise opens the full dialog", |s| {
                    s.contains("╭ Raise and resume") && s.contains("8388608")
                })?;
                press(&mut t, mouse, "Cancel", "\x1b")?;
                t.screen("Compact raise closes", |s| {
                    !s.contains("╭ Raise and resume")
                })?;
            }
            press(&mut t, mouse, "o Report", "o")?;
            let report = t.screen("capacity report opens", |s| s.contains("╭ Report "))?;
            if cols == 80 {
                assert!(
                    report
                        .lines()
                        .rev()
                        .nth(2)
                        .unwrap()
                        .starts_with("[r Resume] [+ Raise and resume] [p Pause] [s Stop] [o Log]"),
                    "{report}"
                );
                support::record("RESUME WITH REPORT OPEN", mouse, &report);
            }
            press(&mut t, mouse, "o Log", "o")?;
            t.screen("capacity log reopens", |s| s.contains("╭ Log · following"))?;
            press(&mut t, mouse, "Esc Close", "\x1b")?;
            let closed = t.screen("capacity log closes", |s| {
                !s.contains("╭ Log ·") && !s.contains("╭ Report") && s.contains("[o Log]")
            })?;
            assert!(!closed.contains("[End Follow]"), "{closed}");
            if cols == 80 {
                t.resize(cols, rows)?;
                t.screen("original size restored", |s| {
                    s.lines().count() == usize::from(rows)
                })?;
            }
            press(&mut t, mouse, "+ Raise and resume", "+")?;
            t.screen("Optional raise opens", |s| {
                s.contains("╭ Raise and resume") && s.contains("8388608")
            })?;
            t.send("\x1b")?;
            t.screen("Optional raise closes", |s| {
                !s.contains("╭ Raise and resume")
            })?;

            f.ok(&["limits", "scratch_bytes", "--ceiling", "4194304"])?;
            let capped = t.screen("Raise still offers its explanation at the ceiling", |s| {
                s.contains("│Why: Limit scratch_bytes")
                    && s.lines()
                        .nth(usize::from(rows - 3))
                        .is_some_and(|line| line.starts_with(resumed_bar))
            })?;
            crate::support::record("RESUME AND RAISE EXPLANATION", mouse, &capped);
            press(&mut t, mouse, "+ Raise and resume", "+")?;
            t.screen("Ceiling explanation opens", |s| {
                s.contains("╭ Raise and resume") && s.contains("ceiling")
            })?;
            t.send("\x1b")?;
            t.screen("Ceiling explanation closes", |s| {
                !s.contains("╭ Raise and resume")
            })?;
            press(&mut t, mouse, "r Resume", "r")?;
            f.state("succeeded")?;
            assert_eq!(check_runs(&f), "xx");
            let finished = f.ok(&["show", "1"])?;
            assert_eq!(finished["attempts"].as_array().unwrap().len(), 1);
            assert_eq!(finished["attempts"][0]["id"], attempt);
            f.supervisor_stopped()?;
            t.screen("resumed task completed", |s| s.contains("Queue complete."))?;
            t.send("q")?;
            t.finish()?;
            f.no_scratch()?;
        }
    }
    Ok(())
}

fn assert_raise_leads(screen: &str, rows: u16) {
    let bar = screen
        .lines()
        .nth(usize::from(rows - 3))
        .unwrap_or_default();
    assert!(bar.starts_with("[+ Raise and resume]"), "{screen}");
}

#[test]
#[ignore = "Flaky: the resource-refused frame sometimes lacks the Current Workflow rail row under full-suite load; see #641"]
fn resource_pause_and_raise_and_resume_by_keyboard_and_mouse_at_both_sizes() -> Result {
    for (cols, rows) in SIZES {
        for mouse in [false, true] {
            let f = paused_producer_fixture("Raise and resume the pause")?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            t.screen("task ready", |s| s.contains("[r Run]"))?;
            if mouse {
                t.click_action("r Run")?;
            } else {
                t.send("r")?;
            }
            let paused = t.screen("pause with its limit", |s| {
                s.contains("Limit scratch_bytes")
                    && s.contains("now 1048576 · needed")
                    && s.contains("[+ Raise and resume]")
            })?;
            assert_raise_leads(&paused, rows);
            crate::support::record("resource-pause", mouse, &paused);
            f.supervisor_stopped()?;

            // The direct shortcut still explains why an unchanged resume is refused.
            t.send("r")?;
            let refused = t.screen("plain resume refused", |s| {
                s.contains("Resume refused") && s.contains("New value")
            })?;
            crate::support::record("resource-refused", mouse, &refused);
            if mouse {
                t.click("Cancel")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("refusal closed", |s| !s.contains("New value"))?;
            press(&mut t, mouse, "2 Queue", "2")?;
            let queued = t.screen("queued resource pause", |s| s.contains("Queue · 1 shown"))?;
            let bar = queued.lines().nth(usize::from(rows - 3)).unwrap();
            assert!(
                bar.starts_with("#1 [Enter Details]") && bar.contains("[+ Raise and resume]"),
                "{queued}"
            );
            crate::support::record("resource-pause-queue", mouse, &queued);
            press(&mut t, mouse, "+ Raise and resume", "+")?;
            let dialog = t.screen("raise dialog", |s| {
                s.contains("New value") && s.contains("4194304") && s.contains("[Raise and resume]")
            })?;
            crate::support::record("resource-raise", mouse, &dialog);
            assert_eq!(check_runs(&f), "x");
            if mouse {
                t.click("Raise and resume")?;
            } else {
                t.send("\r")?;
            }
            f.state("succeeded")?;
            assert_eq!(check_runs(&f), "xx", "the interrupted check is rerun once");
            assert_eq!(setting(&f, "scratch_bytes")?["value"], 4194304);
            f.supervisor_stopped()?;
            press(&mut t, mouse, "1 Current", "1")?;
            let done = t.screen("queue complete", |s| {
                s.contains("Queue complete") && s.contains("Queue run · complete")
            })?;
            crate::support::record("resource-resumed", mouse, &done);
            t.send("q")?;
            t.finish()?;
            f.no_scratch()?;
        }
    }
    Ok(())
}

#[test]
fn configuration_edits_limits_and_warns_by_keyboard_and_mouse_at_both_sizes() -> Result {
    let f = Fixture::new()?;
    check(
        &f,
        "for n in 1 2 3; do printf p > \"$KTASK_ARTIFACT_DIR/proof-$n.txt\"; done; test -f result.txt",
    )?;
    f.add("Measure the evidence a task needs")?;
    f.ok(&["run"])?;
    let second_limit = "artifact_attempt_bytes";
    let used = setting(&f, second_limit)?["high_water"].as_u64().unwrap();
    f.ok(&["limits", second_limit, "--value", &used.to_string()])?;
    shared_limit_warning(&f)?;
    let mut expected = 6;
    for (cols, rows) in SIZES.into_iter().chain([(70, 22)]) {
        for mouse in [false, true] {
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            t.screen("started", |s| s.contains("Queue complete"))?;
            if mouse {
                t.click("9 Config")?;
            } else {
                t.send("9")?;
            }
            t.screen("configuration", |s| s.contains("╭ Config "))?;
            if mouse {
                t.click_action("R Limits")?;
            } else {
                t.send("R")?;
            }
            let overview = t.screen("limits overview", |s| {
                s.contains("Limit to edit") && s.contains("scratch_bytes: ")
            })?;
            crate::support::record("limits-overview", mouse, &overview);
            let names = [
                "scratch_bytes",
                "scratch_entries",
                "artifact_file_bytes",
                "artifact_attempt_bytes",
                "artifact_attempt_files",
            ];
            for pair in names.windows(2) {
                if mouse {
                    t.click(&format!("< {} >", pair[0]))?;
                } else {
                    t.send(" ")?;
                }
                t.screen("next limit chosen", |s| {
                    s.split_once("Limit to edit")
                        .is_some_and(|(_, field)| field.contains(&format!("< {} >", pair[1])))
                })?;
            }
            if mouse {
                t.click("Apply")?;
            } else {
                t.send("\r")?;
            }
            let form = t.screen("limit form", |s| {
                s.contains("Resource limit · artifact_attempt_files") && s.contains("Project value")
            })?;
            crate::support::record("limits-form", mouse, &form);
            if mouse {
                t.click("Project value")?;
            }
            // Ctrl-A clears the field before the new value.
            t.send(&format!("\x01{expected}"))?;
            t.screen("value typed", |s| {
                s.split_once("Project value")
                    .and_then(|(_, rest)| rest.split_once("Project ceiling"))
                    .is_some_and(|(field, _)| field.contains(&expected.to_string()))
            })?;
            if mouse {
                t.click("Apply")?;
            } else {
                t.send("\r")?;
            }
            // The task needed four files (three proofs and its transcript).
            let saved = t.screen("saved with a warning", |s| {
                s.contains(&format!("Saved artifact_attempt_files: {expected}"))
                    && s.contains("Limit warnings: 2")
            })?;
            crate::support::record("limits-saved", mouse, &saved);
            assert_eq!(setting(&f, "artifact_attempt_files")?["value"], expected);
            if cols == 70 {
                for name in [second_limit, "artifact_attempt_files"] {
                    let selected = crate::configuration::select_setting(&mut t, mouse, name)?;
                    assert!(selected.contains(&format!("› {name}: ! ")), "{selected}");
                    let details = selected
                        .lines()
                        .map(|line| line.trim_matches('│').trim())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let json = setting(&f, name)?;
                    let warning = json["warning"].as_str().unwrap();
                    assert!(
                        details.contains(&format!("Limit warning: {warning}")),
                        "{selected}"
                    );
                    crate::support::record(name, mouse, &selected);
                }
            }
            t.send("q")?;
            t.finish()?;
            // Still under twice the four files used, so the warning stays.
            expected = if expected == 7 { 4 } else { expected + 1 };
        }
    }
    Ok(())
}

fn shared_limit_warning(f: &Fixture) -> Result {
    for (cols, rows) in [(70, 22), (120, 36)] {
        for mouse in [false, true] {
            let limit = "artifact_attempt_files";
            f.ok(&["limits", limit, "--value", "12", "--instance"])?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            let activate = |t: &mut Terminal, key, label| {
                if mouse {
                    t.click_action(label)
                } else {
                    t.send(key)
                }
            };
            t.screen("project opened", |s| s.contains("Queue complete"))?;
            activate(&mut t, "9", "9 Config")?;
            t.screen("project configuration", |s| {
                s.contains("╭ Config · This project")
            })?;
            activate(&mut t, "\x1b[C", "Defaults for new projects")?;
            let defaults = t.screen("warning on defaults", |s| {
                s.contains("╭ Config · Defaults for new projects")
                    && s.contains("Limit warnings: 1 · see This project")
            })?;
            crate::support::record(
                "Defaults show project limit warning count",
                mouse,
                &defaults,
            );
            activate(&mut t, "\x1b[C", "Shared instance")?;
            t.screen("shared configuration", |s| {
                s.contains("╭ Config · Shared instance")
            })?;
            crate::configuration::select_setting(&mut t, mouse, limit)?;
            activate(&mut t, "\r", "Enter Edit")?;
            t.screen("shared limit form", |s| {
                s.contains("Instance default value")
            })?;
            t.send("\x016")?;
            activate(&mut t, "\x13", "Apply")?;
            let shared = t.screen("warning after shared save", |s| {
                s.contains("Saved artifact_attempt_files: 6 files")
                    && s.contains("Limit warnings: 2 · see This project")
            })?;
            crate::support::record(
                "Shared save shows project limit warning count",
                mouse,
                &shared,
            );
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}

#[test]
fn limits_command_stores_project_and_instance_values_and_warns_at_task_start() -> Result {
    let f = Fixture::new()?;
    let other = f.second_project("other")?;
    let all = f.ok(&["limits"])?;
    let names: Vec<_> = all["limits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|limit| limit["limit"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "scratch_bytes",
            "scratch_entries",
            "artifact_file_bytes",
            "artifact_attempt_bytes",
            "artifact_attempt_files",
            "output_bytes",
            "output_rows",
            "runner_log_bytes"
        ]
    );
    f.ok(&["limits", "output_rows", "--value", "500", "--instance"])?;
    let shared = f.ok_in(&other, &["limits", "output_rows"])?["limits"][0].clone();
    assert_eq!(
        (shared["value"].as_u64(), shared["source"].as_str()),
        (Some(500), Some("instance"))
    );
    f.ok(&[
        "limits",
        "output_rows",
        "--value",
        "900",
        "--ceiling",
        "950",
    ])?;
    let own = setting(&f, "output_rows")?;
    assert_eq!(
        (
            own["value"].as_u64(),
            own["ceiling"].as_u64(),
            own["source"].as_str()
        ),
        (Some(900), Some(950), Some("project"))
    );
    assert_eq!(
        f.ok_in(&other, &["limits", "output_rows"])?["limits"][0]["value"],
        500
    );
    let below = f
        .process()
        .args(["limits", "output_rows", "--value", "960"])
        .output()?;
    assert_eq!(below.status.code(), Some(4), "{below:?}");
    f.ok(&["limits", "output_rows", "--reset"])?;
    assert_eq!(setting(&f, "output_rows")?["source"], "instance");
    let overridden = f
        .process()
        .env("KTASK_OUTPUT_ROWS", "77")
        .args(["--json", "limits", "output_rows"])
        .output()?;
    let overridden: Value = serde_json::from_slice(&overridden.stdout)?;
    assert_eq!(overridden["data"]["limits"][0]["source"], "env");
    assert_eq!(overridden["data"]["limits"][0]["value"], 77);
    let text = f.process().args(["limits"]).output()?;
    assert!(String::from_utf8(text.stdout)?.contains("output_rows\t500\t2000\tinstance\t-"));

    check(
        &f,
        "for n in 1 2 3; do printf p > \"$KTASK_ARTIFACT_DIR/proof-$n.txt\"; done; test -f result.txt",
    )?;
    f.add("Record what a task needs")?;
    f.ok(&["run"])?;
    assert_eq!(setting(&f, "artifact_attempt_files")?["high_water"], 4);
    f.ok(&["limits", "artifact_attempt_files", "--value", "5"])?;
    let warned = setting(&f, "artifact_attempt_files")?;
    assert!(
        warned["warning"]
            .as_str()
            .unwrap()
            .contains("less than twice"),
        "{warned}"
    );
    f.add("Warn before the next task")?;
    f.ok(&["run"])?;
    assert!(f.db()?.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM attempt_output WHERE attempt_id=2 AND content LIKE 'Limit warning: artifact_attempt_files%')",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    Ok(())
}

#[test]
fn a_stored_scratch_limit_still_stops_a_runaway_producer() -> Result {
    let f = Fixture::new()?;
    escalate(&f)?;
    f.provider("scratch-continuing-bytes")?;
    f.ok(&["limits", "scratch_bytes", "--value", "65536"])?;
    f.add("Stop the runaway producer")?;
    let run = f.process().args(["run"]).output()?;
    assert!(run.status.success(), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stdout).contains("managed scratch exceeded"));
    assert_eq!(breaches(&f)?[0].0, "scratch_bytes");
    assert_eq!(f.ok(&["show", "1"])?["status"], "paused");
    f.guardian_finished()?;
    f.no_scratch()?;
    Ok(())
}

#[test]
fn kept_evidence_is_archived_or_recorded_as_truncated_when_the_runner_continues() -> Result {
    let f = Fixture::new()?;
    f.add("Leave evidence behind")?;
    f.ok(&["run"])?;
    let kept = f.scratch.path().join("kept-evidence");
    fs::create_dir(&kept)?;
    fs::write(kept.join("late.txt"), "saved after an interruption\n")?;
    let gone = f.scratch.path().join("gone-evidence");
    for (step, source) in [(900, &kept), (901, &gone)] {
        f.db()?.connection().execute(
            "INSERT INTO evidence_collections(attempt_id,relative_prefix,source_path,source_tree,state) VALUES (1,?1,?2,?3,'collecting')",
            rusqlite::params![
                format!("evidence/attempt-1/step-{step}"),
                source.as_os_str().as_encoded_bytes(),
                "a".repeat(40)
            ],
        )?;
    }
    f.add("Continue the runner")?;
    f.ok(&["run"])?;
    assert!(!kept.exists());
    let task = f.ok(&["show", "1"])?;
    assert!(
        task["attempts"][0]["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|artifact| artifact["name"] == "late.txt"),
        "{task}"
    );
    assert!(
        task["attempts"][0]["truncated_evidence"]["note"]
            .as_str()
            .unwrap()
            .contains("the retained files are gone"),
        "{task}"
    );
    Ok(())
}

#[test]
fn truncated_evidence_is_shown_in_current_history_and_details() -> Result {
    for (cols, rows) in SIZES {
        for mouse in [false, true] {
            truncated_evidence_in_terminal(cols, rows, mouse)?;
        }
    }
    Ok(())
}

fn truncated_evidence_in_terminal(cols: u16, rows: u16, mouse: bool) -> Result {
    let f = paused_producer_fixture("Show what was left out")?;
    f.ok(&[
        "limits",
        "artifact_attempt_files",
        "--value",
        "2",
        "--ceiling",
        "2",
    ])?;
    check(
        &f,
        "if [ ! -f \"$HOME/proof-created\" ]; then touch \"$HOME/proof-created\"; for n in 1 2 3 4 5; do printf p > \"$KTASK_ARTIFACT_DIR/proof-$n.txt\"; done; head -c 3000000 /dev/zero > \"$TMPDIR/flood.bin\"; exec sleep infinity; fi; test -f result.txt",
    )?;
    f.ok(&["run"])?;
    f.state("paused")?;
    let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
    if mouse {
        t.screen("current tab", |s| s.contains("1 Current"))?;
        t.click("2 Queue")?;
        t.screen("queue opened", |s| s.contains("Queue · 1 shown"))?;
        t.click("1 Current")?;
    }
    let current = t.screen("current evidence", |s| s.contains("Truncated evidence 2/5"))?;
    crate::support::record("evidence-current", mouse, &current);
    t.send("q")?;
    t.finish()?;
    f.ok(&["limits", "scratch_bytes", "--value", "4194304"])?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
    t.screen("started", |s| s.contains("Queue complete"))?;
    if mouse {
        t.click("3 History")?;
    } else {
        t.send("3")?;
    }
    t.screen("history", |s| s.contains("History · 1 shown"))?;
    if mouse {
        t.click_action("Enter Details")?;
    } else {
        t.send("\r")?;
    }
    let details = t.screen("details evidence", |s| {
        s.contains("Task details") && s.contains("Evidence truncated: 2 of 5 files archived")
    })?;
    crate::support::record("evidence-history", mouse, &details);
    t.send("\x1b")?;
    t.screen("details closed", |s| !s.contains("Task details"))?;
    t.send("q")?;
    t.finish()?;
    f.no_scratch()?;
    Ok(())
}

/// What a refused or repeated run must not add to.
fn recorded_work(f: &Fixture) -> Result<(i64, i64, i64)> {
    Ok(f.db()?.connection().query_row(
        "SELECT (SELECT count(*) FROM attempts),(SELECT count(*) FROM attempt_steps),(SELECT count(*) FROM attempt_output)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

fn storage_budget(f: &Fixture) -> Result<u64> {
    Ok(f.ok(&["storage"])?["preview"]["policy"]["max_bytes"]
        .as_u64()
        .ok_or("storage budget")?)
}

/// The pause names the storage budget, its value, the need and a covering proposal.
fn storage_pause(f: &Fixture) -> Result<Value> {
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "paused", "{task}");
    let pause = task["attempts"][0]["resource_pause"].clone();
    assert_eq!(pause["limit"], "storage_max_bytes", "{task}");
    assert_eq!(pause["deterministic"], true, "{pause}");
    let number = |name: &str| {
        pause[name]
            .as_u64()
            .ok_or_else(|| format!("{name}: {pause}"))
    };
    assert_eq!(number("value")?, number("current")?);
    assert!(number("measured")? > number("value")?, "{pause}");
    assert!(number("proposal")? >= number("measured")?, "{pause}");
    Ok(pause)
}

fn assert_refused_without_work(f: &Fixture) -> Result {
    let before = recorded_work(f)?;
    let refused = f.process().args(["run"]).output()?;
    assert_eq!(refused.status.code(), Some(4), "{refused:?}");
    let error = String::from_utf8(refused.stderr)?;
    assert!(
        error.contains("Resume refused: storage_max_bytes is")
            && error.contains("Raise and resume sets storage_max_bytes"),
        "{error}"
    );
    assert_eq!(recorded_work(f)?, before, "a refused resume does no work");
    Ok(())
}

fn raise_and_succeed(f: &Fixture) -> Result {
    // The proposal follows the current allocation, so read it just before raising.
    let pause = storage_pause(f)?;
    let raised = f.process().args(["run", "--raise"]).output()?;
    assert!(raised.status.success(), "{raised:?}");
    assert!(String::from_utf8(raised.stdout)?.contains("Raised storage_max_bytes from"));
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(Some(storage_budget(f)?), pause["proposal"].as_u64());
    f.guardian_finished()?;
    f.no_scratch()?;
    Ok(())
}

#[test]
fn output_refused_by_the_storage_budget_offers_raise_and_resume() -> Result {
    let f = Fixture::new()?;
    // The first run shrinks the budget to its minimum and then prints: that output is refused.
    check(
        &f,
        &format!(
            "if [ ! -f \"$HOME/flooded\" ]; then touch \"$HOME/flooded\"; env -u KTASK_WORKER_CALLBACK '{BIN}' retention 30 --max-bytes 1048576 >/dev/null 2>&1; head -c 100000 /dev/zero | tr '\\000' y; fi; test -f result.txt"
        ),
    )?;
    f.add("Pause on the storage budget")?;
    let run = f.process().args(["run"]).output()?;
    assert!(run.status.success(), "{run:?}");
    assert!(
        String::from_utf8_lossy(&run.stdout).contains("shared storage capacity reserve"),
        "{run:?}"
    );
    assert_eq!(storage_pause(&f)?["value"], 1_048_576);
    let shown = String::from_utf8(f.process().args(["show", "1"]).output()?.stdout)?;
    assert!(
        shown.contains("Resource pause: storage_max_bytes is 1048576 bytes, needed"),
        "{shown}"
    );
    assert_refused_without_work(&f)?;
    raise_and_succeed(&f)
}

#[test]
fn a_launch_refused_by_the_storage_budget_records_the_same_pause() -> Result {
    let f = Fixture::new()?;
    let allocated = f.ok(&["storage"])?["preview"]["allocated_bytes"]
        .as_u64()
        .unwrap();
    let budget = (allocated + 8 * 1024 * 1024).to_string();
    f.ok(&["retention", "30", "--max-bytes", &budget])?;
    // A runner log segment the check grows: only the next launch's probe charges it.
    check(
        &f,
        "printf x >> \"$HOME/check-runs\"; head -c 8388608 /dev/zero >> \"$XDG_STATE_HOME/ktask-dev/runner-1.log\"; test -f result.txt",
    )?;
    f.add("Refuse the next launch")?;
    let run = f.process().args(["run"]).output()?;
    assert!(run.status.success(), "{run:?}");
    assert!(
        String::from_utf8_lossy(&run.stdout)
            .contains("Resource limit: storage capacity reserve reached"),
        "{run:?}"
    );
    storage_pause(&f)?;
    assert_refused_without_work(&f)?;
    raise_and_succeed(&f)?;
    assert_eq!(check_runs(&f), "x", "the passed check is not repeated");
    Ok(())
}

/// The first check invocation lowers capacity and then tries to produce new output.
fn paused_by_storage_fixture(title: &str) -> Result<Fixture> {
    let f = Fixture::new()?;
    check(
        &f,
        &format!(
            "printf x >> \"$HOME/check-runs\"; if [ ! -f \"$HOME/storage-flooded\" ]; then touch \"$HOME/storage-flooded\"; env -u KTASK_WORKER_CALLBACK '{BIN}' retention 30 --max-bytes 1048576 >/dev/null 2>&1; printf 'live output'; fi; test -f result.txt"
        ),
    )?;
    f.add(title)?;
    Ok(f)
}

#[test]
fn exited_checks_keep_verdict_and_exact_output_while_transcript_publication_is_pending() -> Result {
    for (code, state) in [(0, "succeeded"), (7, "failed")] {
        let f = Fixture::new()?;
        f.keep_evidence_packets()?;
        let archive = f.scratch.path().join("state/ktask-dev");
        if code == 0 {
            // Give the file budget room for a narrow reserve that admits output
            // rows and later launches but refuses the transcript's file claim.
            for index in 0..16 {
                fs::write(archive.join(format!("protected-{index}")), "")?;
            }
        }
        let summary = if code == 0 {
            r#"KTASK_CHECK_RESULT {"name":"limit","status":"passed","passed":1,"failed":0,"skipped":0}"#
        } else {
            r#"KTASK_CHECK_RESULT {"name":"limit","status":"failed","passed":0,"failed":1,"skipped":0}"#
        };
        let output = format!("{}\n{summary}", "界Z".repeat(250));
        let command = format!(
            "printf x >> \"$HOME/check-runs\"; printf '%s\\n' '{output}'; until test -f \"$HOME/check-exit\"; do sleep 0.05; done; exit {code}"
        );
        check(&f, &command)?;
        f.add("Keep the recorded check")?;
        let mut runner = Running(f.process().args(["run"]).spawn()?);
        let db = f.db()?;
        support::eventually(
            "check output is retained before the capacity change",
            || {
                let recorded: bool = db.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM attempt_output WHERE instr(content,?1)>0 AND stream='stdout')",
                [summary], |row| row.get(0),
            )?;
                Ok(recorded.then_some(()))
            },
        )?;
        if code == 0 {
            let files = f.ok(&["storage"])?["preview"]["allocated_files"]
                .as_i64()
                .unwrap();
            f.ok(&[
                "retention",
                "30",
                "--max-files",
                &((files + 2) * 4 / 3).to_string(),
            ])?;
        } else {
            f.ok(&["retention", "30", "--max-bytes", "1048576"])?;
        }
        fs::write(f.scratch.path().join("check-exit"), "")?;
        assert!(runner.0.wait()?.success());
        let (step, tree): (i64, String) = db.connection().query_row(
            "SELECT s.id,s.source_tree FROM pending_transcripts p JOIN attempt_steps s ON s.id=p.step_id
             WHERE s.state=?1 AND s.exit_code=?2 AND s.passed_count=?3 AND s.failed_count=?4",
            rusqlite::params![state,code,i64::from(code == 0),i64::from(code != 0)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let service = Service::open(f.db()?, &f.root, None)?;
        let mut references = Vec::new();
        for name in ["pending-packet-a", "pending-packet-b"] {
            let packet = f.scratch.path().join(name);
            service.review_bundle(1, &archive, &packet, &tree, "", false)?;
            let index = fs::read_to_string(packet.join("steps.jsonl"))?;
            assert!(index.contains("Transcript publication pending"), "{index}");
            let reference = packet.join(format!("check-output-{step}.ktask-output"));
            assert!(fs::metadata(&reference)?.len() < 512);
            assert!(!packet.join(format!("check-output-{step}.txt")).exists());
            assert_eq!(read_transcript(&f, &reference)?, format!("{output}\n"));
            let result = f.ok(&[
                "evidence",
                reference.to_str().unwrap(),
                "--search",
                "skipped",
            ])?;
            assert_eq!(
                result["matches"][0]["offset"],
                output.find("skipped").unwrap()
            );
            references.push(reference);
        }

        // Closing the attempt and restoring the budget permits housekeeping to archive the
        // pending evidence without another check invocation, even for the failed result.
        if code == 0 {
            assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
            assert_eq!(
                read_transcript(&f, &pending_references(&f, "review")?[0])?,
                format!("{output}\n")
            );
        } else {
            f.ok(&["done", "1", "--reason", "Close the retained check fixture"])?;
        }
        f.ok(&[
            "retention",
            "30",
            "--max-bytes",
            "1073741824",
            "--max-files",
            "100000",
        ])?;
        f.ok(&["run"])?;
        let relative: String = db.connection().query_row(
            "SELECT relative_path FROM artifacts WHERE attempt_id=1 AND name='build'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            fs::read_to_string(archive.join(relative))?,
            format!("{output}\n")
        );
        let pending: i64 = db.connection().query_row(
            "SELECT count(*) FROM pending_transcripts WHERE step_id=?1",
            [step],
            |row| row.get(0),
        )?;
        assert_eq!(pending, 0);
        assert_eq!(check_runs(&f), "x");
        for reference in references {
            assert_eq!(read_transcript(&f, &reference)?, format!("{output}\n"));
        }
        f.no_scratch()?;
    }
    Ok(())
}

#[test]
fn a_storage_pause_another_projects_budget_governs_cannot_be_raised_here() -> Result {
    let f = Fixture::new()?;
    let other = f.second_project("other")?;
    check(
        &f,
        &format!(
            "printf x >> \"$HOME/check-runs\"; if [ ! -f \"$HOME/storage-flooded\" ]; then touch \"$HOME/storage-flooded\"; env -u KTASK_WORKER_CALLBACK '{BIN}' --project '{}' retention 30 --max-bytes 1048576 >/dev/null 2>&1; printf 'live output'; fi; test -f result.txt",
            other.display()
        ),
    )?;
    f.add("Name the governing budget")?;
    let own = storage_budget(&f)?;
    let run = f.process().args(["run"]).output()?;
    assert!(run.status.success(), "{run:?}");
    let pause = f.ok(&["show", "1"])?["attempts"][0]["resource_pause"].clone();
    assert!(pause["proposal"].is_null(), "{pause}");
    assert!(
        pause["blocked"]
            .as_str()
            .unwrap()
            .contains("Another project's smaller storage_max_bytes"),
        "{pause}"
    );
    for args in [&["run", "--raise"][..], &["run", "--raise=9000000"]] {
        let rejected = f.process().args(args).output()?;
        assert_eq!(rejected.status.code(), Some(4), "{rejected:?}");
        assert!(String::from_utf8(rejected.stderr)?.contains("Another project's"));
    }
    assert_eq!(storage_budget(&f)?, own);
    // Raising the governing budget resumes without a raise here.
    f.ok_in(&other, &["retention", "30", "--max-bytes", "1073741824"])?;
    let resumed = f.process().args(["run"]).output()?;
    assert!(resumed.status.success(), "{resumed:?}");
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(check_runs(&f), "xx");
    f.no_scratch()?;
    Ok(())
}

#[test]
fn a_launch_storage_raise_also_covers_the_paused_attempts_work_claim() -> Result {
    let f = Fixture::new()?;
    let state = f.scratch.path().join("state/ktask-dev");
    for index in 0..16 {
        fs::write(state.join(format!("protected-{index}")), "")?;
    }
    check(
        &f,
        &format!(
            "if [ ! -f \"$HOME/first-file-pause\" ]; then touch \"$HOME/first-file-pause\"; env -u KTASK_WORKER_CALLBACK '{BIN}' retention 30 --max-files 16 >/dev/null; printf 'live output'; fi; test -f result.txt"
        ),
    )?;
    f.add("Resume with room for both reserves")?;
    f.ok(&["run"])?;
    let paused = f.ok(&["show", "1"])?;
    assert_eq!(paused["status"], "paused", "{paused}");
    assert_eq!(
        paused["attempts"][0]["resource_pause"]["limit"],
        "storage_max_files"
    );
    let attempt = paused["attempts"][0]["id"].as_i64().unwrap();
    let db = f.db()?;
    // Model a refused file claim whose work floor is higher than the launch floor.
    db.connection().execute(
        "UPDATE resource_pauses SET claim=100 WHERE attempt_id=?1",
        [attempt],
    )?;

    f.ok(&[
        "retention",
        "30",
        "--max-files",
        "512",
        "--max-bytes",
        "1048576",
    ])?;
    let launch = f.ok(&["run"])?;
    let pause = &launch["storage_pause"];
    assert!(pause["bytes"]["proposal"].is_number(), "{launch}");
    assert!(pause["files"]["proposal"].is_null(), "{launch}");
    f.ok(&["retention", "30", "--max-files", "16"])?;

    let peer = f.second_project("storage-peer")?;
    f.ok_in(&peer, &["retention", "30", "--max-files", "96"])?;
    let blocked = f.ok(&["current"])?["storage_pause"].clone();
    assert!(
        f.ok(&["storage"])?["preview"]["allocated_files"]
            .as_i64()
            .unwrap()
            < 48
    );
    assert!(
        blocked["files"]["minimum"].as_i64().unwrap() > 100,
        "{blocked}"
    );
    assert!(
        blocked["files"]["blocked"]
            .as_str()
            .unwrap()
            .contains("Another project's")
    );
    let session = || -> Result<(i64, String)> {
        Ok(db.connection().query_row(
            "SELECT generation,state FROM execution_sessions WHERE project_id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    };
    let before_session = session()?;
    let before_policy = f.ok(&["storage"])?["preview"]["policy"].clone();
    let rejected = f.process().args(["run", "--raise"]).output()?;
    assert_eq!(rejected.status.code(), Some(4), "{rejected:?}");
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("Another project's"));
    assert_eq!(session()?, before_session);
    assert_eq!(f.ok(&["storage"])?["preview"]["policy"], before_policy);
    assert_eq!(f.ok(&["show", "1"])?["status"], "paused");

    f.ok_in(&peer, &["retention", "30", "--max-files", "1024"])?;
    let refused = f.process().args(["run"]).output()?;
    assert_eq!(refused.status.code(), Some(4), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Resume refused"));
    let offered = f.ok(&["current"])?["storage_pause"].clone();
    f.ok(&["run", "--raise"])?;
    let finished = f.ok(&["show", "1"])?;
    assert_eq!(finished["status"], "succeeded", "{finished}");
    assert_eq!(finished["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(finished["attempts"][0]["id"], attempt);
    let policy = f.ok(&["storage"])?["preview"]["policy"].clone();
    assert_eq!(policy["max_files"], offered["files"]["proposal"]);
    assert_eq!(policy["max_bytes"], offered["bytes"]["proposal"]);
    f.no_scratch()?;
    Ok(())
}

#[test]
fn storage_pause_and_raise_and_resume_by_keyboard_and_mouse_at_both_sizes() -> Result {
    for (cols, rows) in SIZES {
        for mouse in [false, true] {
            let f = paused_by_storage_fixture("Raise the storage budget")?;
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            t.screen("task ready", |s| s.contains("[r Run]"))?;
            if mouse {
                t.click_action("r Run")?;
            } else {
                t.send("r")?;
            }
            let paused = t.screen("storage pause", |s| {
                s.contains("│Capacity limit")
                    && s.contains("Why: Limit storage_max_bytes")
                    && s.contains("now 1048576")
                    && s.contains("needed ")
                    && s.contains("[+ Raise and resume]")
            })?;
            f.supervisor_stopped()?;
            let pause = storage_pause(&f)?;
            let reason: String = f.db()?.connection().query_row(
                "SELECT reason FROM execution_sessions WHERE project_id=1 AND state='paused'",
                [],
                |row| row.get(0),
            )?;
            let (_, usage) = reason
                .split_once("reached (projected ")
                .ok_or_else(|| format!("Missing projected storage: {reason}"))?;
            let (projected, limits) = usage.split_once(" / ").ok_or("Missing storage limit")?;
            let (limit, _) = limits.split_once(" bytes, ").ok_or("Missing byte limit")?;
            let projected_bytes = projected.parse::<u64>()?;
            let limit_bytes = limit.parse::<u64>()?;
            assert_eq!(Some(limit_bytes), pause["value"].as_u64(), "{reason}");
            assert_eq!(limit_bytes, 1_048_576, "{reason}");
            assert!(
                projected_bytes > 0 && projected_bytes <= pause["measured"].as_u64().unwrap(),
                "{reason}"
            );
            if cols == 120 {
                assert!(
                    paused.contains(&format!("needed {}", pause["measured"])),
                    "{paused}"
                );
            }
            assert_raise_leads(&paused, rows);
            crate::support::record("storage-pause", mouse, &paused);

            // The direct shortcut still explains why an unchanged resume is refused.
            t.send("r")?;
            let refused = t.screen("plain resume refused", |s| {
                s.contains("Resume refused") && s.contains("New value")
            })?;
            crate::support::record("storage-refused", mouse, &refused);
            f.supervisor_stopped()?;
            if mouse {
                t.click("Cancel")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("refusal closed", |s| !s.contains("New value"))?;
            if mouse {
                t.click("+ Raise and resume")?;
            } else {
                t.send("+")?;
            }
            let dialog = t.screen("raise dialog", |s| {
                s.contains("New value") && s.contains("[Raise and resume]")
            })?;
            let body = support::dialog_text(&dialog, "Raise and resume", None);
            let proposed: u64 = body
                .split_once("New value ")
                .and_then(|(_, field)| field.split_whitespace().next())
                .ok_or("Missing proposed storage maximum")?
                .trim_end_matches('▏')
                .parse()?;
            crate::support::record("storage-raise", mouse, &dialog);
            if mouse {
                t.click("Raise and resume")?;
            } else {
                t.send("\r")?;
            }
            f.state("succeeded")?;
            assert_eq!(check_runs(&f), "xx");
            assert_eq!(storage_budget(&f)?, proposed);
            f.supervisor_stopped()?;
            let done = t.screen("queue complete", |s| {
                s.contains("Queue complete") && s.contains("Queue run · complete")
            })?;
            crate::support::record("storage-resumed", mouse, &done);
            t.send("q")?;
            t.finish()?;
            f.no_scratch()?;
        }
    }
    Ok(())
}
