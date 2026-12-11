use super::{ACTIVE_CLOCK, BIN, CHECK_CLOCK, Fixture, Running, check_ran};
use crate::support::{self, Result, Terminal};
use ktask_rs_mk3::scratch::Scratch;
use std::{fs, os::unix::fs::MetadataExt, path::Path, process::Stdio};

fn ignore_targets(root: &Path) -> Result {
    fs::write(root.join(".git/info/exclude"), "/target/\n/Cargo.toml\n")?;
    // The old automatic owner path detected a Cargo project by its manifest.
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"test\"\nversion = \"0.1.0\"\n",
    )?;
    Ok(())
}

fn legacy_claim(registry: &Path, root: &Path, token: &str) -> Result {
    let target = root.join("target");
    let meta = fs::metadata(&target)?;
    let marker = serde_json::json!({"token": token});
    let registration = serde_json::json!({
        "token": token, "root": target, "dev": meta.dev(), "ino": meta.ino(), "project": root,
    });
    fs::create_dir_all(registry)?;
    fs::write(target.join(".ktask-cache-owner"), marker.to_string())?;
    fs::write(
        registry.join(format!("{token}.json")),
        registration.to_string(),
    )?;
    Ok(())
}

#[test]
fn opted_out_runs_leave_missing_empty_and_populated_ignored_targets_alone() -> Result {
    let f = Fixture::new()?;
    ignore_targets(&f.root)?;
    let target = f.root.join("target");
    let default = f.ok(&["cache"])?;
    assert_eq!(default["maintenance"]["command"], serde_json::Value::Null);
    assert_eq!(default["maintenance"]["timeout_ms"], 10_000);
    assert_eq!(default["maintenance"]["root"], f.root.to_str().unwrap());

    let cache = f.scratch.path().join("cache/ktask-dev");
    let scratch_root = cache.join("scratch");
    fs::create_dir_all(scratch_root.join("run-abandoned"))?;
    fs::write(scratch_root.join("run-abandoned/junk"), "old")?;
    let live = Scratch::new(&cache.join("workers"))?;
    fs::write(live.path().join("output"), "live")?;
    f.add("Missing target")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert!(!target.exists());
    assert!(!scratch_root.join("run-abandoned").exists());
    assert_eq!(fs::read_to_string(live.path().join("output"))?, "live");

    fs::create_dir(&target)?;
    f.add("Empty ignored target")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "2"])?["status"], "succeeded");
    assert_eq!(fs::read_dir(&target)?.count(), 0);

    fs::write(target.join("current"), "current output")?;
    fs::write(target.join("obsolete"), "old output")?;
    fs::write(target.join(".rustc_info.json"), "{}")?;
    let registry = cache.join("owned-caches");
    legacy_claim(&registry, &f.root, "old-auto-claim")?;
    let other = f.second_project("adopted")?;
    ignore_targets(&other)?;
    fs::create_dir(other.join("target"))?;
    fs::write(other.join("target/current"), "adopted output")?;
    legacy_claim(&registry, &other, "old-manual-adoption")?;
    let config = f.scratch.path().join("config/ktask-dev");
    fs::create_dir_all(&config)?;
    fs::write(config.join("build-cache.json"), r#"{"keep_generations":1}"#)?;

    let old_cleanup = f.process().args(["cache", "clean", "--apply"]).output()?;
    assert_eq!(old_cleanup.status.code(), Some(2));
    f.add("Populated claimed target")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "3"])?["status"], "succeeded");
    assert_eq!(f.ok(&["cache"])?, default);
    assert_eq!(
        fs::read_to_string(target.join("current"))?,
        "current output"
    );
    assert_eq!(fs::read_to_string(target.join("obsolete"))?, "old output");
    assert!(target.join(".ktask-cache-owner").is_file());
    assert!(other.join("target/.ktask-cache-owner").is_file());
    assert_eq!(
        fs::read_to_string(other.join("target/current"))?,
        "adopted output"
    );
    assert_eq!(fs::read_dir(registry)?.count(), 2);
    assert_eq!(
        fs::read_to_string(config.join("build-cache.json"))?,
        r#"{"keep_generations":1}"#
    );
    live.close()?;
    f.no_scratch()
}

