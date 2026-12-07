//! What a project with a golden screen set hands its checks, judges and owner. The provider
//! is a fixture; the check, the packet, the CLI and the TUI are real.
use super::*;

const REPORT: &str = "Changed screens report.\n=== NEW ui · opened · 80x24 · keyboard ===\n+++ after\nhello from the new screen\n";

const REVIEW: &str = "Review only new and changed frames. Matched frames were checked in code. If no separate evidence is declared, zero frames changed.";
const ARTIFACT: &str = "frame-delta.snapshot";

fn declaration(evidence: Option<&str>) -> String {
    let mut suite = serde_json::json!({"version":1,"check":"build","name":"visual-comparison",
        "status":"passed","diagnostics":[format!("Review instructions: {REVIEW}")]});
    if let Some(evidence) = evidence {
        suite["evidence"] = serde_json::json!(evidence);
    }
    format!(
        "printf '%s\\n' 'KTASK_CHECK_RESULT {suite}' 'KTASK_CHECK_RESULT {{\"version\":1,\"check\":\"build\",\"suites\":[\"visual-comparison\"]}}'"
    )
}

fn declared_project(command: &str, evidence: Option<&str>) -> Result<Fixture> {
    let f = Fixture::new()?;
    let command = format!(
        "set -e; test -f result.txt; {command}; {}",
        declaration(evidence)
    );
    f.ok(&[
        "check-set",
        "build",
        "--command",
        &command,
        "--report",
        "required",
    ])?;
    f.add("Change a screen")?;
    Ok(f)
}

fn artifact_command() -> String {
    format!("printf '%s' '{REPORT}' > \"$KTASK_ARTIFACT_DIR/{ARTIFACT}\"")
}

fn prompt(f: &Fixture, role: &str) -> Result<String> {
    Ok(fs::read_to_string(
        f.scratch.path().join(format!("input-{role}")),
    )?)
}

