use super::{Fixture, Running};
use crate::support::{self, Result};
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
    assert_eq!(default["maintenance"]["root"], f.root.to_str().unwrap());

    let cache = f.scratch.path().join("cache/ktask-dev");
    let scratch_root = cache.join("scratch");
    fs::create_dir_all(scratch_root.join("run-abandoned"))?;
    fs::write(scratch_root.join("run-abandoned/junk"), "old")?;
    let live = Scratch::new(&cache.join("workers"))?;
    fs::write(live.path().join("output"), "live")?;
    f.add("Missing target")?;
    f.ok(&["run", "--one"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert!(!target.exists());
    assert!(!scratch_root.join("run-abandoned").exists());
    assert_eq!(fs::read_to_string(live.path().join("output"))?, "live");

    fs::create_dir(&target)?;
    f.add("Empty ignored target")?;
    f.ok(&["run", "--one"])?;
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
    f.ok(&["run", "--one"])?;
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
            .args(["run", "--one"])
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
        f.process().args(["run", "--one"]),
        "first project before other build finishes",
    )?;
    assert!(blocked.status.success(), "{blocked:?}");
    let log = String::from_utf8(blocked.stderr)?;
    assert!(
        log.contains(&format!("{:?}", f.root)) && log.contains(cleanup),
        "{log}"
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
    f.ok(&["run", "--one"])?;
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
fn interrupted_maintenance_reaps_descendants_and_resume_preserves_the_attempt() -> Result {
    let f = Fixture::new()?;
    ignore_targets(&f.root)?;
    fs::create_dir(f.root.join("target"))?;
    fs::write(f.root.join("target/current"), "warm")?;
    let command = r#"sleep 60 & child=$!; printf '%s\n' "$TMPDIR" "$child" > target/starting; mv target/starting target/started; wait "$child""#;
    f.ok(&["cache", "set", "--command", command])?;
    f.add("Resume after interrupted maintenance")?;
    let mut runner = Running(
        f.process()
            .args(["run", "--one"])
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
            .args(["cache", "disable"])
            .output()?
            .status
            .code(),
        Some(4),
    );

    runner.0.kill()?;
    runner.0.wait()?;
    f.guardian_finished()?;
    assert!(support::start_time(pid)?.is_none());
    assert!(!Path::new(scratch).exists());
    f.bounded_output(
        f.process().args(["run", "--one"]),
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
    let opt_in = &["cache", "set", "--command", command, "--if-version", "0"];
    let ai = f
        .process()
        .args(["--actor-kind", "ai", "--actor", "worker"])
        .args(opt_in)
        .output()?;
    assert_eq!(ai.status.code(), Some(4));
    f.ok(opt_in)?;
    let stale = f
        .process()
        .args(["cache", "disable", "--if-version", "0"])
        .output()?;
    assert_eq!(stale.status.code(), Some(4));
    let destination = f.scratch.path().join("relocated");
    fs::rename(&f.root, &destination)?;
    f.ok_in(
        &destination,
        &["project-move", "1", destination.to_str().unwrap()],
    )?;
    let moved = f.ok_in(&destination, &["cache"])?;
    assert_eq!(moved["maintenance"]["command"], serde_json::Value::Null);
    assert_eq!(moved["maintenance"]["version"], 2);
    assert_eq!(moved["maintenance"]["root"], destination.to_str().unwrap());
    Ok(())
}