#[test]
fn opted_in_maintenance_stays_with_the_selected_project_and_respects_a_live_build() -> Result {
    let f = Fixture::new()?;
    let other = f.second_project("other")?;
    for root in [&f.root, &other] {
        ignore_targets(root)?;
        fs::create_dir(root.join("target"))?;
        fs::write(root.join("target/current"), "warm")?;
        fs::write(root.join("target/obsolete"), "stale")?;
    }
    let cleanup = "printf called >> target/maintenance; mkdir target/build.lock 2>/dev/null && (trap 'rmdir target/build.lock' EXIT; rm -f target/obsolete)";
    let saved = f.ok(&["cache", "set", "--command", cleanup, "--if-version", "0"])?;
    assert_eq!(saved["maintenance"]["command"], cleanup);
    assert_eq!(saved["maintenance"]["project"], "project");
    assert_eq!(saved["maintenance"]["root"], f.root.to_str().unwrap());
    assert_eq!(saved["maintenance"]["version"], 1);
    f.ok_in(
        &other,
        &[
            "cache",
            "set",
            "--command",
            "printf called >> target/maintenance",
        ],
    )?;
    f.ok_in(&other, &[
        "check-set", "build", "--command",
        "test -f result.txt && test -f target/maintenance && touch target/build-started && while [ ! -e target/release ]; do sleep 0.02; done && test -f target/current",
    ])?;
    f.ok_in(
        &other,
        &[
            "add",
            "--title",
            "Live build",
            "--goal",
            "Create result.txt",
            "--criterion",
            "result.txt exists",
        ],
    )?;
    let mut other_run = Running(
        f.process_in(&other)
            .args(["run"])
            .stdout(Stdio::null())
            .spawn()?,
    );
    support::eventually("the other project is building", || {
        Ok(other.join("target/build-started").exists().then_some(()))
    })?;

    // An independent build can also use this project's cache. Its lock is part of the
    // project rule above, which must remain safe even when another tool is building.
    let lock = f.root.join("target/build.lock");
    fs::create_dir(&lock)?;
    f.add("First project while both builds are active")?;
    let blocked = f.bounded_output(
        f.process().args(["run"]),
        "first project before other build finishes",
    )?;
    assert!(blocked.status.success(), "{blocked:?}");
    let log = String::from_utf8(blocked.stderr)?;
    assert!(
        log.contains(&format!("{:?}", f.root)) && log.contains(cleanup),
        "{log}"
    );
    let events = f.ok(&["events", "--after", "0"])?;
    let task = f.ok(&["show", "2"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    let attempt = &task["attempts"][0]["id"];
    assert!(
        events["events"].as_array().unwrap().iter().any(|event| {
            event["attempt_id"] == *attempt
                && event["kind"] == "cache_maintenance.failed"
                && event["message"]
                    .as_str()
                    .unwrap()
                    .contains("command exited 1")
        }),
        "{events}"
    );
    assert_eq!(fs::read_to_string(f.root.join("target/obsolete"))?, "stale");
    assert_eq!(fs::read_to_string(f.root.join("target/current"))?, "warm");
    assert_eq!(
        fs::read_to_string(other.join("target/maintenance"))?,
        "called"
    );
    assert_eq!(fs::read_to_string(other.join("target/obsolete"))?, "stale");
    assert!(other_run.0.try_wait()?.is_none());
    fs::remove_dir(lock)?;

    // The selected project's build sees the project command's completed output.
    f.ok(&[
        "check-set",
        "build",
        "--command",
        "test -f result.txt && test ! -e target/obsolete && test -f target/current",
    ])?;
    f.add("First project after its toolchain lock is released")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "3"])?["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(f.root.join("target/maintenance"))?,
        "calledcalled"
    );
    assert_eq!(fs::read_to_string(f.root.join("target/current"))?, "warm");
    assert!(!f.root.join("target/obsolete").exists());
    assert_eq!(
        fs::read_to_string(other.join("target/maintenance"))?,
        "called"
    );
    assert_eq!(fs::read_to_string(other.join("target/current"))?, "warm");
    assert_eq!(fs::read_to_string(other.join("target/obsolete"))?, "stale");
    assert!(other_run.0.try_wait()?.is_none());
    fs::write(other.join("target/release"), "")?;
    support::eventually("the other build completes", || {
        Ok(other_run.0.try_wait()?)
    })?;
    assert!(other_run.0.wait()?.success());
    assert_eq!(f.ok_in(&other, &["show", "1"])?["status"], "succeeded");
    f.no_scratch()
}