fn plain(f: &Fixture, args: &[&str]) -> Result<String> {
    let output = f.process().args(args).output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn judges_get_the_changed_screens_report_and_attempt_details_show_it() -> Result {
    let command = format!(
        "printf %s \"$KTASK_BASE_COMMIT\" > \"$HOME/check-base\"; {}",
        artifact_command()
    );
    let reference = format!("artifact:{ARTIFACT}");
    let f = declared_project(&command, Some(&reference))?;
    f.keep_evidence_packets()?;
    let head = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    f.ok(&["run"])?;
    f.state("succeeded")?;
    assert_eq!(
        fs::read_to_string(f.scratch.path().join("check-base"))?,
        head
    );
    let mut artifact = 0;
    for role in ["review", "validation"] {
        let prompt = prompt(&f, role)?;
        let report = f.packet_artifact(role, ARTIFACT)?;
        assert_eq!(report["matches_current_tree"], true);
        artifact = report["id"].as_i64().ok_or("report ID")?;
        let path = report["path"].as_str().ok_or("report path")?;
        for part in [
            REVIEW,
            "Project review evidence for check \"build\", suite \"visual-comparison\" on the current source tree.",
            &format!("Retained artifact #{artifact} ({ARTIFACT:?}) at {path}"),
        ] {
            assert!(prompt.contains(part), "{role} lacks {part:?}:\n{prompt}");
        }
        let page = plain(&f, &["evidence", path, "--offset", "0", "--limit", "4096"])?;
        assert!(page.contains("hello from the new screen"), "{page}");
    }
    assert!(!prompt(&f, "execution")?.contains("Project review evidence"));
    let shown = plain(&f, &["show", "1"])?;
    assert!(
        shown.contains(&format!("Artifact {artifact}: {ARTIFACT}")),
        "{shown}"
    );
    let text = plain(&f, &["artifact", &artifact.to_string()])?;
    assert_eq!(text.trim_end(), REPORT.trim_end());

    for (cols, rows) in [(120, 36), (80, 24)] {
        for mouse in [false, true] {
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            t.screen("queue complete", |s| s.contains("Queue complete"))?;
            press(&mut t, mouse, "3 History", "3")?;
            t.screen("history", |s| s.contains("History · 1 shown"))?;
            press(&mut t, mouse, "Enter Details", "\r")?;
            t.screen("details", |s| s.contains("Task details / attempts"))?;
            press(&mut t, mouse, "Summary", "s")?;
            let summary = t.screen("summary names the report", |s| {
                s.contains(&format!(
                    "Check evidence: artifact #{artifact} · {ARTIFACT}"
                ))
            })?;
            crate::support::record("changed screens report in attempt summary", mouse, &summary);
            press(&mut t, mouse, "Transcripts", "t")?;
            t.screen("transcripts", |s| s.contains("Artifact 1 / "))?;
            // The report is the first file the check's worker left.
            let report = t.screen("report text", |s| {
                s.contains(ARTIFACT) && s.contains("hello from the new screen")
            });
            let report = match report {
                Ok(report) => report,
                Err(_) => {
                    press(&mut t, mouse, "Transcript +", ".")?;
                    t.screen("report text", |s| s.contains("hello from the new screen"))?
                }
            };
            crate::support::record("changed screens report text", mouse, &report);
            press(&mut t, mouse, "Close", "\x1b")?;
            t.screen("details closed", |s| !s.contains("Task details / attempts"))?;
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}

#[test]
fn report_required_and_the_producer_survive_export_and_import() -> Result {
    let source = declared_project("true", Some("none"))?;
    let target = source.second_project("imported")?;
    let file = source.scratch.path().join("checks.json");
    source.ok(&["settings-export", file.to_str().unwrap()])?;
    source.ok_in(&target, &["settings-import", file.to_str().unwrap()])?;
    let checks = source.ok_in(&target, &["checks"])?;
    assert_eq!(checks["checks"][0]["report_required"], true);
    assert_eq!(
        checks["checks"][0]["command"],
        source.ok(&["checks"])?["checks"][0]["command"]
    );
    source.ok_in(
        &target,
        &[
            "add",
            "--title",
            "Evaluate a project declaration",
            "--goal",
            "Verify the import",
            "--criterion",
            "The result exists",
        ],
    )?;
    source.ok_in(&target, &["run"])?;
    for role in ["review", "validation"] {
        let prompt = prompt(&source, role)?;
        assert!(prompt.contains(REVIEW), "{prompt}");
        assert!(
            prompt.contains(
                "The completed check declared that there is no separate evidence to inspect."
            ),
            "{prompt}"
        );
        assert!(!prompt.contains(BLOCKS), "{prompt}");
    }
    Ok(())
}

#[test]
fn an_unrelated_project_with_golden_files_receives_ordinary_review() -> Result {
    let f = Fixture::new()?;
    f.keep_evidence_packets()?;
    fs::create_dir_all(f.root.join("tests/golden"))?;
    fs::write(
        f.root.join("tests/golden/ui.screens"),
        "@@ list · 80x24 · keyboard\nlist\n",
    )?;
    f.git(&["add", "tests/golden"])?;
    f.git(&["commit", "-qm", "Unrelated golden files"])?;
    f.ok(&[
        "check-set",
        "build",
        "--command",
        "test -f result.txt; printf 'unrelated' > \"$KTASK_ARTIFACT_DIR/changed-screens.txt\"",
    ])?;
    f.add("Run ordinary review")?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    for role in ["review", "validation"] {
        let prompt = prompt(&f, role)?;
        assert!(!prompt.contains("Project review evidence"), "{prompt}");
        assert!(!prompt.contains("approved golden set"), "{prompt}");
        assert!(f.packet_artifact(role, "changed-screens.txt")?["path"].is_string());
    }
    Ok(())
}

const BLOCKS: &str = "Missing required review evidence blocks acceptance";
const NONE: &str = "The completed check declared that there is no separate evidence to inspect.";

fn packet(f: &Fixture) -> Result<String> {
    let (attempt, tree): (i64, String) = f.db()?.connection().query_row(
        "SELECT attempt_id,source_tree FROM attempt_steps WHERE role='check' ORDER BY id DESC",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(Service::open(f.db()?, &f.root, None)?.review_bundle(
        attempt,
        &f.scratch.path().join("state/ktask-dev"),
        &f.scratch.path().join("packet"),
        &tree,
        "",
        true,
    )?)
}

fn assert_unavailable(packet: &str, reason: &str) {
    assert!(
        packet.contains(reason) && packet.contains(BLOCKS) && !packet.contains(NONE),
        "{packet}"
    );
}

#[test]
fn a_report_over_the_artifact_limit_is_unavailable() -> Result {
    // The report is over the file limit; the short check transcript is not.
    let command =
        format!("head -c 2000 /dev/zero | tr '\\000' x > \"$KTASK_ARTIFACT_DIR/{ARTIFACT}\"");
    let f = declared_project(&command, Some(&format!("artifact:{ARTIFACT}")))?;
    f.ok(&[
        "limits",
        "artifact_file_bytes",
        "--value",
        "1024",
        "--ceiling",
        "1024",
    ])?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    for role in ["review", "validation"] {
        assert_unavailable(
            &prompt(&f, role)?,
            "missing, pruned or could not be archived",
        );
    }
    Ok(())
}

#[test]
fn missing_stale_or_pruned_artifacts_are_unavailable() -> Result {
    let f = declared_project(&artifact_command(), Some(&format!("artifact:{ARTIFACT}")))?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    assert!(packet(&f)?.contains("Retained artifact #"));
    let db = f.db()?;
    let (relative, tree): (String, String) = db.connection().query_row(
        "SELECT relative_path,source_tree FROM artifacts WHERE name=?1",
        [ARTIFACT],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let report = f.scratch.path().join("state/ktask-dev").join(relative);
    let kept = f.scratch.path().join("kept-report");
    fs::rename(&report, &kept)?;
    assert_unavailable(&packet(&f)?, ARTIFACT);
    fs::rename(&kept, &report)?;
    assert!(packet(&f)?.contains("Retained artifact #"));
    db.connection().execute(
        "UPDATE artifacts SET source_tree=?1 WHERE name=?2",
        [&"a".repeat(40), ARTIFACT],
    )?;
    assert_unavailable(&packet(&f)?, ARTIFACT);
    db.connection().execute(
        "UPDATE artifacts SET source_tree=?1,pruned_at_ms=created_at_ms WHERE name=?2",
        [&tree, ARTIFACT],
    )?;
    assert_unavailable(&packet(&f)?, ARTIFACT);
    Ok(())
}

#[test]
fn only_an_explicit_none_in_a_complete_result_is_zero_change_proof() -> Result {
    let f = declared_project("true", None)?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    assert_unavailable(&packet(&f)?, "needs an explicit artifact reference");
    let db = f.db()?;
    db.connection().execute(
        "UPDATE attempt_steps SET check_report=json_set(check_report,'$.suites[0].evidence','none') WHERE role='check'",
        [],
    )?;
    db.connection()
        .execute("DELETE FROM evidence_collections", [])?;
    assert!(packet(&f)?.contains(NONE));
    db.connection().execute(
        "UPDATE attempt_steps SET check_report=json_set(check_report,'$.complete',json('false')) WHERE role='check'",
        [],
    )?;
    assert_unavailable(
        &packet(&f)?,
        "did not finish with a complete passing report",
    );
    Ok(())
}

#[test]
fn a_retried_review_resolves_evidence_from_the_reused_check_step() -> Result {
    let command = format!(
        "printf 'run\\n' >> \"$HOME/check-runs\"; {}",
        artifact_command()
    );
    let f = declared_project(&command, Some(&format!("artifact:{ARTIFACT}")))?;
    f.keep_evidence_packets()?;
    f.provider("reuse-unchanged")?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    assert_eq!(
        fs::read_to_string(f.scratch.path().join("check-runs"))?,
        "run\n"
    );
    let reused: i64 = f.db()?.connection().query_row(
        "SELECT reused_from_step_id FROM attempt_steps WHERE role='check' ORDER BY id DESC LIMIT 1",
        [],
        |row| row.get(0),
    )?;
    let report = f.packet_artifact("validation", ARTIFACT)?;
    let id = report["id"].as_i64().ok_or("report ID")?;
    for role in ["review", "validation"] {
        let prompt = prompt(&f, role)?;
        assert!(
            prompt.contains(&format!("Retained artifact #{id}")),
            "{prompt}"
        );
        assert!(prompt.contains(REVIEW), "{prompt}");
    }
    let steps = f.packet_text("validation", "latest.jsonl")?;
    assert!(
        steps.contains(&format!("\"reused_from_step\":{reused}")),
        "{steps}"
    );
    f.no_scratch()?;
    Ok(())
}

#[test]
fn published_check_is_reused_for_the_baseline_but_not_for_a_new_review_base() -> Result {
    let command = format!(
        "printf '%s\\n' \"$KTASK_BASE_COMMIT\" | tee \"$KTASK_ARTIFACT_DIR/{ARTIFACT}\" >> \"$HOME/check-bases\""
    );
    let f = declared_project(&command, Some(&format!("artifact:{ARTIFACT}")))?;
    f.keep_evidence_packets()?;
    f.git(&["branch", "-M", "main"])?;
    f.git(&["init", "--bare", "-q", "../remote.git"])?;
    f.git(&["remote", "add", "origin", "../remote.git"])?;
    f.git(&["push", "origin", "main"])?;
    f.ok(&["delivery", "--mode", "direct"])?;
    let original = f.git(&["rev-parse", "HEAD"])?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    let delivered = f.git(&["rev-parse", "HEAD"])?;
    assert_ne!(original, delivered);
    assert_eq!(
        f.git(&["ls-remote", "origin", "refs/heads/main"])?,
        format!("{}\trefs/heads/main\n", delivered.trim())
    );
    let old_artifact = f.packet_artifact("validation", ARTIFACT)?;

    f.ok(&["init", "--check-before-task", "on"])?;
    f.add("Check identical source against a new base")?;
    f.provider("overlap")?;
    let mut runner = Running(f.process().arg("run").spawn()?);
    support::eventually("second task's worker starts", || {
        Ok(f.scratch
            .path()
            .join("overlap-started")
            .is_file()
            .then_some(()))
    })?;
    let check_bases = f.scratch.path().join("check-bases");
    assert_eq!(
        fs::read_to_string(&check_bases)?,
        original,
        "the worker starts before the gate command runs again"
    );
    let baseline_packet = packet(&f)?;
    assert!(!baseline_packet.contains("Project review evidence for check"));
    fs::write(f.scratch.path().join("release"), "")?;
    assert!(runner.0.wait()?.success());
    assert_eq!(f.ok(&["show", "2"])?["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(check_bases)?,
        format!("{original}{delivered}")
    );

    let db = f.db()?;
    let checks = db
        .connection()
        .prepare("SELECT id,source_tree,reused_from_step_id FROM attempt_steps WHERE role='check' ORDER BY id")?
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<i64>>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(checks.len(), 3, "{checks:?}");
    assert!(checks.iter().all(|(_, tree, _)| tree == &checks[0].1));
    assert_eq!(checks[1].2, Some(checks[0].0));
    assert_eq!(checks[2].2, None);
    for role in ["review", "validation"] {
        let artifact = f.packet_artifact(role, ARTIFACT)?;
        assert_ne!(artifact["id"], old_artifact["id"]);
        let path = artifact["path"].as_str().ok_or("artifact path")?;
        assert!(prompt(&f, role)?.contains(path));
        assert_eq!(fs::read_to_string(path)?, delivered);
    }
    f.no_scratch()?;
    Ok(())
}

#[test]
fn an_external_commit_requires_a_fresh_starting_check() -> Result {
    let f = declared_project("printf 'run\\n' >> \"$HOME/check-runs\"", Some("none"))?;
    f.ok(&["run"])?;
    f.state("succeeded")?;
    let published_tree = f.git(&["rev-parse", "HEAD^{tree}"])?;
    fs::write(f.root.join("README.md"), "Edited outside ktask\n")?;
    f.git(&["commit", "-qam", "External edit"])?;
    let external_tree = f.git(&["rev-parse", "HEAD^{tree}"])?;
    assert_ne!(external_tree, published_tree);

    f.ok(&["init", "--check-before-task", "on"])?;
    f.add("Verify external changes before working")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "2"])?["status"], "succeeded");
    let (tree, reused): (String, Option<i64>) = f.db()?.connection().query_row(
        "SELECT source_tree,reused_from_step_id FROM attempt_steps WHERE task_id=2 AND workflow_phase='baseline' AND role='check'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(tree, external_tree.trim());
    assert_eq!(reused, None);
    assert_eq!(
        fs::read_to_string(f.scratch.path().join("check-runs"))?,
        "run\nrun\n"
    );
    f.no_scratch()?;
    Ok(())
}