#[test]
fn maintenance_timeout_leaves_the_active_budget_for_the_task() -> Result {
    // Maintenance takes the task's whole limit, so the limit must also hold the
    // attempt's own work on a loaded host.
    maintenance_timeout("8000", 8000, Some("20000"))
}

#[test]
fn maintenance_is_bounded_without_a_task_time_limit() -> Result {
    maintenance_timeout("unlimited", 10_000, None)
}

fn maintenance_timeout(
    task_timeout: &str,
    maintenance_ms: i64,
    configured_ms: Option<&str>,
) -> Result {
    let f = Fixture::new()?;
    ignore_targets(&f.root)?;
    fs::create_dir(f.root.join("target"))?;
    // The guardian times the command on the fixture clock: it has run for the whole limit
    // once it says so, and it stays live until the guardian stops it.
    let command = format!(
        "sleep infinity & child=$!; printf '%s\\n' \"$child\" > target/child; {}; wait \"$child\"",
        check_ran(u32::try_from(maintenance_ms)?)
    );
    let command = command.as_str();
    let mut settings = vec!["cache", "set", "--command", command];
    if let Some(ms) = configured_ms {
        settings.extend(["--timeout-ms", ms]);
    }
    f.ok(&settings)?;
    f.ok(&[
        "add",
        "--title",
        "Task after maintenance timeout",
        "--goal",
        "Create result.txt",
        "--criterion",
        "result.txt exists",
        "--timeout-ms",
        task_timeout,
    ])?;
    // Active time of the attempt comes from its fixture clock once maintenance has ended,
    // so what it stores shows that maintenance spent none of it.
    f.set_clock(1, 7)?;
    let output = f.bounded_output(
        f.process()
            .env(CHECK_CLOCK.0, CHECK_CLOCK.1)
            .env(ACTIVE_CLOCK.0, ACTIVE_CLOCK.1)
            .args(["run"]),
        "task after maintenance timeout",
    )?;
    assert!(output.status.success(), "{output:?}");
    let finished = f.ok(&["show", "1"])?;
    assert_eq!(finished["status"], "succeeded", "{finished}");
    let attempt = &finished["attempts"][0];
    assert_eq!(attempt["active_ms"], 7, "{attempt}");
    let events = f.ok(&["events", "--after", "0"])?;
    let notes = events["events"].as_array().unwrap();
    let maintenance_event = |kind| {
        notes
            .iter()
            .find(|event| event["attempt_id"] == attempt["id"] && event["kind"] == kind)
    };
    let started = maintenance_event("cache_maintenance.started").expect("maintenance start event");
    let timed_out =
        maintenance_event("cache_maintenance.timed_out").expect("maintenance timeout event");
    assert_eq!(
        timed_out["message"],
        format!("Build cache maintenance timed out after {maintenance_ms} ms: {command}")
    );
    assert!(started["id"].as_i64() < timed_out["id"].as_i64());
    let pid = fs::read_to_string(f.root.join("target/child"))?
        .trim()
        .parse::<u32>()?;
    assert!(support::start_time(pid)?.is_none());
    f.no_scratch()
}

#[test]
fn raised_timeout_lets_maintenance_run_past_ten_seconds() -> Result {
    let f = Fixture::new()?;
    ignore_targets(&f.root)?;
    fs::create_dir(f.root.join("target"))?;
    let command = format!("{}; touch target/maintenance-finished", check_ran(11_000));
    let command = command.as_str();
    f.ok(&["cache", "set", "--command", command])?;
    f.ok(&["cache", "set", "--timeout-ms", "20000", "--if-version", "1"])?;
    let saved = f.ok(&["cache"])?;
    assert_eq!(saved["maintenance"]["command"], command);
    assert_eq!(saved["maintenance"]["timeout_ms"], 20_000);
    f.add("Task after long maintenance")?;
    let output = f.bounded_output(
        f.process().env(CHECK_CLOCK.0, CHECK_CLOCK.1).args(["run"]),
        "long maintenance",
    )?;
    assert!(output.status.success(), "{output:?}");
    assert!(f.root.join("target/maintenance-finished").is_file());
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    let events = f.ok(&["events", "--after", "0"])?;
    let notes = events["events"].as_array().unwrap();
    let started = notes
        .iter()
        .find(|event| event["kind"] == "cache_maintenance.started")
        .expect("maintenance start");
    let checked = notes
        .iter()
        .find(|event| event["kind"] == "cache_maintenance.checked")
        .expect("maintenance completed");
    assert!(started["id"].as_i64() < checked["id"].as_i64());
    assert!(
        started["message"]
            .as_str()
            .unwrap()
            .contains("limit 20000 ms")
    );
    assert!(!notes.iter().any(|event| matches!(
        event["kind"].as_str(),
        Some("cache_maintenance.timed_out" | "cache_maintenance.failed")
    )));
    f.no_scratch()
}

#[test]
fn dirty_maintenance_pauses_before_work_and_resume_requires_cleanup() -> Result {
    let f = Fixture::new()?;
    let command = "printf dirty > README.md && git add README.md && mkdir stray-cache && touch stray-cache/output";
    f.ok(&["cache", "set", "--command", command])?;
    f.add("Never deliver maintenance changes")?;
    let head = f.git(&["rev-parse", "HEAD"])?;
    for _ in 0..2 {
        let report = f.ok(&["run"])?;
        let message = report.to_string();
        for detail in [
            "Build cache maintenance changed the worktree",
            command,
            "README.md",
            "stray-cache/output",
        ] {
            assert!(message.contains(detail), "{report}");
        }
        let task = f.ok(&["show", "1"])?;
        assert_eq!(task["status"], "paused", "{task}");
        assert_eq!(task["attempts"].as_array().unwrap().len(), 1, "{task}");
        assert!(!f.root.join("result.txt").exists());
        assert_eq!(f.git(&["rev-parse", "HEAD"])?, head);
        assert!(f.root.join("stray-cache/output").exists());
        // A new setting cannot erase the record of the command that already ran.
        f.ok(&["cache", "disable"])?;
    }
    let paused = f.ok(&["show", "1"])?;
    let events = f.ok(&["events", "--after", "0"])?;
    let notes = events["events"].as_array().unwrap();
    assert_eq!(
        notes
            .iter()
            .filter(|event| event["kind"] == "cache_maintenance.started")
            .count(),
        1
    );
    assert!(
        notes.iter().any(|event| {
            event["attempt_id"] == paused["attempts"][0]["id"]
                && event["kind"] == "attempt.paused"
                && event["message"]
                    .as_str()
                    .unwrap()
                    .contains("stray-cache/output")
        }),
        "{events}"
    );
    f.git(&[
        "restore",
        "--source=HEAD",
        "--staged",
        "--worktree",
        "README.md",
    ])?;
    fs::remove_file(f.root.join("stray-cache/output"))?;
    f.ok(&["run"])?;
    let finished = f.ok(&["show", "1"])?;
    assert_eq!(finished["status"], "succeeded", "{finished}");
    assert_eq!(finished["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(finished["attempts"][0]["id"], paused["attempts"][0]["id"]);
    assert_eq!(
        f.git(&["diff", "--name-only", "HEAD^", "HEAD"])?.trim(),
        "result.txt"
    );
    f.no_scratch()
}

#[test]
fn pause_during_maintenance_reaps_descendants_and_resume_preserves_the_attempt() -> Result {
    interrupt_maintenance(false)
}

#[test]
fn lost_runner_reaps_maintenance_and_resume_checks_its_worktree() -> Result {
    interrupt_maintenance(true)
}

fn interrupt_maintenance(kill: bool) -> Result {
    let f = Fixture::new()?;
    ignore_targets(&f.root)?;
    fs::create_dir(f.root.join("target"))?;
    fs::write(f.root.join("target/current"), "warm")?;
    let mut command = String::new();
    if kill {
        command.push_str("touch recovery-stray; ");
    }
    command.push_str(r#"sleep infinity & child=$!; printf '%s\n' "$TMPDIR" "$child" > target/starting; mv target/starting target/started; wait "$child""#);
    let enabled = f.ok(&["cache", "set", "--command", &command])?;
    f.add("Resume after interrupted maintenance")?;
    let mut runner = Running(
        f.process()
            .env(CHECK_CLOCK.0, CHECK_CLOCK.1)
            .args(["run"])
            .stdout(Stdio::null())
            .spawn()?,
    );
    let ready = f.root.join("target/started");
    support::eventually("maintenance starts", || Ok(ready.is_file().then_some(())))?;
    let started = fs::read_to_string(ready)?;
    let (scratch, pid) = started.trim_end().split_once('\n').unwrap();
    let pid = pid.parse::<u32>()?;
    assert!(Path::new(scratch).is_dir());
    assert!(support::start_time(pid)?.is_some());
    let attempt = f.ok(&["show", "1"])?["attempts"][0]["id"].clone();
    assert!(attempt.is_i64());
    assert!(!f.root.join("result.txt").exists());
    assert_eq!(
        f.process()
            .args(["cache", "set", "--timeout-ms", "30000"])
            .output()?
            .status
            .code(),
        Some(4),
    );
    let disable = f.process().args(["cache", "disable"]).output()?;
    assert_eq!(disable.status.code(), Some(4));
    assert_eq!(f.ok(&["cache"])?, enabled);

    if kill {
        runner.0.kill()?;
    } else {
        let mut terminal = Terminal::open_project(BIN, f.scratch.path(), &f.root, 120, 34)?;
        terminal.screen("maintenance start appears on Current Task", |screen| {
            screen.contains("Build cache maintenance started")
        })?;
        let pause = f.ok(&["pause"])?;
        assert_eq!(pause["runner_was_running"], true, "{pause}");
        terminal.screen("Current Task is paused", |screen| {
            screen.contains(" : ‖ #1 ") && support::paused(screen)
        })?;
        terminal.send("q")?;
        terminal.finish()?;
    }
    runner.0.wait()?;
    f.guardian_finished()?;
    assert!(support::start_time(pid)?.is_none());
    assert!(!Path::new(scratch).exists());
    f.ok(&["cache", "set", "--timeout-ms", "30000"])?;
    if kill {
        let report = f.ok(&["run"])?;
        assert!(report.to_string().contains("recovery-stray"), "{report}");
        assert!(!f.root.join("result.txt").exists());
        fs::remove_file(f.root.join("recovery-stray"))?;
    }
    let paused = f.ok(&["show", "1"])?;
    assert_eq!(paused["status"], "paused", "{paused}");
    assert_eq!(paused["attempts"][0]["id"], attempt);
    assert_eq!(paused["attempts"][0]["active_ms"], 0);
    f.bounded_output(
        f.process().args(["run"]),
        "resume after maintenance interruption",
    )?;
    let finished = f.ok(&["show", "1"])?;
    assert_eq!(finished["status"], "succeeded");
    assert_eq!(finished["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(finished["attempts"][0]["id"], attempt);
    assert_eq!(fs::read_to_string(f.root.join("target/started"))?, started);
    assert_eq!(fs::read_to_string(f.root.join("target/current"))?, "warm");
    f.no_scratch()
}

#[test]
fn settings_require_a_fresh_owner_opt_in_after_relocation() -> Result {
    let f = Fixture::new()?;
    let command = "touch target/maintenance";
    let opt_in = &[
        "cache",
        "set",
        "--command",
        command,
        "--timeout-ms",
        "16000",
        "--if-version",
        "0",
    ];
    let ai = f
        .process()
        .args(["--actor-kind", "ai", "--actor", "worker"])
        .args(opt_in)
        .output()?;
    assert_eq!(ai.status.code(), Some(4));
    let enabled = f.ok(opt_in)?;
    let stale = f
        .process()
        .args(["cache", "set", "--timeout-ms", "22000", "--if-version", "0"])
        .output()?;
    assert_eq!(stale.status.code(), Some(4));
    assert_eq!(f.ok(&["cache"])?, enabled);
    let disable = f
        .process()
        .args(["cache", "disable", "--if-version", "0"])
        .output()?;
    assert_eq!(disable.status.code(), Some(4));
    assert_eq!(f.ok(&["cache"])?, enabled);
    let destination = f.scratch.path().join("relocated");
    fs::rename(&f.root, &destination)?;
    f.ok_in(
        &destination,
        &["project-move", "1", destination.to_str().unwrap()],
    )?;
    let moved = f.ok_in(&destination, &["cache"])?;
    assert_eq!(moved["maintenance"]["command"], serde_json::Value::Null);
    assert_eq!(moved["maintenance"]["timeout_ms"], 16_000);
    assert_eq!(moved["maintenance"]["version"], 2);
    assert_eq!(moved["maintenance"]["root"], destination.to_str().unwrap());
    Ok(())
}
