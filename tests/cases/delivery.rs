//! Real Git fixtures; only provider and gh responses are deterministic mocks.
//!
//! A `git` wrapper or a hook that holds a command where a test wants it never lets it return
//! (`exec sleep infinity`): the command lasts until the supervisor stops it or, after a crash,
//! its guardian does. Only a command that runs outside a guardian waits for a file instead.
use super::*;

impl Fixture {
    /// Replaces `before` in the provider script with `after`, for a test that needs one
    /// line of a shared mode to behave differently. The line must be there.
    pub(super) fn patch_provider(&self, before: &str, after: &str) -> Result {
        let path = self.scratch.path().join("bin/codex");
        let script = fs::read_to_string(&path)?;
        assert!(
            script.contains(before),
            "the provider script has no {before:?}"
        );
        support::write_executable(&path, script.replace(before, after))
    }
    /// Passes every retry backoff the first three attempts have announced, on their fixture
    /// clocks (see [`Self::set_clock`]). A backoff is at most four seconds and its end is
    /// fixed before its announcement is stored, so a clock that stands at four seconds for
    /// each announcement of its attempt has passed all of them, and it moves for nothing
    /// else. A probe that waits for what follows a backoff calls this first.
    pub(super) fn pass_announced_backoffs(&self) -> Result {
        let db = self.db()?;
        for attempt in 1..=3 {
            let announced: i64 = db.connection().query_row(
                "SELECT count(*) FROM attempt_output WHERE attempt_id=?1 AND stream='system'
                 AND (content LIKE '%automatic retry%' OR content LIKE 'Git delivery retry:%')",
                [attempt],
                |row| row.get(0),
            )?;
            self.set_clock(attempt, announced * 4000)?;
        }
        Ok(())
    }
    /// `ktask run` on the fixture clocks, with its retry backoffs passed instead of waited
    /// for.
    pub(super) fn start_past_backoffs(&self) -> Result<Running> {
        self.pass_announced_backoffs()?;
        Ok(Running(self.clocked_run().spawn()?))
    }
    /// [`Self::start_past_backoffs`] to its end: the exit code and what the run said.
    pub(super) fn run_past_backoffs(&self) -> Result<(Option<i32>, String)> {
        let mut run = self.start_past_backoffs()?;
        support::eventually("the run ends", || {
            self.pass_announced_backoffs()?;
            Ok(run.0.try_wait()?)
        })?;
        ended(run)
    }
    /// [`Self::run_past_backoffs`] of a run that succeeds.
    pub(super) fn ok_past_backoffs(&self) -> Result {
        let (code, said) = self.run_past_backoffs()?;
        assert_eq!(code, Some(0), "{said}");
        Ok(())
    }
    /// `ktask run --background` on the fixture clocks until task 1 is `state`, with its
    /// retry backoffs passed instead of waited for.
    fn background_past_backoffs(&self, state: &str) -> Result {
        self.pass_announced_backoffs()?;
        let run = self
            .process()
            .env(ACTIVE_CLOCK.0, ACTIVE_CLOCK.1)
            .args(["run", "--background"])
            .output()?;
        assert!(run.status.success(), "{run:?}");
        support::eventually(&format!("task 1 {state}"), || {
            self.pass_announced_backoffs()?;
            let status: String = self.db()?.connection().query_row(
                "SELECT status FROM task_details WHERE id=1",
                [],
                |row| row.get(0),
            )?;
            Ok((status == state).then_some(()))
        })
    }
    /// Whether the marker a fixture touches when it holds a command exists.
    fn marked(&self, marker: &str) -> Result<Option<()>> {
        Ok(self.scratch.path().join(marker).exists().then_some(()))
    }
}

/// A verified tree was ready, but Git moved HEAD before checkpoint could commit it.
fn checkpoint_intent(f: &Fixture, advance: bool) -> Result<(String, String)> {
    use ktask_rs_mk3::storage::execution::StartAttempt;
    f.add("Recover stale checkpoint intent")?;
    let expected = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    fs::write(f.root.join("result.txt"), "verified\n")?;
    f.git(&["add", "result.txt"])?;
    let verified = f.git(&["write-tree"])?.trim().to_owned();
    f.git(&["restore", "--staged", "result.txt"])?;
    let mut db = f.db()?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64;
    let attempt = db.start_attempt(StartAttempt {
        task_id: 1,
        expected_version: 1,
        execution_token: "checkpoint-intent",
        now_ms,
    })?;
    db.connection().execute(
        "UPDATE attempts SET state='paused',base_commit=?2 WHERE id=?1",
        rusqlite::params![attempt, expected],
    )?;
    db.connection().execute("INSERT INTO attempt_progress(attempt_id,repair_round,phase,context,evidence,verified_tree) VALUES (?1,0,'complete','Verified checks and judges','passed',?2)",rusqlite::params![attempt,verified])?;
    db.connection().execute("INSERT INTO attempt_delivery(attempt_id,mode,remote,destination_url,base_branch,stage,checkpoint_head) VALUES (?1,'local','','','master','checkpointing',?2)",rusqlite::params![attempt,expected])?;
    db.connection().execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) SELECT project_id,task_id,id,started_at_ms,'supervisor.released','info','Fixture handoff' FROM attempts WHERE id=?1",[attempt])?;
    drop(db);
    if advance {
        fs::write(f.root.join("owner.txt"), "owner change\n")?;
        f.git(&["add", "owner.txt"])?;
        f.git(&["commit", "-qm", "owner advanced HEAD"])?;
    }
    Ok((expected, f.git(&["rev-parse", "HEAD"])?.trim().to_owned()))
}

#[test]
fn observer_repair_runs_before_the_delivery_operation_it_unblocks() -> Result {
    for mode in ["direct", "pr"] {
        let f = Fixture::with_observer()?;
        f.provider("observer-second-look")?;
        let bare = remote(&f)?;
        let main = f.git_in(&bare, &["rev-parse", "main"])?;
        f.ok(&["delivery", "--mode", mode])?;
        fs::write(f.scratch.path().join("pin-requires-marker"), mode)?;
        if mode == "pr" {
            gh(&f, false)?;
        }
        support::write_executable(
            &f.scratch.path().join("bin/git"),
            br#"#!/bin/sh
case " $* " in
  *" remote get-url --push "*) if [ ! -f "$2/observer-repaired" ]; then
    echo 'Missing generated preparation marker' >&2; exit 1; fi;;
esac
case " $* " in
  *" remote get-url "*) if [ "$(cat "$HOME/pin-requires-marker")" = pr ]; then
    printf 'https://github.com/owner/repo.git\n'; exit 0; fi;;
esac
exec /usr/bin/git "$@"
"#,
        )?;
        f.add("Restore local preparation and deliver the original work")?;
        f.ok(&["run", "--background"])?;
        f.state("succeeded")?;
        f.supervisor_stopped()?;
        let branch = f.git(&["branch", "--show-current"])?;
        let branch = branch.trim();
        if mode == "pr" {
            assert!(branch.starts_with("ktask/project-"), "{branch}");
            assert_eq!(f.git_in(&bare, &["rev-parse", "main"])?, main);
            assert!(f.scratch.path().join("pr-created").is_file());
        } else {
            assert_eq!(branch, "main");
        }
        assert!(f.root.join("observer-repaired").is_file());
        assert_eq!(
            f.git_in(&bare, &["show", &format!("{branch}:result.txt")])?,
            "verified\n"
        );
        assert_eq!(
            f.git_in(&bare, &["show", &format!("{branch}:observer-repaired")])?,
            ""
        );
        let db = f.db()?;
        let row: (i64, i64, bool, i64) = db.connection().query_row(
            "SELECT repair_round,(SELECT count(*) FROM recovery_repairs),supervisor_repair_prompt IS NULL,
                    (SELECT count(*) FROM attempt_steps WHERE report='Wrote the marker and asked before retrying')
         FROM attempts JOIN attempt_progress ON attempt_id=id WHERE task_id=1",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        )?;
        assert_eq!(row, (1, 1, true, i64::from(mode == "pr")));
        one_attempt(&f)?;
        f.no_scratch()?;
    }
    Ok(())
}

#[test]
fn observer_repair_runs_before_adoption_and_reconciliation_of_retained_checkpoints() -> Result {
    for gate in ["adopt", "reconcile"] {
        let f = Fixture::with_observer()?;
        fs::write(f.root.join(".gitignore"), "observer-repaired\n")?;
        f.git(&["add", ".gitignore"])?;
        f.git(&["commit", "-qm", "Ignore generated preparation marker"])?;
        let checkpoint = if gate == "adopt" {
            let checkpoint = stopped_checkpoint(&f)?;
            f.git(&["push", "origin", "HEAD^:refs/heads/alternate"])?;
            f.ok(&["delivery", "--base", "alternate"])?;
            checkpoint
        } else {
            checkpoint_intent(&f, false)?;
            f.git(&["add", "result.txt"])?;
            f.git(&["commit", "-qm", "ktask: task #1, attempt #1"])?;
            f.git(&["rev-parse", "HEAD"])?
        };
        f.provider("observer-second-look")?;
        fs::write(f.scratch.path().join("pin-requires-marker"), gate)?;
        support::write_executable(
            &f.scratch.path().join("bin/git"),
            br#"#!/bin/sh
gate=$(cat "$HOME/pin-requires-marker")
case "$gate $* " in
  adopt*" switch --no-overwrite-ignore "*"alternate "*) marker="$PWD/observer-repaired" ;;
  reconcile*" rev-parse HEAD^{tree} "*) marker="$2/observer-repaired" ;;
esac
if [ -n "$marker" ] && [ ! -f "$marker" ]; then
  echo "Missing checkpoint preparation marker for $gate" >&2
  exit 1
fi
exec /usr/bin/git "$@"
"#,
        )?;
        f.background_past_backoffs("succeeded")?;
        f.supervisor_stopped()?;
        assert!(f.root.join("observer-repaired").is_file(), "{gate}");
        assert_eq!(f.git(&["rev-parse", "HEAD"])?, checkpoint, "{gate}");
        assert_eq!(f.git(&["show", "HEAD:result.txt"])?, "verified\n");
        if gate == "adopt" {
            assert!(
                f.git(&["ls-remote", "origin", "refs/heads/alternate"])?
                    .starts_with(checkpoint.trim())
            );
        }
        let db = f.db()?;
        let row: (i64, i64, i64, bool) = db.connection().query_row(
            "SELECT repair_round,(SELECT count(*) FROM recovery_repairs),
                    (SELECT count(*) FROM events WHERE kind='attempt.paused' AND instr(message,?1)>0),
                    supervisor_repair_prompt IS NULL
             FROM attempts JOIN attempt_progress ON attempt_id=id ORDER BY id DESC LIMIT 1",
            [format!("Missing checkpoint preparation marker for {gate}")],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        )?;
        assert_eq!(row, (1, 1, 1, true), "{gate}");
        f.no_scratch()?;
    }
    Ok(())
}

#[test]
fn direct_delivery_preserves_local_commits_and_publishes_only_verified_work() -> Result {
    for owner_branch in ["main", "owner-feature"] {
        let f = Fixture::new()?;
        let bare = remote(&f)?;
        if owner_branch != "main" {
            f.git(&["switch", "--create", owner_branch])?;
        }
        let upstream = f.git(&["rev-parse", "HEAD"])?;
        fs::write(f.root.join("owner-commit.txt"), "owner commit\n")?;
        f.git(&["add", "owner-commit.txt"])?;
        f.git(&["commit", "-qm", "unpublished owner commit"])?;
        let owner = f.git(&["rev-parse", "HEAD"])?;
        fs::write(f.root.join("owner-dirty.txt"), "owner untracked\n")?;
        f.ok(&["delivery", "--mode", "direct"])?;
        f.add("Check and deliver from remote main")?;
        f.ok(&["run"])?;
        assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
        assert_eq!(f.git(&["branch", "--show-current"])?.trim(), owner_branch);
        f.git(&["merge-base", "--is-ancestor", owner.trim(), "HEAD"])?;
        assert_eq!(
            fs::read_to_string(f.root.join("owner-dirty.txt"))?,
            "owner untracked\n"
        );
        assert_eq!(
            f.git_in(&bare, &["show", "refs/heads/main:result.txt"])?,
            "verified\n"
        );
        assert_eq!(
            f.git_in(&bare, &["rev-parse", "refs/heads/main^"])?,
            upstream
        );
        assert_eq!(
            f.git_in(&bare, &["ls-tree", "-r", "--name-only", "refs/heads/main"])?,
            "README.md\nresult.txt\n"
        );
        one_attempt(&f)?;
    }
    Ok(())
}

#[test]
fn conflicting_owner_commit_is_named_and_retained_while_direct_queue_finishes() -> Result {
    let f = Fixture::new()?;
    let bare = remote(&f)?;
    fs::write(f.root.join("result.txt"), "owner version\n")?;
    f.git(&["add", "result.txt"])?;
    f.git(&["commit", "-qm", "Unpublished owner result"])?;
    let owner = f.git(&["rev-parse", "HEAD"])?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Publish verified result")?;
    f.add("Continue despite overlapping local history")?;
    f.ok(&["run", "--background"])?;
    support::eventually("second task succeeds", || {
        Ok((f.ok(&["show", "2"])?["status"] == "succeeded").then_some(()))
    })?;
    f.supervisor_stopped()?;
    let reference = "refs/worktree/ktask/owner-tips/main";
    assert_eq!(f.git(&["rev-parse", reference])?, owner);
    assert_eq!(
        f.git(&["show", &format!("{reference}:result.txt")])?,
        "owner version\n"
    );
    assert_eq!(f.git_in(&bare, &["show", "main:result.txt"])?, "verified\n");
    assert_eq!(
        f.git(&["rev-parse", "HEAD"])?,
        f.git_in(&bare, &["rev-parse", "main"])?
    );
    assert_eq!(f.git(&["status", "--porcelain"])?, "");
    let log = fs::read_to_string(f.scratch.path().join("state/ktask-dev/runner-1.log"))?;
    assert!(
        log.contains(&format!("Local history remains at {reference}")),
        "{log}"
    );
    Ok(())
}

#[test]
fn direct_delivery_preserves_ignored_files_at_incoming_path_collisions() -> Result {
    let f = Fixture::new()?;
    fs::write(
        f.root.join(".gitignore"),
        "ignored-file\nignored-dir/\nignored-parent\nunrelated-ignored\n",
    )?;
    f.git(&["add", ".gitignore"])?;
    f.git(&["commit", "-qm", "Ignore owner-local paths"])?;
    let bare = remote(&f)?;
    fs::write(f.root.join("owner-commit.txt"), "local commit\n")?;
    f.git(&["add", "owner-commit.txt"])?;
    f.git(&["commit", "-qm", "Local main diverges"])?;
    fs::write(f.root.join("ignored-file"), "owner file\n")?;
    fs::create_dir_all(f.root.join("ignored-dir/deep"))?;
    fs::write(f.root.join("ignored-dir/deep/data"), "owner nested file\n")?;
    fs::write(f.root.join("ignored-parent"), "owner parent file\n")?;
    fs::write(f.root.join("unrelated-ignored"), "owner untouched\n")?;
    let peer = f.scratch.path().join("peer");
    f.git(&[
        "clone",
        "-qb",
        "main",
        bare.to_str().unwrap(),
        peer.to_str().unwrap(),
    ])?;
    fs::write(peer.join("ignored-file"), "remote file\n")?;
    fs::write(peer.join("ignored-dir"), "remote replaces directory\n")?;
    fs::create_dir(peer.join("ignored-parent"))?;
    fs::write(
        peer.join("ignored-parent/tracked"),
        "remote replaces parent\n",
    )?;
    f.git_in(
        &peer,
        &[
            "add",
            "-f",
            "ignored-file",
            "ignored-dir",
            "ignored-parent/tracked",
        ],
    )?;
    f.git_in(
        &peer,
        &[
            "-c",
            "user.name=Peer",
            "-c",
            "user.email=peer@example.com",
            "commit",
            "-qm",
            "Track former ignored paths",
        ],
    )?;
    f.git_in(&peer, &["push", "origin", "main"])?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Deliver over incoming ignored-path collisions")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(
        f.git(&["show", "stash@{0}^3:ignored-file"])?,
        "owner file\n"
    );
    assert_eq!(
        f.git(&["show", "stash@{0}^3:ignored-dir/deep/data"])?,
        "owner nested file\n"
    );
    assert_eq!(
        f.git(&["show", "stash@{0}^3:ignored-parent"])?,
        "owner parent file\n"
    );
    assert_eq!(
        fs::read_to_string(f.root.join("unrelated-ignored"))?,
        "owner untouched\n"
    );
    assert_eq!(
        f.git_in(&bare, &["show", "main:ignored-parent/tracked"])?,
        "remote replaces parent\n"
    );
    assert_eq!(f.git_in(&bare, &["show", "main:result.txt"])?, "verified\n");
    Ok(())
}

#[test]
fn direct_delivery_preserves_ignored_bytes_when_remote_advances_after_checks() -> Result {
    let f = Fixture::new()?;
    fs::write(f.root.join(".gitignore"), "ignore-me\n")?;
    f.git(&["add", ".gitignore"])?;
    f.git(&["commit", "-qm", "Ignore an owner-local file"])?;
    let bare = remote(&f)?;
    fs::write(f.root.join("ignore-me"), "owner ignored bytes\n")?;
    let peer = f.scratch.path().join("peer");
    f.git(&[
        "clone",
        "-qb",
        "main",
        bare.to_str().unwrap(),
        peer.to_str().unwrap(),
    ])?;
    fs::write(peer.join("ignore-me"), "remote tracked bytes\n")?;
    f.git_in(&peer, &["add", "-f", "ignore-me"])?;
    f.git_in(
        &peer,
        &[
            "-c",
            "user.name=Peer",
            "-c",
            "user.email=peer@example.com",
            "commit",
            "-qm",
            "Track ignored file",
        ],
    )?;
    f.ok(&[
        "check-set",
        "build",
        "--command",
        r#"
        test -f result.txt || exit 1
        if ! test -f "$HOME/remote-advanced"; then
            git -C "$HOME/peer" push origin main || exit 1
            touch "$HOME/remote-advanced"
        fi
    "#,
    ])?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Publish after checking a changing base")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(
        f.git(&["show", "stash@{0}^3:ignore-me"])?,
        "owner ignored bytes\n"
    );
    assert_eq!(
        f.git_in(&bare, &["show", "main:ignore-me"])?,
        "remote tracked bytes\n"
    );
    assert_eq!(f.git_in(&bare, &["show", "main:result.txt"])?, "verified\n");
    one_attempt(&f)?;
    Ok(())
}

#[test]
fn direct_delivery_reviews_and_publishes_owned_prerequisite_work() -> Result {
    let f = Fixture::new()?;
    let bare = remote(&f)?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.fail_checks(11)?;
    f.provider("judge-insert")?;
    f.add("Retain unfinished work for the prerequisite")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(f.ok(&["show", "2"])?["status"], "succeeded");
    assert_eq!(
        f.git_in(&bare, &["show", "refs/heads/main:result.txt"])?,
        "verified\n"
    );
    let history = f.git_in(&bare, &["log", "--format=%s", "refs/heads/main"])?;
    assert!(
        history.contains("ktask: preserve unfinished task #1"),
        "{history}"
    );
    let prompt = fs::read_to_string(f.scratch.path().join("first-review-prompt"))?;
    assert!(prompt.contains("ktask: preserve unfinished task #1"));
    Ok(())
}

#[test]
fn overlapping_owner_edit_stays_in_named_stash_while_queue_continues() -> Result {
    let f = Fixture::new()?;
    fs::write(f.root.join("result.txt"), "owner version\n")?;
    f.add("Write reviewed version")?;
    f.add("Continue after the first task")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(f.ok(&["show", "2"])?["status"], "succeeded");
    assert_eq!(f.git(&["show", "HEAD:result.txt"])?, "verified\n");
    assert_eq!(
        f.git(&["show", "stash@{0}^3:result.txt"])?,
        "owner version\n"
    );
    assert!(
        f.git(&["stash", "list"])?
            .contains("ktask: owner work before execution")
    );
    assert_eq!(f.git(&["status", "--porcelain"])?, "");
    Ok(())
}

#[test]
fn stale_checkpoint_resume_stop_run_and_restart_recover_without_losing_stash() -> Result {
    let f = Fixture::new()?;
    let (expected, current) = checkpoint_intent(&f, true)?;
    for _ in 0..2 {
        let resumed = f.ok(&["run"])?;
        assert!(resumed["message"].to_string().contains(&expected));
        assert!(resumed["message"].to_string().contains(&current));
        assert!(resumed["message"].to_string().contains("restart 1"));
    }
    f.ok(&["stop", "1"])?;
    assert!(
        f.git(&["stash", "list", "--format=%gs"])?
            .contains("ktask: task #1 attempt #1")
    );
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    let db = f.db()?;
    let (stage, head, target): (String, Option<String>, Option<i64>) = db.connection().query_row(
        "SELECT stage,checkpoint_head,handoff_target FROM attempt_delivery WHERE attempt_id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!((stage.as_str(), head, target), ("work", None, None));
    assert!(
        f.git(&["stash", "list", "--format=%gs"])?
            .contains("ktask: task #1 attempt #1")
    );
    Ok(())
}

#[test]
fn restart_command_recovers_stale_checkpoint_in_private_project() -> Result {
    let f = Fixture::new()?;
    checkpoint_intent(&f, true)?;
    let stale = f
        .process()
        .args(["--json", "restart", "1", "--if-version", "1"])
        .output()?;
    assert_eq!(stale.status.code(), Some(4));
    f.add("Continue queued work after restart")?;
    let later = f.process().args(["--json", "restart", "2"]).output()?;
    assert_eq!(later.status.code(), Some(4));
    let output = f
        .process()
        .args([
            "--json",
            "--actor-kind",
            "ai",
            "--actor",
            "repair-bot",
            "restart",
            "1",
            "--if-version",
            "2",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice::<Value>(&output.stdout)?["data"].clone();
    assert_eq!(result["action"], "restarted");
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(f.ok(&["show", "2"])?["status"], "succeeded");
    let service = Service::open(f.db()?, &f.root, None)?;
    let session = service.execution_session()?.expect("restart session");
    assert_eq!(session.state, "completed");
    let event: String = f.db()?.connection().query_row("SELECT message FROM events WHERE kind='task.restart_requested' AND task_id=1 ORDER BY id DESC LIMIT 1",[],|r|r.get(0))?;
    assert_eq!(event, "Restart requested by ai repair-bot");
    Ok(())
}

#[test]
fn unpublished_checkpoint_below_owner_commit_blocks_automatic_retirement() -> Result {
    let f = Fixture::new()?;
    let (expected, _) = checkpoint_intent(&f, false)?;
    f.git(&["add", "result.txt"])?;
    f.git(&["commit", "-qm", "ktask: task #1, attempt #1"])?;
    fs::write(f.root.join("owner.txt"), "new owner work\n")?;
    f.git(&["add", "owner.txt"])?;
    f.git(&["commit", "-qm", "owner work after checkpoint"])?;
    let current = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    f.ok(&["stop", "1"])?;
    let stopped = f.ok(&["run"])?;
    let message = stopped["message"].to_string();
    assert!(
        message.contains(&expected) && message.contains(&current) && message.contains("restart 1"),
        "{message}"
    );
    let stage: String = f.db()?.connection().query_row(
        "SELECT stage FROM attempt_delivery WHERE attempt_id=1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(stage, "checkpointing");
    assert_eq!(f.git(&["rev-parse", "HEAD"])?.trim(), current);
    Ok(())
}

#[test]
fn created_but_unacknowledged_checkpoint_is_inherited_and_reverified() -> Result {
    let f = Fixture::new()?;
    checkpoint_intent(&f, false)?;
    f.git(&["add", "result.txt"])?;
    f.git(&["commit", "-qm", "ktask: task #1, attempt #1"])?;
    let checkpoint = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    f.ok(&["stop", "1"])?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    let stage: String = f.db()?.connection().query_row(
        "SELECT stage FROM attempt_delivery WHERE attempt_id=1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(stage, "checkpointed");
    assert_eq!(f.git(&["rev-parse", "HEAD"])?.trim(), checkpoint);
    Ok(())
}

/// An interrupted successor may point its new checkpoint intent at a commit made by
/// its predecessor. The commit subject names that predecessor, not the successor.
fn inherited_checkpoint(f: &Fixture) -> Result<String> {
    use ktask_rs_mk3::storage::execution::StartAttempt;

    let bare = remote(f)?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Retain predecessor checkpoint")?;
    let base = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    let mut db = f.db()?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64;
    let first = db.start_attempt(StartAttempt {
        task_id: 1,
        expected_version: 1,
        execution_token: "first-checkpoint",
        now_ms,
    })?;
    fs::write(f.root.join("result.txt"), "verified work\n")?;
    f.git(&["add", "result.txt"])?;
    f.git(&[
        "commit",
        "-qm",
        &format!("ktask: task #1, attempt #{first}"),
    ])?;
    let checkpoint = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    let tree = f.git(&["rev-parse", "HEAD^{tree}"])?.trim().to_owned();
    db.connection().execute(
        "UPDATE attempts SET state='paused',base_commit=?2 WHERE id=?1",
        rusqlite::params![first, base],
    )?;
    db.connection().execute(
        "INSERT INTO attempt_progress(attempt_id,repair_round,phase,context,evidence,verified_tree) VALUES (?1,0,'complete','Verified checks and judges','passed',?2)",
        rusqlite::params![first, tree],
    )?;
    db.connection().execute(
        "INSERT INTO attempt_delivery(attempt_id,mode,remote,destination_url,base_branch,stage,checkpoint_head) VALUES (?1,'direct','origin',?2,'main','checkpointed',?3)",
        rusqlite::params![first, bare.to_str().unwrap(), checkpoint],
    )?;
    db.connection().execute(
        "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) SELECT project_id,task_id,id,started_at_ms,'supervisor.released','info','Fixture handoff' FROM attempts WHERE id=?1",
        [first],
    )?;
    drop(db);
    f.ok(&["stop", "1"])?;
    Ok(checkpoint)
}

fn interrupt_inherited_checkpoint(f: &Fixture, checkpoint: &str, marker: &str) -> Result {
    use ktask_rs_mk3::application::delivery::Stage;
    use ktask_rs_mk3::application::progress::Phase;

    let mut service = Service::find(f.db()?, &f.root)?.expect("project");
    let task = service.current_task()?.expect("current task");
    let run = service.begin_run(
        VersionedTask {
            id: task.id,
            version: task.version,
        },
        marker,
        checkpoint,
        true,
    )?;
    let config = service.delivery_config()?;
    let destination = f.git(&["remote", "get-url", "--push", "origin"])?;
    assert!(service.claim_delivery_handoff(&run, &config, None, destination.trim())?);
    let mut progress = service.progress(&run)?.expect("inherited progress");
    progress.phase = Phase::Complete;
    progress.verified_tree = f.git(&["rev-parse", "HEAD^{tree}"])?.trim().to_owned();
    service.save_progress(&run, &progress)?;
    service.delivery_stage(&run, Stage::Checkpointing, Some(checkpoint), None)?;
    let attempt = run.attempt;
    drop(service);
    let db = f.db()?;
    db.connection()
        .execute("UPDATE attempts SET state='paused' WHERE id=?1", [attempt])?;
    db.connection().execute(
        "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) SELECT project_id,task_id,id,started_at_ms,'supervisor.released','info','Fixture handoff' FROM attempts WHERE id=?1",
        [attempt],
    )?;
    drop(db);
    fs::write(f.root.join(format!("{marker}.txt")), "unpublished work\n")?;
    Ok(())
}

#[test]
fn inherited_checkpoint_survives_stop_run_and_repeated_restart() -> Result {
    for restart in [false, true] {
        let f = Fixture::new()?;
        let checkpoint = inherited_checkpoint(&f)?;
        f.add("Leave the successor queued when stopping after the checkpoint task")?;
        interrupt_inherited_checkpoint(&f, &checkpoint, "successor")?;
        f.ok(&["stop", "1"])?;
        f.ok(&["stop-after", "1"])?;
        if restart {
            interrupt_inherited_checkpoint(&f, &checkpoint, "next-successor")?;
            let result = f.ok(&["restart", "1"])?;
            assert_eq!(result["message"], "Stopped after task #1 completed");
        } else {
            f.ok(&["run"])?;
        }
        assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
        let successor = f.ok(&["show", "2"])?;
        assert_eq!(successor["status"], "ready");
        assert_eq!(successor["attempts"], serde_json::json!([]));
        assert!(
            f.git(&["ls-remote", "origin", "refs/heads/main"])?
                .starts_with(&checkpoint),
            "inherited commit must be published"
        );
        let db = f.db()?;
        let attempts: i64 = db.connection().query_row(
            "SELECT count(*) FROM attempts WHERE task_id=1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(attempts, if restart { 4 } else { 3 });
        let fresh_verification: i64 = db.connection().query_row(
            "SELECT count(DISTINCT role) FROM attempt_steps WHERE attempt_id=(SELECT max(id) FROM attempts WHERE task_id=1) AND role IN ('check','review','validation') AND state='succeeded'",
            [], |r| r.get(0),
        )?;
        assert_eq!(fresh_verification, 3);
        assert!(
            f.git(&["stash", "list", "--format=%gs"])?
                .contains("ktask: task #1")
        );
    }
    Ok(())
}

#[test]
fn inherited_checkpoint_below_owner_commit_remains_tracked() -> Result {
    let f = Fixture::new()?;
    let checkpoint = inherited_checkpoint(&f)?;
    interrupt_inherited_checkpoint(&f, &checkpoint, "successor")?;
    fs::write(f.root.join("owner.txt"), "owner work\n")?;
    f.git(&["add", "owner.txt"])?;
    f.git(&["commit", "-qm", "owner work after inherited checkpoint"])?;
    let owner_head = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    f.ok(&["stop", "1"])?;
    let result = f.ok(&["run"])?;
    let message = result["message"].to_string();
    assert!(message.contains(&checkpoint) && message.contains(&owner_head));
    assert!(message.contains("ktask restart 1"));
    assert_eq!(f.git(&["rev-parse", "HEAD"])?.trim(), owner_head);
    let stage: String = f.db()?.connection().query_row(
        "SELECT stage FROM attempt_delivery WHERE attempt_id=2",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(stage, "checkpointing");
    assert!(
        f.git(&["stash", "list", "--format=%gs"])?
            .contains("ktask: task #1")
    );
    Ok(())
}

#[test]
fn amended_unacknowledged_checkpoint_is_preserved_and_reverified() -> Result {
    let f = Fixture::new()?;
    checkpoint_intent(&f, false)?;
    f.git(&["add", "result.txt"])?;
    f.git(&["commit", "-qm", "ktask: task #1, attempt #1"])?;
    let first = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    f.db()?.connection().execute(
        "UPDATE attempt_delivery SET checkpoint_head=?1 WHERE attempt_id=1",
        [&first],
    )?;
    fs::write(f.root.join("result.txt"), "verified amended\n")?;
    f.git(&["add", "result.txt"])?;
    let verified = f.git(&["write-tree"])?.trim().to_owned();
    f.db()?.connection().execute(
        "UPDATE attempt_progress SET verified_tree=?1 WHERE attempt_id=1",
        [&verified],
    )?;
    f.git(&["commit", "--amend", "--no-edit", "-q"])?;
    let amended = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    assert_ne!(first, amended);
    f.ok(&["stop", "1"])?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    let head: String = f.db()?.connection().query_row(
        "SELECT checkpoint_head FROM attempt_delivery WHERE attempt_id=1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(head, amended);
    Ok(())
}

#[test]
fn recovery_record_survives_interruption_before_next_attempt() -> Result {
    let f = Fixture::new()?;
    let (_, current) = checkpoint_intent(&f, true)?;
    f.ok(&["stop", "1"])?;
    let mut service = Service::find(f.db()?, &f.root)?.expect("project");
    let intent = service.checkpoint_handoff(1)?.expect("intent");
    service.resolve_checkpoint_handoff(&intent, 1, &current, false)?;
    assert!(
        service
            .resolve_checkpoint_handoff(&intent, 1, &current, false)
            .is_err()
    );
    drop(service);
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    Ok(())
}

#[test]
fn real_tui_restart_recovers_stale_checkpoint_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let f = Fixture::new()?;
        checkpoint_intent(&f, true)?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 130, 36)?;
        let before = t.screen("paused checkpoint and restart control", |s| {
            s.contains(" : ‖ #1 ") && crate::support::paused(s)
        })?;
        assert!(t.mouse_capture());
        if mouse {
            t.click_action("T Restart")?;
        } else {
            t.send("T")?;
        }
        let dialog = t.screen("restart confirmation", |s| {
            s.contains("Restart #1 Recover stale checkpoint intent") && s.contains("[Apply]")
        })?;
        if mouse {
            t.click("Apply")?;
        } else {
            t.send("\r")?;
        }
        let after = after_supervisor(&f, &t, "restart completed", |s| {
            crate::support::finished(s) && s.contains("Queue complete.")
        })?;
        assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
        for (phase, screen) in [
            ("control", &before),
            ("confirm", &dialog),
            ("outcome", &after),
        ] {
            crate::support::record(&format!("restart {phase}"), mouse, screen);
        }
        t.send("q")?;
        t.finish()?;
        f.no_scratch()?;
    }
    Ok(())
}

pub(super) fn mock_pr_destination(f: &Fixture, remote: &str) -> Result {
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        format!(
            r#"#!/bin/sh
case " $* " in
  *" remote get-url "*) printf 'https://github.com/owner/repo.git\n'; exit 0;;
esac
exec /usr/bin/git "$@"
# configured fixture remote: {remote}
"#
        ),
    )?;
    Ok(())
}
pub(super) fn remote(f: &Fixture) -> Result<PathBuf> {
    f.git(&["branch", "-M", "main"])?;
    let bare = f.scratch.path().join("remote.git");
    assert!(
        Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&bare)
            .status()?
            .success()
    );
    f.git(&["remote", "add", "origin", bare.to_str().unwrap()])?;
    f.git(&["push", "origin", "main"])?;
    Ok(bare)
}
fn one_attempt(f: &Fixture) -> Result {
    let count: i64 = f.db()?.connection().query_row(
        "SELECT count(*) FROM attempts WHERE task_id=1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 1);
    Ok(())
}
fn stopped_checkpoint(f: &Fixture) -> Result<String> {
    remote(f)?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        r#"#!/bin/sh
case " $* " in
 *" push "*) touch "$HOME/push-waiting"; exec sleep infinity;;
esac
exec /usr/bin/git "$@"
"#,
    )?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Retain verified checkpoint")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("checkpoint before push", || f.marked("push-waiting"))?;
    let checkpoint = f.git(&["rev-parse", "HEAD"])?;
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    f.ok(&["stop", "1", "--reason", "Change delivery settings"])?;
    fs::remove_file(f.scratch.path().join("bin/git"))?;
    Ok(checkpoint)
}

#[test]
fn stopped_checkpoint_uses_current_delivery_settings_in_real_remotes() -> Result {
    let f = Fixture::new()?;
    let checkpoint = stopped_checkpoint(&f)?;
    let stopped = f.scratch.snapshot()?;
    for change in ["local", "remote", "base", "unchanged"] {
        stopped.restore()?;
        let old_remote = f.git(&["ls-remote", "origin", "refs/heads/main"])?;
        let target = match change {
            "local" => {
                f.ok(&["delivery", "--mode", "local"])?;
                None
            }
            "remote" => {
                let second = f.scratch.path().join("second.git");
                assert!(
                    Command::new("git")
                        .args(["init", "--bare", "-q"])
                        .arg(&second)
                        .status()?
                        .success()
                );
                f.git(&["remote", "add", "second", second.to_str().unwrap()])?;
                f.git(&["push", "second", "HEAD^:refs/heads/main"])?;
                f.ok(&["delivery", "--remote", "second"])?;
                Some(("second", "main"))
            }
            "base" => {
                f.git(&["push", "origin", "HEAD^:refs/heads/alternate"])?;
                f.ok(&["delivery", "--base", "alternate"])?;
                Some(("origin", "alternate"))
            }
            _ => Some(("origin", "main")),
        };
        f.ok(&["run"])?;
        assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded", "{change}");
        assert_eq!(f.git(&["rev-parse", "HEAD"])?, checkpoint, "{change}");
        if let Some((remote, branch)) = target {
            assert!(
                f.git(&["ls-remote", remote, &format!("refs/heads/{branch}")])?
                    .starts_with(checkpoint.trim()),
                "{change}"
            );
        }
        if change != "unchanged" {
            assert_eq!(
                f.git(&["ls-remote", "origin", "refs/heads/main"])?,
                old_remote,
                "{change}"
            );
        }
        let rows: Vec<(String,String,String,i64)> = f.db()?.connection().prepare("SELECT mode,remote,base_branch,retargeted FROM attempt_delivery ORDER BY attempt_id")?.query_map([], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        assert_eq!(rows.len(), 2, "{change}");
        assert_eq!(
            rows[1].3, 0,
            "adoption must finish before delivery: {change}: {rows:?}"
        );
        println!(
            "change={change}\ncheckpoint={}\nold_origin_main={}\nnew_origin_main={}\nnew_attempt={:?}",
            checkpoint.trim(),
            old_remote.trim(),
            f.git(&["ls-remote", "origin", "refs/heads/main"])?.trim(),
            rows[1]
        );
    }
    Ok(())
}

#[test]
fn stopped_direct_checkpoint_can_change_to_pull_request_delivery() -> Result {
    let f = Fixture::new()?;
    let checkpoint = stopped_checkpoint(&f)?;
    let main_before = f.git(&["ls-remote", "origin", "refs/heads/main"])?;
    mock_pr_destination(&f, "origin")?;
    gh(&f, false)?;
    f.ok(&["delivery", "--mode", "pr"])?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(
        f.git(&["ls-remote", "origin", "refs/heads/main"])?,
        main_before
    );
    let branch = f.git(&["branch", "--show-current"])?;
    assert!(branch.starts_with("ktask/project-"), "{branch}");
    assert!(
        f.git(&[
            "ls-remote",
            "origin",
            &format!("refs/heads/{}", branch.trim())
        ])?
        .starts_with(checkpoint.trim())
    );
    assert!(f.scratch.path().join("pr-created").exists());
    Ok(())
}

#[test]
fn stopped_retarget_keeps_its_branch_intent_on_an_unchanged_next_run() -> Result {
    let f = Fixture::new()?;
    let checkpoint = stopped_checkpoint(&f)?;
    f.git(&["push", "origin", "HEAD^:refs/heads/alternate"])?;
    f.ok(&["delivery", "--base", "alternate"])?;
    fs::remove_file(f.scratch.path().join("push-waiting"))?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        r#"#!/bin/sh
case " $* " in *" push "*) touch "$HOME/push-waiting"; exec sleep infinity;; esac
exec /usr/bin/git "$@"
"#,
    )?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("retargeted checkpoint before push", || {
        f.marked("push-waiting")
    })?;
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    f.ok(&["stop", "1"])?;
    fs::remove_file(f.scratch.path().join("bin/git"))?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert!(
        f.git(&["ls-remote", "origin", "refs/heads/alternate"])?
            .starts_with(checkpoint.trim())
    );
    let retargeted: Vec<i64> = f
        .db()?
        .connection()
        .prepare("SELECT retargeted FROM attempt_delivery ORDER BY attempt_id")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(retargeted, vec![0, 0, 0]);
    Ok(())
}

fn remote_alternate_conflict(f: &Fixture) -> Result<String> {
    f.git(&["push", "origin", "HEAD^:refs/heads/alternate"])?;
    let main = f.git(&["ls-remote", "origin", "refs/heads/main"])?;
    let peer = f.scratch.path().join("alternate-peer");
    f.git(&[
        "clone",
        "-q",
        f.scratch.path().join("remote.git").to_str().unwrap(),
        peer.to_str().unwrap(),
    ])?;
    f.git_in(&peer, &["switch", "alternate"])?;
    fs::write(peer.join("result.txt"), "remote\n")?;
    f.git_in(&peer, &["add", "result.txt"])?;
    f.git_in(
        &peer,
        &[
            "-c",
            "user.name=Peer",
            "-c",
            "user.email=peer@example.com",
            "commit",
            "-qm",
            "alternate edit",
        ],
    )?;
    f.git_in(&peer, &["push", "origin", "alternate"])?;
    f.ok(&["delivery", "--base", "alternate"])?;
    Ok(main)
}

#[test]
fn retargeted_direct_conflict_repairs_on_the_new_branch() -> Result {
    let f = Fixture::new()?;
    let checkpoint = stopped_checkpoint(&f)?;
    let main = remote_alternate_conflict(&f)?;
    f.provider("resolve-conflict")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(f.git(&["branch", "--show-current"])?.trim(), "alternate");
    assert_eq!(
        fs::read_to_string(f.root.join("result.txt"))?,
        "remote\nverified\n"
    );
    assert_eq!(f.git(&["ls-remote", "origin", "refs/heads/main"])?, main);
    let head = f.git(&["rev-parse", "HEAD"])?;
    assert_ne!(head, checkpoint);
    assert!(
        f.git(&["ls-remote", "origin", "refs/heads/alternate"])?
            .starts_with(head.trim())
    );
    let db = f.db()?;
    for role in ["check", "review", "validation"] {
        let count: i64 = db.connection().query_row("SELECT count(*) FROM attempt_steps WHERE attempt_id=(SELECT max(id) FROM attempts) AND role=?1", [role], |r| r.get(0))?;
        assert!(count >= 2, "{role}: {count}");
    }
    // The worker resolved the conflict itself; the remediator was not needed.
    let turns = |role: &str| -> Result<i64> {
        Ok(db.connection().query_row("SELECT count(*) FROM attempt_steps WHERE attempt_id=(SELECT max(id) FROM attempts) AND role=?1", [role], |r| r.get(0))?)
    };
    assert!(turns("execution")? >= 1);
    assert_eq!(turns("remediation")?, 0);
    Ok(())
}

#[test]
fn retargeted_direct_branch_serves_the_next_queued_task_in_real_pty() -> Result {
    let f = Fixture::new()?;
    let checkpoint = stopped_checkpoint(&f)?;
    let main = f.git(&["ls-remote", "origin", "refs/heads/main"])?;
    f.git(&["push", "origin", "HEAD^:refs/heads/alternate"])?;
    f.git(&["branch", "alternate", "HEAD^"])?;
    f.ok(&["delivery", "--base", "alternate"])?;
    f.provider("sequential-pr")?;
    f.add("Second queued task uses alternate")?;
    let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 130, 36)?;
    let ready = t.screen("two queued tasks", |s| {
        s.contains(" : ○ #1 ") && s.contains("[r Run]")
    })?;
    t.send("r")?;
    let done = after_supervisor(&f, &t, "queue completed", |s| {
        crate::support::finished(s) && s.contains("No current task")
    })?;
    t.send("3")?;
    let history = t.screen("both delivered tasks", |s| {
        s.contains("total · closed tasks") && {
            s.contains("Retain verified checkpoint")
                && s.contains("Second queued task uses alternate")
        }
    })?;
    assert_eq!(f.git(&["branch", "--show-current"])?.trim(), "alternate");
    assert_eq!(f.git(&["rev-parse", "main"])?, checkpoint);
    assert_eq!(f.git(&["ls-remote", "origin", "refs/heads/main"])?, main);
    let head = f.git(&["rev-parse", "HEAD"])?;
    assert!(
        f.git(&["ls-remote", "origin", "refs/heads/alternate"])?
            .starts_with(head.trim())
    );
    assert_eq!(f.ok(&["show", "2"])?["status"], "succeeded");
    crate::support::record("retargeted queue before run", false, &ready);
    crate::support::record("retargeted queue after run", false, &done);
    crate::support::record("retargeted queue history", false, &history);
    t.send("\x03")?;
    t.finish()?;
    Ok(())
}

#[test]
fn retargeted_direct_repair_edits_survive_pause_and_resume_in_real_pty() -> Result {
    let f = Fixture::new()?;
    let checkpoint = stopped_checkpoint(&f)?;
    let main = remote_alternate_conflict(&f)?;
    f.provider("resolve-conflict-pause")?;
    let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 130, 36)?;
    t.screen("retargeted task ready", |s| s.contains("r Run"))?;
    t.send("r")?;
    t.until("the conflict repair is held after its edit", || {
        turn_held(&f, "execution", "conflict-repair-started")
    })?;
    assert_eq!(
        fs::read_to_string(f.root.join("result.txt"))?,
        "remote\nverified\n"
    );
    let running = t.screen("repair running", |s| {
        s.contains("▶ Repair") && s.contains("p Pause") && s.contains("Why: Remote rebase conflict")
    })?;
    t.send("p")?;
    let paused = t.screen("repair paused", |s| {
        s.contains("│Paused ·")
            && crate::support::paused(s)
            && s.contains("‖ Repair ")
            && s.contains("× Sync ")
    })?;
    let attempt: i64 = f
        .db()?
        .connection()
        .query_row("SELECT max(id) FROM attempts", [], |r| r.get(0))?;
    assert_eq!(
        fs::read_to_string(f.root.join("result.txt"))?,
        "remote\nverified\n"
    );
    f.provider("resolve-conflict")?;
    t.send("r")?;
    let done = after_supervisor(&f, &t, "repair completed", |s| {
        crate::support::finished(s) && s.contains("No current task")
    })?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(
        f.db()?
            .connection()
            .query_row("SELECT max(id) FROM attempts", [], |r| r.get::<_, i64>(0))?,
        attempt
    );
    assert_ne!(f.git(&["rev-parse", "HEAD"])?, checkpoint);
    assert_eq!(f.git(&["ls-remote", "origin", "refs/heads/main"])?, main);
    assert_eq!(f.git(&["branch", "--show-current"])?.trim(), "alternate");
    assert_eq!(
        fs::read_to_string(f.root.join("result.txt"))?,
        "remote\nverified\n"
    );
    assert!(
        f.git(&["ls-remote", "origin", "refs/heads/alternate"])?
            .starts_with(f.git(&["rev-parse", "HEAD"])?.trim())
    );
    let db = f.db()?;
    for role in ["check", "review", "validation"] {
        let count: i64 = db.connection().query_row(
            "SELECT count(*) FROM attempt_steps WHERE attempt_id=?1 AND role=?2",
            rusqlite::params![attempt, role],
            |r| r.get(0),
        )?;
        assert!(count >= 2, "{role}: {count}");
    }
    crate::support::record("retargeted repair running", false, &running);
    crate::support::record("retargeted repair paused", false, &paused);
    crate::support::record("retargeted repair resumed", false, &done);
    t.send("\x03")?;
    t.finish()?;
    Ok(())
}

#[test]
fn divergent_local_destination_branch_is_preserved() -> Result {
    let f = Fixture::new()?;
    let checkpoint = stopped_checkpoint(&f)?;
    f.git(&["push", "origin", "HEAD^:refs/heads/alternate"])?;
    f.git(&["branch", "alternate", "HEAD^"])?;
    f.git(&["switch", "alternate"])?;
    fs::write(f.root.join("divergent.txt"), "local branch work\n")?;
    f.git(&["add", "divergent.txt"])?;
    f.git(&["commit", "-qm", "local branch work"])?;
    let divergent = f.git(&["rev-parse", "HEAD"])?;
    f.git(&["switch", "main"])?;
    f.ok(&["delivery", "--base", "alternate"])?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "paused");
    assert_eq!(f.git(&["rev-parse", "HEAD"])?, checkpoint);
    assert_eq!(f.git(&["rev-parse", "alternate"])?, divergent);
    assert!(
        !f.git(&["ls-remote", "origin", "refs/heads/alternate"])?
            .starts_with(checkpoint.trim())
    );
    Ok(())
}

#[test]
fn interrupted_branch_adoption_reconciles_its_completed_switch() -> Result {
    let f = Fixture::new()?;
    let checkpoint = stopped_checkpoint(&f)?;
    let main = f.git(&["ls-remote", "origin", "refs/heads/main"])?;
    f.git(&["push", "origin", "HEAD^:refs/heads/alternate"])?;
    f.ok(&["delivery", "--base", "alternate"])?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        r#"#!/bin/sh
case " $* " in
 *" switch "*" -c alternate "*) /usr/bin/git "$@" || exit $?; touch "$HOME/switch-completed"; exec sleep infinity;;
esac
exec /usr/bin/git "$@"
"#,
    )?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("branch switched before acknowledgement", || {
        f.marked("switch-completed")
    })?;
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    assert_eq!(f.git(&["branch", "--show-current"])?.trim(), "alternate");
    let pending: i64 = f.db()?.connection().query_row(
        "SELECT retargeted FROM attempt_delivery ORDER BY attempt_id DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(pending, 1);
    fs::remove_file(f.scratch.path().join("bin/git"))?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(f.git(&["rev-parse", "HEAD"])?, checkpoint);
    assert_eq!(f.git(&["ls-remote", "origin", "refs/heads/main"])?, main);
    assert!(
        f.git(&["ls-remote", "origin", "refs/heads/alternate"])?
            .starts_with(checkpoint.trim())
    );
    let pending: i64 = f.db()?.connection().query_row(
        "SELECT retargeted FROM attempt_delivery ORDER BY attempt_id DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(pending, 0);
    Ok(())
}

#[test]
fn stopped_checkpoint_delivery_change_runs_from_real_pty_with_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let f = Fixture::new()?;
        let checkpoint = stopped_checkpoint(&f)?;
        let remote_before = f.git(&["ls-remote", "origin", "refs/heads/main"])?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 120, 35)?;
        t.screen("stopped current", |s| {
            s.contains("Retain verified checkpoint") && s.contains("r Run")
        })?;
        if mouse {
            t.click("9 Config")?;
            t.screen("configuration navigation", |s| s.contains("╭ Config "))?;
            t.click_action("g Git delivery")?;
        } else {
            t.send("9g")?;
        }
        t.screen("direct delivery form", |s| {
            s.contains("╭ Git delivery") && s.contains("Direct push")
        })?;
        if mouse {
            t.click("< Direct push >")?;
            t.screen("mode changed to pull request", |s| {
                s.contains("< Pull request >")
            })?;
            t.click("< Pull request >")?;
            t.screen("mode changed to local", |s| s.contains("< Local >"))?;
            t.click("Apply")?;
        } else {
            t.send("  \x13")?;
        }
        let saved = t.screen("local delivery saved", |s| {
            s.contains("Delivery: Local") && !s.contains("╭ Git delivery")
        })?;
        if mouse {
            t.click("1 Current")?;
            t.screen("current navigation", |s| s.contains("r Run"))?;
            t.click_action("r Run")?;
        } else {
            t.send("1r")?;
        }
        let done = after_supervisor(&f, &t, "local completion", |s| {
            crate::support::finished(s) && s.contains("No current task")
        })?;
        crate::support::record("RECONFIGURED DELIVERY", mouse, &done);
        assert_eq!(f.git(&["rev-parse", "HEAD"])?, checkpoint);
        assert_eq!(
            f.git(&["ls-remote", "origin", "refs/heads/main"])?,
            remote_before
        );
        crate::support::record("stopped delivery configuration after save", mouse, &saved);
        t.send("\x03")?;
        t.finish()?;
    }
    Ok(())
}
#[test]
fn preflight_fetch_retries_without_starting_another_attempt() -> Result {
    let f = Fixture::new()?;
    remote(&f)?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        r#"#!/bin/sh
case " $* " in *" fetch "*) if [ ! -f "$HOME/fetch-failed" ]; then touch "$HOME/fetch-failed"; echo transient >&2; exit 1; fi;; esac
exec /usr/bin/git "$@"
"#,
    )?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Retry preparation fetch")?;
    f.ok_past_backoffs()?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    one_attempt(&f)
}
#[test]
fn real_delivery_preflight_pause_and_resume_both_inputs() -> Result {
    for mouse in [false, true] {
        let f = Fixture::new()?;
        remote(&f)?;
        support::write_executable(
            &f.scratch.path().join("bin/git"),
            r#"#!/bin/sh
case " $* " in *" fetch "*) if [ ! -f "$HOME/release-fetch" ]; then touch "$HOME/fetch-started"; exec sleep infinity; fi;; esac
exec /usr/bin/git "$@"
"#,
        )?;
        f.ok(&["delivery", "--mode", "direct"])?;
        f.add("Pause Git preparation")?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 120, 35)?;
        t.screen("run available", |s| s.contains("r Run"))?;
        if mouse {
            t.click_action("r Run")?;
        } else {
            t.send("r")?;
        }
        // The held fetch is the last thing the run starts: what Current shows stays.
        t.until("the fetch is held", || f.marked("fetch-started"))?;
        let preparing = t.screen("preparing", |s| {
            s.contains("│Running ·") && s.contains("▶ Setup")
        })?;
        assert!(!preparing.contains("Run blocked"), "{preparing}");
        crate::support::record("DELIVERY PREPARING", mouse, &preparing);
        if mouse {
            t.click_action("p Pause")?;
        } else {
            t.send("p")?;
        }
        crate::support::record(
            "DELIVERY PAUSED",
            mouse,
            &t.screen("paused", crate::support::paused)?,
        );
        fs::write(f.scratch.path().join("release-fetch"), "")?;
        if mouse {
            t.click_action("r Resume")?;
        } else {
            t.send("r")?;
        }
        after_supervisor(&f, &t, "queue completed", |s| s.contains("No current task"))?;
        fix_attempt_times(&f)?;
        if mouse {
            t.click("3 History")?;
        } else {
            t.send("3")?;
        }
        crate::support::record(
            "DELIVERY HISTORY",
            mouse,
            &t.screen("delivery history", |s| {
                s.contains("Pause Git preparation") && s.contains(" Done ")
            })?,
        );
        one_attempt(&f)?;
        t.send("\x03")?;
        t.finish()?;
    }
    Ok(())
}
#[test]
#[ignore = "Flaky: run --background hits the detached runner startup deadline; see #691"]
fn push_clock_distinguishes_a_crash_from_an_owner_pause() -> Result {
    let f = Fixture::new()?;
    let bare = remote(&f)?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        br#"#!/bin/sh
case " $* " in
 *" push "*) if [ ! -f "$HOME/release-push" ]; then touch "$HOME/push-waiting"; exec sleep infinity; fi;;
esac
exec /usr/bin/git "$@"
"#,
    )?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Recover push timing")?;
    let ready = f.scratch.snapshot()?;
    interrupt_push(&f, false)?;
    let paused = f.scratch.snapshot()?;
    ready.restore()?;
    interrupt_push(&f, true)?;
    let killed = f.scratch.snapshot()?;
    for (cols, rows) in [(132, 30), (70, 22)] {
        for mouse in [false, true] {
            for (crashed, interrupted) in [(false, &paused), (true, &killed)] {
                interrupted.restore()?;
                assert_push_clock(&f, &bare, cols, rows, mouse, crashed)?;
            }
        }
    }
    Ok(())
}

/// Holds a run at its push, then ends its supervisor by a crash or by the owner's pause.
fn interrupt_push(f: &Fixture, crashed: bool) -> Result {
    f.ok(&["run", "--background"])?;
    support::eventually("push held", || f.marked("push-waiting"))?;
    if crashed {
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(f.supervisor_pid()?),
            nix::sys::signal::Signal::SIGKILL,
        )?;
    } else {
        f.ok(&["pause"])?;
    }
    f.guardian_finished()?;
    f.supervisor_stopped()?;
    if crashed {
        age_attempt_timestamps(f)?;
    }
    Ok(())
}

fn assert_push_clock(
    f: &Fixture,
    bare: &Path,
    cols: u16,
    rows: u16,
    mouse: bool,
    crashed: bool,
) -> Result {
    let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
    t.observe("push paused", |s| {
        crate::support::paused(s) && s.contains(" : ‖ #1 ") && s.contains("‖ Push")
    })?;
    let time = if crashed {
        "time unknown".into()
    } else {
        let elapsed = f.db()?.connection().query_row(
            "SELECT paused.occurred_at_ms - push.occurred_at_ms FROM events paused
             JOIN events push ON push.attempt_id=paused.attempt_id
             WHERE paused.kind='attempt.paused' AND push.kind='workflow.publish'",
            [],
            |r| r.get(0),
        )?;
        ktask_rs_mk3::application::limits::elapsed(elapsed)
    };
    let interrupted_push = format!("× Push · interrupted · {time}");
    press(&mut t, mouse, "g Path", "g")?;
    let paused = t.screen("interrupted push duration", |s| {
        s.contains(&interrupted_push)
    })?;
    support::record(
        if crashed {
            "PUSH INTERRUPTED BY CRASH"
        } else {
            "PUSH PAUSED BY OWNER"
        },
        mouse,
        &paused,
    );
    press(&mut t, mouse, "Close", "\x1b")?;
    t.observe("path closed", |s| !s.contains("Attempt workflow"))?;
    fs::write(f.scratch.path().join("release-push"), "")?;
    press(&mut t, mouse, "r Resume", "r")?;
    t.observe("push completed", |s| s.contains("Queue complete."))?;
    f.supervisor_stopped()?;
    assert_eq!(
        remote_ref(bare, "refs/heads/main")?,
        Some(f.git(&["rev-parse", "HEAD"])?.trim().into())
    );
    one_attempt(f)?;

    if crashed {
        fix_attempt_times(f)?;
        press(&mut t, mouse, "3 History", "3")?;
        t.observe("delivered task in history", |s| {
            shows_view(s, "History") && s.contains("Recover push timing")
        })?;
        press(&mut t, mouse, "g Path", "g")?;
        let resumed = t.screen("crash and completed push remain separate", |s| {
            s.contains(&interrupted_push) && s.contains("✓ Push · passed")
        })?;
        support::record("PUSH RESUMED AFTER CRASH", mouse, &resumed);
        press(&mut t, mouse, "Close", "\x1b")?;
        t.observe("history path closed", |s| !s.contains("Attempt workflow"))?;
    }
    t.send("q")?;
    t.finish()?;
    f.no_scratch()?;
    Ok(())
}

fn gh(f: &Fixture, lose_creation_ack: bool) -> Result {
    support::write_executable(
        &f.scratch.path().join("bin/gh"),
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/gh-calls"
case "$*" in
 repo\ view*) printf '{{"nameWithOwner":"owner/repo","url":"https://github.com/Owner/Repo"}}\n';;
 pr\ list*) if [ -f "$HOME/pr-created" ]; then printf '[{{"url":"https://github.com/Owner/Repo/pull/1","headRefOid":"%s"}}]\n' "$(git rev-parse HEAD)"; else printf '[]\n'; fi;;
 pr\ create*) touch "$HOME/pr-created"; if [ '{lose_creation_ack}' = true ]; then echo 'response lost' >&2; exit 1; fi; printf 'https://github.com/Owner/Repo/pull/1\n';;
 pr\ edit*) :;;
 *) exit 9;;
esac
"#
        ),
    )?;
    Ok(())
}
fn pr_fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    remote(&f)?;
    mock_pr_destination(&f, "origin")?;
    gh(&f, false)?;
    f.provider("sequential-pr")?;
    f.ok(&["delivery", "--mode", "pr"])?;
    Ok(f)
}
#[test]
fn pr_creation_ack_loss_is_reconciled_without_duplicate_and_url_is_visible() -> Result {
    let f = pr_fixture()?;
    gh(&f, true)?;
    f.add("Publish useful PR description")?;
    f.ok_past_backoffs()?;
    let calls = fs::read_to_string(f.scratch.path().join("gh-calls"))?;
    assert_eq!(calls.matches("pr create").count(), 1, "{calls}");
    assert!(calls.contains("--repo github.com/owner/repo"), "{calls}");
    assert!(calls.contains("Publish useful PR description"), "{calls}");
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded");
    assert!(
        task.to_string()
            .contains("https://github.com/Owner/Repo/pull/1")
    );
    one_attempt(&f)?;
    let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 140, 36)?;
    t.screen("no current", |s| s.contains("No current task"))?;
    t.send("3")?;
    t.screen("history", |s| s.contains("Publish useful PR description"))?;
    t.send("\r")?;
    crate::support::record(
        "PULL REQUEST HISTORY",
        false,
        &t.screen("PR URL", |s| s.contains("github.com/Owner/Repo/pull/1"))?,
    );
    t.send("\x1b\x03")?;
    t.finish()?;
    Ok(())
}
fn peer_commit(f: &Fixture, branch: &str, filename: &str) -> Result {
    let peer = f.scratch.path().join("peer");
    if !peer.exists() {
        f.git(&[
            "clone",
            "-q",
            f.scratch.path().join("remote.git").to_str().unwrap(),
            peer.to_str().unwrap(),
        ])?;
    }
    f.git_in(&peer, &["switch", branch])?;
    fs::write(peer.join(filename), "remote edit\n")?;
    f.git_in(&peer, &["add", filename])?;
    f.git_in(
        &peer,
        &[
            "-c",
            "user.name=Peer",
            "-c",
            "user.email=peer@example.com",
            "commit",
            "-qm",
            "peer",
        ],
    )?;
    f.git_in(&peer, &["push", "origin", branch])?;
    Ok(())
}
#[test]
fn history_credits_a_direct_push_that_landed_before_acknowledgement() -> Result {
    let f = Fixture::new()?;
    let bare = remote(&f)?;
    let base = f.git_in(&bare, &["rev-parse", "main"])?.trim().to_owned();
    f.ok(&["delivery", "--mode", "direct"])?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        r#"#!/bin/sh
case " $* " in
 *" push "*) if [ ! -f "$HOME/push-done" ]; then
   /usr/bin/git "$@" || exit $?
   touch "$HOME/push-done"
   exec sleep infinity
 fi;;
esac
exec /usr/bin/git "$@"
"#,
    )?;
    f.add("Keep credit for the delivered commit")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("direct push landed before acknowledgement", || {
        f.marked("push-done")
    })?;
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    assert_eq!(f.ok(&["show", "1"])?["status"], "paused");
    let head = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    assert_ne!(head, base);
    assert_eq!(f.git_in(&bare, &["rev-parse", "main"])?.trim(), head);
    let receipt = || -> Result<(String, Option<String>, Option<String>)> {
        Ok(f.db()?.connection().query_row(
            "SELECT fetched_base,pending_head,pushed_head FROM attempt_delivery",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    };
    assert_eq!(receipt()?, (base.clone(), Some(head.clone()), None));

    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    one_attempt(&f)?;
    fix_attempt_times(&f)?;
    let commit = format!("Commit: {head}");
    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            let mut t = open_delivery_history(&f, cols, rows, mouse)?;
            let details = t.screen("reconciled direct push receipt", |s| {
                s.contains("Task details / attempts") && s.contains("Push confirmed")
            })?;
            assert!(
                details.contains(&commit) && !details.contains("No new commit"),
                "{details}"
            );
            support::record("RECONCILED DIRECT PUSH", mouse, &details);
            press(&mut t, mouse, "Close", "\x1b")?;
            t.screen("details closed", |s| !s.contains("Task details / attempts"))?;
            t.send("q")?;
            t.finish()?;
        }
    }
    assert_eq!(receipt()?, (base, None, Some(head)));
    Ok(())
}

#[test]
fn history_credits_a_direct_push_after_a_crash_and_remote_advance() -> Result {
    let f = Fixture::new()?;
    let bare = remote(&f)?;
    f.git(&["remote", "set-url", "origin", "../remote.git"])?;
    f.ok(&["delivery", "--mode", "direct"])?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        br#"#!/bin/sh
case " $* " in
 *" push "*) /usr/bin/git "$@" || exit $?; touch "$HOME/push-done"; exec sleep infinity;;
esac
exec /usr/bin/git "$@"
"#,
    )?;
    f.add("Recover direct push receipt")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("direct push landed before acknowledgement", || {
        f.marked("push-done")
    })?;
    runner.0.kill()?;
    assert!(!runner.0.wait()?.success());
    f.guardian_finished()?;
    f.supervisor_stopped()?;
    age_attempt_timestamps(&f)?;

    let pushed = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
    assert_eq!(remote_ref(&bare, "refs/heads/main")?, Some(pushed.clone()));
    let receipt = || -> Result<(Option<String>, Option<String>)> {
        Ok(f.db()?.connection().query_row(
            "SELECT pending_head,pushed_head FROM attempt_delivery",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    };
    assert_eq!(receipt()?, (Some(pushed.clone()), None));

    peer_commit(&f, "main", "remote.txt")?;
    let advanced = f.git_in(&bare, &["rev-parse", "main"])?.trim().to_owned();
    assert_ne!(advanced, pushed);
    assert_eq!(f.git_in(&bare, &["rev-parse", "main^"])?.trim(), pushed);

    let interrupted = f.scratch.snapshot()?;
    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            interrupted.restore()?;
            resume_advanced_push(&f, cols, rows, mouse, &pushed, &advanced)?;
            assert_eq!(receipt()?, (None, Some(pushed.clone())));
            assert_eq!(
                remote_ref(&bare, "refs/heads/main")?,
                Some(advanced.clone())
            );
            one_attempt(&f)?;
            f.no_scratch()?;
        }
    }
    Ok(())
}

fn resume_advanced_push(
    f: &Fixture,
    cols: u16,
    rows: u16,
    mouse: bool,
    pushed: &str,
    advanced: &str,
) -> Result {
    let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
    t.screen("interrupted push can resume", |s| s.contains("r Resume"))?;
    press(&mut t, mouse, "r Resume", "r")?;
    after_supervisor(f, &t, "rebased task finished", |s| {
        s.contains("Queue complete.")
    })?;
    fix_attempt_times(f)?;
    press(&mut t, mouse, "3 History", "3")?;
    t.screen("finished task in history", |s| {
        shows_view(s, "History") && s.contains(" Done ")
    })?;
    press(&mut t, mouse, "Enter Details", "\r")?;
    let verified = format!("Verified revision: {advanced}");
    let details = t.screen("verified remote revision in History", |s| {
        s.contains(&verified)
    })?;
    let confirmed = format!("Push confirmed for {pushed}");
    assert!(details.contains(&confirmed), "{details}");
    support::record("DIRECT PUSH BEFORE REMOTE ADVANCE", mouse, &details);
    press(&mut t, mouse, "Close", "\x1b")?;
    t.screen("details closed", |s| !s.contains("Task details / attempts"))?;
    t.send("q")?;
    t.finish()?;
    f.supervisor_stopped()
}

#[test]
fn successful_pr_push_interrupted_before_ack_reconciles_before_new_remote_base() -> Result {
    let f = pr_fixture()?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        r#"#!/bin/sh
case " $* " in
 *" remote get-url "*) printf 'https://github.com/owner/repo.git\n'; exit 0;;
 *" push "*) if [ ! -f "$HOME/push-done" ]; then /usr/bin/git "$@" || exit $?; touch "$HOME/push-done"; exec sleep infinity; fi;;
esac
exec /usr/bin/git "$@"
"#,
    )?;
    f.add("Reconcile pushed checkpoint")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("push completed before ack", || f.marked("push-done"))?;
    f.ok(&["pause"])?;
    assert!(runner.0.wait()?.success());
    assert_eq!(f.ok(&["show", "1"])?["status"], "paused");
    for (cols, rows) in [(70, 22), (120, 35)] {
        for mouse in [false, true] {
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            let screen = t.screen("paused push still shows its PR workflow", |s| {
                support::paused(s)
                    && s.contains("│Paused")
                    && s.contains("‖ Push")
                    && s.contains("○ PR")
            })?;
            support::record("PAUSED PR PUSH", mouse, &screen);
            press(&mut t, mouse, "g Path", "g")?;
            let path = t.screen("recorded commit kept across interruption", |s| {
                s.contains("Attempt workflow")
                    && s.contains("✓ Commit · passed")
                    && s.contains("Current · Push · waiting")
            })?;
            support::record("PAUSED PR PATH", mouse, &path);
            t.send("\x1b")?;
            t.screen("path closed", |s| !s.contains("Attempt workflow"))?;
            t.send("q")?;
            t.finish()?;
        }
    }
    peer_commit(&f, "main", "remote.txt")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert!(f.root.join("remote.txt").exists());
    one_attempt(&f)?;
    fix_attempt_times(&f)?;
    for (cols, rows) in [(70, 22), (120, 35)] {
        for mouse in [false, true] {
            let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, cols, rows)?;
            t.screen("no more current work", |s| s.contains("Queue complete"))?;
            press(&mut t, mouse, "3 History", "3")?;
            t.screen("delivered task", |s| {
                shows_view(s, "History") && s.contains("Reconcile pushed")
            })?;
            press(&mut t, mouse, "g Path", "g")?;
            let complete = |s: &str| s.contains("✓ Push · passed") && s.contains("✓ PR · passed");
            let path = t.screen("delivery path", |s| s.contains("Attempt workflow"))?;
            let path = if complete(&path) {
                path
            } else {
                if mouse {
                    t.wheel(true, 35, 10)?;
                    t.wheel(true, 35, 10)?;
                    t.wheel(true, 35, 10)?;
                    t.wheel(true, 35, 10)?;
                } else {
                    t.send("\x1b[4~")?;
                }
                // Both lines are in view before the last wheel step reaches the end.
                t.screen("completed push and pull request", |s| {
                    complete(s) && support::scrolled_to_end(s)
                })?
            };
            support::record("FINISHED PR PATH", mouse, &path);
            t.send("\x1b")?;
            t.screen("path closed", |s| !s.contains("Attempt workflow"))?;
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}
#[test]
fn external_pr_branch_tip_is_never_overwritten() -> Result {
    let f = pr_fixture()?;
    f.add("First verified task")?;
    f.ok(&["run"])?;
    let branch = f.git(&["branch", "--show-current"])?;
    peer_commit(&f, branch.trim(), "external.txt")?;
    let external = f.git_in(&f.scratch.path().join("peer"), &["rev-parse", "HEAD"])?;
    f.add("Must retain foreign PR tip")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "2"])?["status"], "paused");
    let actual = f.git(&[
        "ls-remote",
        "origin",
        &format!("refs/heads/{}", branch.trim()),
    ])?;
    assert!(actual.starts_with(external.trim()));
    Ok(())
}
#[test]
fn merged_deleted_pr_branch_is_safely_recreated_for_later_work() -> Result {
    let f = pr_fixture()?;
    f.add("First PR")?;
    f.ok(&["run"])?;
    let branch = f.git(&["branch", "--show-current"])?;
    f.git(&["push", "origin", "HEAD:refs/heads/main"])?;
    f.git(&["push", "origin", "--delete", branch.trim()])?;
    fs::remove_file(f.scratch.path().join("pr-created"))?;
    f.add("Changes after merged PR")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "2"])?["status"], "succeeded");
    let calls = fs::read_to_string(f.scratch.path().join("gh-calls"))?;
    assert_eq!(calls.matches("pr create").count(), 2, "{calls}");
    Ok(())
}
#[test]
fn delivery_config_rejects_invalid_refs_stale_edits_and_live_changes() -> Result {
    let f = Fixture::new()?;
    let initial = f.ok(&["delivery"])?;
    for name in [".hidden", "foo/.hidden", "foo.lock/bar", "foo..bar"] {
        let out = f
            .process()
            .args(["--json", "delivery", "--base", name])
            .output()?;
        assert!(!out.status.success(), "{name}");
        assert_eq!(f.ok(&["delivery"])?, initial);
    }
    let version = initial["delivery"]["version"].to_string();
    let changed = f.ok(&["delivery", "--base", "trunk", "--if-version", &version])?;
    let out = f
        .process()
        .args(["--json", "delivery", "--base", "main", "--if-version", "0"])
        .output()?;
    assert!(!out.status.success());
    assert_eq!(f.ok(&["delivery"])?, changed);
    // The Implement turn is held, so the attempt is live until Pause stops it.
    f.hold("execution")?;
    f.add("Lock configuration")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    f.held("execution")?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "running");
    let out = f
        .process()
        .args(["--json", "delivery", "--mode", "direct"])
        .output()?;
    assert!(!out.status.success());
    f.ok(&["pause"])?;
    runner.0.wait()?;
    Ok(())
}
fn advance_during_check(f: &Fixture, conflict: bool) -> Result {
    advance_then(f, conflict, "")
}
/// The remote advances during the first check, which passes; `later` decides every check
/// after it.
fn advance_then(f: &Fixture, conflict: bool, later: &str) -> Result {
    let file = if conflict { "result.txt" } else { "remote.txt" };
    f.ok(&[
        "check-set",
        "build",
        "--command",
        &format!(
            r#"test -f result.txt || exit 1
if [ ! -f "$HOME/remote-advanced" ]; then
 git clone -q "$HOME/remote.git" "$TMPDIR/peer" || exit 2
 git -C "$TMPDIR/peer" switch -q main || exit 3
 printf 'remote\n' > "$TMPDIR/peer/{file}"
 git -C "$TMPDIR/peer" add {file}
 git -C "$TMPDIR/peer" -c user.name=Peer -c user.email=peer@example.com commit -qm peer
 git -C "$TMPDIR/peer" push -q origin main || exit 4
 touch "$HOME/remote-advanced"
 exit 0
fi
{later}"#
        ),
    ])?;
    Ok(())
}
#[test]
fn completed_rebase_interrupted_before_state_save_regenerates_proof() -> Result {
    let f = Fixture::new()?;
    // The second Run recovers the crash here; the observer would race it for the leases.
    remote(&f)?;
    advance_during_check(&f, false)?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        r#"#!/bin/sh
case " $* " in *" rebase "*) if [ ! -f "$HOME/rebase-done" ]; then /usr/bin/git "$@" || exit $?; touch "$HOME/rebase-done"; exec sleep infinity; fi;; esac
exec /usr/bin/git "$@"
"#,
    )?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Reconcile completed rebase")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("rebase completed before save", || f.marked("rebase-done"))?;
    // A real supervisor crash, followed by guardian lifeline cleanup. Run settles the
    // orphaned attempt to Paused and resumes it.
    runner.0.kill()?;
    runner.0.wait()?;
    f.guardian_finished()?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "running");
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    let calls = fs::read_to_string(f.scratch.path().join("provider-invocations"))?;
    assert!(calls.matches("review").count() >= 2, "{calls}");
    assert!(calls.matches("validation").count() >= 2, "{calls}");
    one_attempt(&f)
}
#[test]
fn remediator_revise_and_insert_transfer_integration_ownership() -> Result {
    for mode in ["judge-revise", "judge-insert"] {
        let f = Fixture::new()?;
        remote(&f)?;
        // The worker resolves the conflict, but the merged work fails a check the worker reports
        // it did not cause, so the remediator replans while the integration is still open.
        advance_then(
            &f,
            true,
            r#"[ -f "$HOME/merged-red" ] || { touch "$HOME/merged-red" "$HOME/worker-not-caused"; exit 1; }"#,
        )?;
        f.provider(mode)?;
        let path = f.scratch.path().join("bin/codex");
        let script = fs::read_to_string(&path)?.replace(
            "else printf 'verified\\n' > result.txt; fi\nelif",
            "else printf 'remote\\nverified\\n' > result.txt; fi\nelif",
        );
        support::write_executable(&path, script)?;
        f.ok(&["delivery", "--mode", "direct"])?;
        f.add("Preserve conflict through remediator replan")?;
        f.ok(&["run"])?;
        assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded", "{mode}");
        assert_eq!(
            fs::read_to_string(f.root.join("result.txt"))?,
            "remote\nverified\n"
        );
        let db = f.db()?;
        let handed: i64 = db.connection().query_row(
            "SELECT count(*) FROM attempt_delivery WHERE handoff_claimed_by IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(handed, 1, "{mode}");
        let rounds: i64 = db.connection().query_row(
            "SELECT min(repair_round) FROM attempt_progress WHERE attempt_id>1",
            [],
            |r| r.get(0),
        )?;
        assert!(rounds >= 1, "{mode}");
    }
    Ok(())
}
#[test]
fn delivery_deadline_can_be_raised_and_retry_retains_intent() -> Result {
    let f = Fixture::new()?;
    remote(&f)?;
    support::write_executable(
        &f.scratch.path().join("bin/git"),
        r#"#!/bin/sh
case " $* " in *" fetch "*) if [ ! -f "$HOME/fetch-released" ]; then touch "$HOME/fetch-held"; exec sleep infinity; fi;; esac
exec /usr/bin/git "$@"
"#,
    )?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Adjust delivery deadline")?;
    f.ok(&["edit", "1", "--timeout-ms", "500"])?;
    // The task's time runs out on the attempt's clock while its fetch is held.
    f.set_clock(1, 0)?;
    let run = Running(f.clocked_run().spawn()?);
    support::eventually("the fetch is held", || f.marked("fetch-held"))?;
    f.set_clock(1, 500)?;
    let (code, said) = ended(run)?;
    assert_eq!(code, Some(4), "{said}");
    assert_eq!(f.ok(&["show", "1"])?["status"], "failed");
    fs::write(f.scratch.path().join("fetch-released"), "")?;
    f.ok(&["edit", "1", "--timeout-ms", "30000"])?;
    // None of the raised limit passes on the retry's clock, however long the run takes.
    f.set_clock(2, 0)?;
    let (code, said) = ended(Running(f.clocked_run().spawn()?))?;
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    Ok(())
}
#[test]
fn changed_delivery_policy_never_publishes_a_failed_local_tasks_unreviewed_baseline() -> Result {
    use ktask_rs_mk3::application::{
        Service, VersionedTask,
        progress::{Phase, Progress},
    };
    for (mode, branch) in [("direct", "feature"), ("direct", "main"), ("pr", "feature")] {
        let f = Fixture::new()?;
        remote(&f)?;
        let remote_base = f.git(&["rev-parse", "HEAD"])?;
        if branch == "feature" {
            f.git(&["switch", "-c", "feature"])?;
        }
        fs::write(
            f.root.join("unreviewed.txt"),
            "unrelated unpublished baseline\n",
        )?;
        f.git(&["add", "unreviewed.txt"])?;
        f.git(&[
            "-c",
            "user.name=User",
            "-c",
            "user.email=user@example.com",
            "commit",
            "-qm",
            "unreviewed baseline",
        ])?;
        let baseline = f.git(&["rev-parse", "HEAD"])?;
        f.add("Retain failed local implementation")?;
        let mut service = Service::open(f.db()?, &f.root, None)?;
        let task = service.current_task()?.unwrap();
        let run = service.begin_run(
            VersionedTask {
                id: task.id,
                version: task.version,
            },
            "fixture-local-failure",
            baseline.trim(),
            false,
        )?;
        service.ensure_attempt_delivery(&run, &Default::default(), None, "")?;
        service.save_progress(
            &run,
            &Progress {
                round: 0,
                phase: Phase::Implement,
                context: "Retained local task".into(),
                evidence: String::new(),
                verified_tree: String::new(),
                why: String::new(),
            },
        )?;
        fs::write(f.root.join("result.txt"), "useful retained edit\n")?;
        service.finish_run(
            &run,
            "failed",
            Some("agent"),
            "Fixture local executor failed",
            None,
        )?;
        drop(service);
        if mode == "pr" {
            mock_pr_destination(&f, "origin")?;
            gh(&f, false)?;
        }
        f.ok(&["delivery", "--mode", mode])?;
        f.ok(&["run"])?;
        assert_eq!(f.ok(&["show", "1"])?["status"], "paused", "{mode}/{branch}");
        assert_eq!(f.git(&["rev-parse", "HEAD"])?, baseline);
        assert_eq!(
            fs::read_to_string(f.root.join("result.txt"))?,
            "useful retained edit\n"
        );
        assert!(
            f.git(&["ls-remote", "origin", "refs/heads/main"])?
                .starts_with(remote_base.trim())
        );
        assert_eq!(
            fs::read_to_string(f.scratch.path().join("provider-invocations"))?,
            "remediation\n"
        );
    }
    Ok(())
}
#[test]
fn repeated_remote_churn_has_a_durable_bound_and_explicit_restart() -> Result {
    let f = Fixture::new()?;
    remote(&f)?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.ok(&[
        "check-set",
        "build",
        "--command",
        r#"test -f result.txt || exit 1
if [ ! -f "$HOME/remote-settled" ]; then
 git clone -q "$HOME/remote.git" "$TMPDIR/peer" || exit 2
 git -C "$TMPDIR/peer" switch -q main || exit 3
 printf 'remote advancement\n' >> "$TMPDIR/peer/remote.txt"
 git -C "$TMPDIR/peer" add remote.txt
 git -C "$TMPDIR/peer" -c user.name=Peer -c user.email=peer@example.com commit -qm peer
 git -C "$TMPDIR/peer" push -q origin main || exit 4
fi"#,
    ])?;
    f.add("Bound remote synchronization")?;
    f.ok(&["run"])?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "paused");
    assert!(task.to_string().contains("six synchronization cycles"));
    let cycles: i64 = f.db()?.connection().query_row(
        "SELECT sync_cycles FROM attempt_delivery WHERE attempt_id=1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(cycles, 6);
    one_attempt(&f)?;
    let head = f.git(&["rev-parse", "HEAD"])?;
    let calls = fs::read_to_string(f.scratch.path().join("provider-invocations"))?;
    assert_eq!(calls.matches("review").count(), 7, "{calls}");
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "paused");
    assert_eq!(f.git(&["rev-parse", "HEAD"])?, head);
    assert_eq!(
        fs::read_to_string(f.scratch.path().join("provider-invocations"))?,
        format!("{calls}remediation\n")
    );
    let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 130, 36)?;
    crate::support::record(
        "BOUNDED REMOTE SYNC",
        false,
        &t.screen("retained synchronization", |s| {
            crate::support::paused(s)
                && s.contains(" : ‖ #1 ")
                && s.contains("six synchronization cycles")
        })?,
    );
    t.send("\x03")?;
    t.finish()?;
    fs::write(f.scratch.path().join("remote-settled"), "")?;
    f.ok(&[
        "stop",
        "1",
        "--reason",
        "Remote settled; explicitly restart bounded sync",
    ])?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    let counts: Vec<i64> = f
        .db()?
        .connection()
        .prepare("SELECT sync_cycles FROM attempt_delivery ORDER BY attempt_id")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(counts, vec![6, 1]);
    Ok(())
}
/// Commits whose pre-commit hook changes and stages content. `stamp` appends to stamp.txt
/// on every run; `break` replaces the result with content the check rejects, once.
fn mutating_hook(f: &Fixture, change: &str) -> Result {
    let hooks = f.scratch.path().join("hooks");
    fs::create_dir_all(&hooks)?;
    let body = match change {
        "stamp" => "printf 'stamp\\n' >> stamp.txt\ngit add stamp.txt",
        _ => {
            "[ -f \"$HOME/hook-broke\" ] && exit 0\ntouch \"$HOME/hook-broke\"\nprintf 'broken\\n' > result.txt\ngit add result.txt"
        }
    };
    support::write_executable(
        &hooks.join("pre-commit"),
        format!("#!/bin/sh\nset -e\nprintf 'run\\n' >> \"$HOME/hook-runs\"\n{body}\n"),
    )?;
    f.git(&["config", "core.hooksPath", hooks.to_str().unwrap()])?;
    Ok(())
}
fn step_states(f: &Fixture, role: &str) -> Result<Vec<String>> {
    Ok(f.db()?
        .connection()
        .prepare("SELECT state FROM attempt_steps WHERE role=?1 ORDER BY id")?
        .query_map([role], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn recheck_sources(f: &Fixture) -> Result<Vec<String>> {
    Ok(f.db()?
        .connection()
        .prepare("SELECT workflow_key FROM events WHERE kind='workflow.recheck' ORDER BY id")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?)
}

#[test]
fn content_changed_by_commit_hooks_is_verified_before_any_delivery() -> Result {
    // Hooks run at the checkpoint, before the delivery modes part: one case verifies a
    // harmless change, and each remote mode proves that broken output is never published.
    for (mode, change) in [("local", "stamp"), ("direct", "break"), ("pr", "break")] {
        let f = Fixture::new()?;
        let base = f.git(&["rev-parse", "HEAD"])?.trim().to_owned();
        let bare = if mode == "local" {
            None
        } else {
            Some(remote(&f)?)
        };
        if mode == "pr" {
            mock_pr_destination(&f, "origin")?;
            gh(&f, false)?;
        }
        f.ok(&["delivery", "--mode", mode])?;
        f.ok(&[
            "check-set",
            "build",
            "--command",
            "test \"$(cat result.txt)\" = verified",
        ])?;
        mutating_hook(&f, change)?;
        f.add("Verify what commit hooks committed")?;
        f.ok(&["run"])?;
        let case = format!("{mode}/{change}");
        let task = f.ok(&["show", "1"])?;
        assert_eq!(task["status"], "succeeded", "{case}: {task}");
        assert!(
            task.to_string().contains("Commit hooks changed checkpoint"),
            "{case}: {task}"
        );
        one_attempt(&f)?;
        assert_eq!(recheck_sources(&f)?, ["commit"], "{case}");
        let checks = step_states(&f, "check")?;
        let reviews = step_states(&f, "review")?;
        let validations = step_states(&f, "validation")?;
        let runs = fs::read_to_string(f.scratch.path().join("hook-runs"))?;
        if change == "stamp" {
            // The hook's output is verified once; that proof needs no second commit.
            assert_eq!(checks, ["succeeded", "succeeded"], "{case}");
            assert_eq!(reviews, ["succeeded", "succeeded"], "{case}");
            assert_eq!(validations, ["succeeded", "succeeded"], "{case}");
            assert_eq!(runs.lines().count(), 1, "{case}");
            assert_eq!(f.git(&["show", "HEAD:stamp.txt"])?, "stamp\n", "{case}");
        } else {
            // The failing check sends the hook's output to repair; the repaired tree is
            // verified again and amended into the checkpoint before delivery.
            assert_eq!(checks, ["succeeded", "failed", "succeeded"], "{case}");
            assert_eq!(reviews.len(), 2, "{case}: {reviews:?}");
            assert_eq!(validations.len(), 2, "{case}: {validations:?}");
            assert_eq!(runs.lines().count(), 2, "{case}");
        }
        assert_eq!(f.git(&["show", "HEAD:result.txt"])?, "verified\n", "{case}");
        assert_eq!(f.git(&["rev-parse", "HEAD^"])?.trim(), base, "{case}");
        assert!(f.git(&["status", "--porcelain"])?.is_empty(), "{case}");
        if let Some(bare) = bare {
            let refs = Command::new("git")
                .arg("-C")
                .arg(&bare)
                .args(["for-each-ref", "--format=%(objectname) %(refname)"])
                .output()?;
            let refs = String::from_utf8(refs.stdout)?;
            let head = f.git(&["rev-parse", "HEAD"])?;
            let published = if mode == "direct" {
                format!("{} refs/heads/main", head.trim())
            } else {
                format!("{} refs/heads/", head.trim())
            };
            assert!(refs.contains(&published), "{case}: {refs}");
            // Unverified hook output never reached the remote.
            let broken = f.scratch.path().join("broken.txt");
            fs::write(&broken, "broken\n")?;
            let blob = f.git(&["hash-object", broken.to_str().unwrap()])?;
            let present = Command::new("git")
                .arg("-C")
                .arg(&bare)
                .args(["cat-file", "-e", blob.trim()])
                .status()?;
            assert!(
                !present.success(),
                "{case}: unverified content was published"
            );
        }
        println!(
            "case={case}\nchecks={checks:?}\nreviews={reviews:?}\nvalidations={validations:?}\nhook_runs={}\nhead={}\nlog:\n{}",
            runs.lines().count(),
            f.git(&["rev-parse", "HEAD"])?.trim(),
            f.git(&["log", "--format=%H %s", "-3"])?
        );
    }
    Ok(())
}
#[test]
fn hook_changed_checkpoint_interrupted_before_it_is_recorded_is_verified_on_resume() -> Result {
    let f = Fixture::new()?;
    // The second Run recovers the crash here; the observer would race it for the leases.
    mutating_hook(&f, "stamp")?;
    // The checkpoint commit runs outside any guardian, so nothing stops its hook after the
    // crash. The hook names the `git commit` that waits for it and holds it until the test
    // lets it go.
    support::write_executable(
        &f.scratch.path().join("hooks/post-commit"),
        "#!/bin/sh\n[ -f \"$HOME/committed\" ] && exit 0\nprintf '%s' \"$PPID\" > \"$HOME/committing\"\nmv \"$HOME/committing\" \"$HOME/committed\"\nuntil [ -f \"$HOME/commit-released\" ]; do sleep 0.05; done\n",
    )?;
    f.add("Recover a hook-changed checkpoint")?;
    let mut runner = Running(f.process().args(["run"]).spawn()?);
    support::eventually("hook-changed commit before it is recorded", || {
        f.marked("committed")
    })?;
    let committed = f.git(&["rev-parse", "HEAD"])?;
    let stage: String =
        f.db()?
            .connection()
            .query_row("SELECT stage FROM attempt_delivery", [], |r| r.get(0))?;
    assert_eq!(stage, "checkpointing");
    runner.0.kill()?;
    runner.0.wait()?;
    f.guardian_finished()?;
    // The interrupted commit ends before the next run starts.
    let commit: i32 = fs::read_to_string(f.scratch.path().join("committed"))?.parse()?;
    fs::write(f.scratch.path().join("commit-released"), "")?;
    support::eventually("the interrupted commit has exited", || {
        Ok(support::exited(commit).then_some(()))
    })?;
    f.ok(&["run"])?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert!(
        task.to_string().contains("Commit hooks changed checkpoint")
            && task.to_string().contains("before it was recorded"),
        "{task}"
    );
    one_attempt(&f)?;
    assert_eq!(recheck_sources(&f)?, ["commit"]);
    fix_attempt_times(&f)?;
    assert_eq!(f.git(&["rev-parse", "HEAD"])?, committed);
    assert_eq!(step_states(&f, "check")?, ["succeeded", "succeeded"]);
    assert_eq!(
        fs::read_to_string(f.scratch.path().join("hook-runs"))?
            .lines()
            .count(),
        1
    );
    for mouse in [false, true] {
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 140, 40)?;
        t.screen("completed queue", |s| s.contains("3 History"))?;
        if mouse {
            t.click("3 History")?;
        } else {
            t.send("3")?;
        }
        t.screen("history", |s| {
            s.contains("Recover a hook-changed checkpoint")
        })?;
        if mouse {
            t.click_action("Enter Details")?;
        } else {
            t.send("\r")?;
        }
        t.screen("delivery details", |s| {
            s.contains("Outcome: Verified AI success")
        })?;
        press(&mut t, mouse, "Output", "o")?;
        let details = t.screen("reverification in details", |s| {
            s.contains("Task details / attempts")
                && s.contains("Commit hooks changed checkpoint")
                && s.contains("paths: A stamp.txt")
        })?;
        crate::support::record("HOOK REVERIFICATION DETAILS", mouse, &details);
        t.send("\x1b\x03")?;
        t.finish()?;
    }
    Ok(())
}

/// A repository pre-push hook that rejects until `$HOME/hook-open` exists, logging each run.
fn rejecting_pre_push_hook(f: &Fixture) -> Result {
    let hooks = f.scratch.path().join("hooks");
    fs::create_dir_all(&hooks)?;
    support::write_executable(
        &hooks.join("pre-push"),
        "#!/bin/sh\nprintf 'run\\n' >> \"$HOME/pre-push-runs\"\n[ -f \"$HOME/hook-open\" ] && exit 0\necho 'policy: push forbidden by hook' >&2\nexit 1\n",
    )?;
    f.git(&["config", "core.hooksPath", hooks.to_str().unwrap()])?;
    Ok(())
}

fn remote_ref(bare: &Path, reference: &str) -> Result<Option<String>> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(bare)
        .args(["rev-parse", "--verify", "-q", reference])
        .output()?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
}

fn assert_hook_rejection_then_retry(f: &Fixture, bare: &Path, reference: &str) -> Result {
    let before = remote_ref(bare, reference)?;
    f.ok_past_backoffs()?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "paused", "{task}");
    assert!(
        task.to_string().contains("push forbidden by hook"),
        "{task}"
    );
    assert!(
        fs::read_to_string(f.scratch.path().join("pre-push-runs"))?.contains("run"),
        "pre-push hook never ran"
    );
    assert_eq!(remote_ref(bare, reference)?, before, "remote changed");
    assert!(
        task.to_string()
            .contains("Owner action is required before delivery can continue")
    );
    let checkpoint = f.git(&["rev-parse", "HEAD"])?;
    assert_ne!(Some(checkpoint.trim().to_owned()), before);
    assert!(f.root.join("result.txt").exists());

    fs::write(f.scratch.path().join("hook-open"), "")?;
    f.ok_past_backoffs()?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(f.git(&["rev-parse", "HEAD"])?, checkpoint);
    assert_eq!(remote_ref(bare, reference)?, Some(checkpoint.trim().into()));
    one_attempt(f)
}

#[test]
fn direct_push_honors_rejecting_pre_push_hook_and_resumes_after_fix() -> Result {
    let f = Fixture::new()?;
    let bare = remote(&f)?;
    rejecting_pre_push_hook(&f)?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Direct delivery behind a hook")?;
    assert_hook_rejection_then_retry(&f, &bare, "refs/heads/main")
}

#[test]
fn pr_push_honors_rejecting_pre_push_hook_and_resumes_after_fix() -> Result {
    let f = pr_fixture()?;
    let bare = f.scratch.path().join("remote.git");
    rejecting_pre_push_hook(&f)?;
    f.add("PR delivery behind a hook")?;
    let branch = {
        f.ok_past_backoffs()?;
        f.git(&["branch", "--show-current"])?
    };
    let reference = format!("refs/heads/{}", branch.trim());
    assert_eq!(remote_ref(&bare, &reference)?, None);
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "paused", "{task}");
    assert!(
        task.to_string().contains("push forbidden by hook"),
        "{task}"
    );
    assert!(!f.scratch.path().join("pr-created").exists());
    let checkpoint = f.git(&["rev-parse", "HEAD"])?;
    fs::write(f.scratch.path().join("hook-open"), "")?;
    f.ok_past_backoffs()?;
    assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded");
    assert_eq!(
        remote_ref(&bare, &reference)?,
        Some(checkpoint.trim().into())
    );
    assert!(f.scratch.path().join("pr-created").exists());
    one_attempt(&f)
}

#[test]
fn delivery_retry_rechecks_from_the_stage_that_changed_the_worktree() -> Result {
    for (mode, source) in [("direct", "push"), ("pr", "pr")] {
        let f = Fixture::new()?;
        let bare = remote(&f)?;
        f.ok(&["delivery", "--mode", mode])?;
        let mutate_once = r#"if [ ! -f "$HOME/delivery-tree-changed" ]; then
            touch "$HOME/delivery-tree-changed"
            printf 'delivery edit\n' > delivery.txt
            echo 'retry after editing the worktree' >&2
            exit 1
        fi"#;
        if mode == "direct" {
            let hooks = f.scratch.path().join("hooks");
            fs::create_dir_all(&hooks)?;
            support::write_executable(
                &hooks.join("pre-push"),
                format!("#!/bin/sh\n{mutate_once}\n"),
            )?;
            f.git(&["config", "core.hooksPath", hooks.to_str().unwrap()])?;
        } else {
            mock_pr_destination(&f, "origin")?;
            gh(&f, false)?;
            let gh = f.scratch.path().join("bin/gh");
            let script = fs::read_to_string(&gh)?;
            support::write_executable(
                &gh,
                script.replace("pr\\ create*) ", &format!("pr\\ create*)\n{mutate_once}\n")),
            )?;
        }
        f.add("Verify worktree changes before retrying delivery")?;
        f.ok_past_backoffs()?;
        assert_eq!(f.ok(&["show", "1"])?["status"], "succeeded", "{mode}");
        assert_eq!(recheck_sources(&f)?, [source], "{mode}");
        assert_eq!(
            step_states(&f, "check")?,
            ["succeeded", "succeeded"],
            "{mode}"
        );
        assert_eq!(f.git(&["show", "HEAD:delivery.txt"])?, "delivery edit\n");
        let branch = f.git(&["branch", "--show-current"])?;
        assert_eq!(
            remote_ref(&bare, &format!("refs/heads/{}", branch.trim()))?,
            Some(f.git(&["rev-parse", "HEAD"])?.trim().into()),
        );
        one_attempt(&f)?;
    }
    Ok(())
}

fn delivery_repair_fixture(f: &Fixture) -> Result<PathBuf> {
    let bare = remote(f)?;
    fs::write(f.scratch.path().join("repair-delivery-fixture"), "")?;
    let hooks = f.scratch.path().join("hooks");
    fs::create_dir_all(&hooks)?;
    support::write_executable(
        &hooks.join("pre-push"),
        "#!/bin/sh\ngit cat-file -e HEAD:release-manifest || { echo 'release manifest missing' >&2; exit 1; }\n",
    )?;
    f.git(&["config", "core.hooksPath", hooks.to_str().unwrap()])?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Deliver the approved release")?;
    Ok(bare)
}

/// Compare both frame sizes over the same keyboard and mouse sessions.
fn delivery_views(
    f: &Fixture,
    quit: &str,
    mut inspect: impl FnMut(&mut Terminal, bool, u16, u16) -> Result,
) -> Result {
    let scratch = f.scratch.path();
    let mut terminals = [
        Terminal::open_project(BIN, scratch, &f.root, 70, 22)?,
        Terminal::open_project(BIN, scratch, &f.root, 70, 22)?,
    ];
    for (cols, rows) in [(70, 22), (120, 35)] {
        for (mouse, terminal) in [false, true].into_iter().zip(&mut terminals) {
            if cols != 70 {
                terminal.resize(cols, rows)?;
            }
            inspect(terminal, mouse, cols, rows)?;
        }
    }
    for mut terminal in terminals {
        terminal.send(quit)?;
        terminal.finish()?;
    }
    Ok(())
}

/// Makes the stored supervisor diagnosis `ms` longer: everything up to its start happened
/// that much earlier, so no visit before it changes its length and nothing after it moves.
fn lengthen_diagnosis(f: &Fixture, ms: i64) -> Result {
    let mut db = f.db()?;
    let tx = db.connection_mut().transaction()?;
    let start: i64 = tx.query_row(
        "SELECT s.started_at_ms FROM attempt_steps s JOIN ai_sessions ai ON ai.id=s.session_id
         WHERE ai.provider_scope LIKE '%#supervisor-diagnosis'",
        [],
        |row| row.get(0),
    )?;
    tx.execute("UPDATE attempts SET started_at_ms=started_at_ms-?1", [ms])?;
    tx.execute(
        "UPDATE events SET occurred_at_ms=occurred_at_ms-?1 WHERE occurred_at_ms<=?2",
        [ms, start],
    )?;
    for table in ["attempt_steps", "model_calls"] {
        for column in ["started_at_ms", "finished_at_ms"] {
            tx.execute(
                &format!("UPDATE {table} SET {column}={column}-?1 WHERE {column}<=?2"),
                [ms, start],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[test]
fn failed_delivery_time_includes_the_try_after_an_extension() -> Result {
    for extend in [false, true] {
        let f = Fixture::new()?;
        checkpoint_intent(&f, false)?;
        // Replay the persisted workflow on fixed timestamps so the on-screen duration
        // also distinguishes the diagnosis start from the later repair reservation.
        let mut db = f.db()?;
        let tx = db.connection_mut().transaction()?;
        let start: i64 = tx.query_row(
            "UPDATE attempts SET started_at_ms=started_at_ms-60000 RETURNING started_at_ms",
            [],
            |row| row.get(0),
        )?;
        let event = |seconds: i64, kind: &str, message: &str, key: Option<&str>| {
            tx.query_row(
                "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message,workflow_key)
                 SELECT project_id,task_id,id,?1,?2,'info',?3,?4 FROM attempts RETURNING id",
                rusqlite::params![start + seconds * 1000, kind, message, key],
                |row| row.get::<_, i64>(0),
            )
        };
        let complete = event(
            3,
            "workflow.progress",
            "Workflow · Complete · repair round 0/10",
            Some("complete"),
        )?;
        event(5, "workflow.delivery", "checkpointing", None)?;
        tx.execute(
            "INSERT INTO ai_sessions(project_id,task_id,role,provider,provider_scope,state,created_at_ms,last_used_at_ms)
             SELECT project_id,task_id,'remediation','codex','fixture#supervisor-diagnosis','open',?1,?1 FROM attempts",
            [start + 12_000],
        )?;
        let session = tx.last_insert_rowid();
        let diagnosis = |ordinal: i64, seconds: i64, report: &str| {
            tx.execute(
                "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,
                 session_id,provider,model,invocation,started_at_ms,finished_at_ms,report,workflow_phase,workflow_event_id)
                 SELECT id,project_id,task_id,revision,?1,'remediation','succeeded',
                 ?2,'codex','remediation','start',?3,?3+1000,?4,'complete',?5 FROM attempts",
                rusqlite::params![ordinal, session, start + seconds * 1000, report, complete],
            )
        };
        let reason = "Repair the release manifest";
        let (diagnosis_at, duration, label) = if extend {
            diagnosis(1, 12, "Retry the commit hook")?;
            event(14, "recovery.tried", "Retry unchanged", None)?;
            event(20, "attempt.paused", "Paused before the retry", None)?;
            event(22, "attempt.resumed", "Resumed the same attempt", None)?;
            event(35, "workflow.delivery", "checkpointing", None)?;
            diagnosis(2, 49, reason)?;
            (49, 42, "TWO TRIES")
        } else {
            diagnosis(1, 12, reason)?;
            (12, 7, "ONE TRY")
        };
        event(
            diagnosis_at + 2,
            "workflow.progress",
            &format!("Workflow · Complete · repair round 1/10\nWhy: {reason}"),
            Some("complete"),
        )?;
        tx.execute(
            "UPDATE attempt_progress SET repair_round=1,why=?1",
            [reason],
        )?;
        event(
            diagnosis_at + 3,
            "attempt.paused",
            "Paused before repair",
            None,
        )?;
        tx.commit()?;
        drop(db);

        delivery_views(&f, "q\r", |t, mouse, _, _| {
            let rail = t.screen("commit failed before repair", |s| s.contains("✗ Commit"))?;
            let expected = format!("✗ Commit {duration:>2}s");
            assert!(rail.contains(&expected), "expected {expected}\n{rail}");
            support::record(&format!("{label} RAIL"), mouse, &rail);
            press(t, mouse, "g Path", "g")?;
            let path = t.screen("path shows the failed commit visit", |s| {
                s.contains("Attempt workflow") && s.contains("✗ Commit · failed")
            })?;
            let expected = format!("✗ Commit · failed · {duration}s");
            assert!(path.contains(&expected), "expected {expected}\n{path}");
            assert_eq!(path.matches("✗ Commit · failed").count(), 1, "{path}");
            support::record(&format!("{label} PATH"), mouse, &path);
            press(t, mouse, "Close", "\x1b")?;
            t.screen("path closed", |s| !s.contains("Attempt workflow"))?;
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
#[ignore = "Flaky: SQLite intermittently returns database is locked; see #667"]
fn delivery_workflow_keeps_the_failed_visit_across_repair_resume() -> Result {
    let f = Fixture::new()?;
    let bare = delivery_repair_fixture(&f)?;
    let ready = f.scratch.snapshot()?;
    for stage in ["Commit", "Push", "PR"] {
        ready.restore()?;
        let scratch = f.scratch.path();
        if stage == "Commit" {
            fs::remove_file(scratch.join("hooks/pre-push"))?;
            support::write_executable(
                &scratch.join("hooks/pre-commit"),
                "#!/bin/sh\ngit cat-file -e :release-manifest || { echo 'release manifest missing' >&2; exit 1; }\n",
            )?;
        }
        if stage == "PR" {
            fs::remove_file(scratch.join("hooks/pre-push"))?;
            mock_pr_destination(&f, "origin")?;
            gh(&f, false)?;
            let gh = scratch.join("bin/gh");
            let script = fs::read_to_string(&gh)?;
            support::write_executable(
                &gh,
                script.replace(
                    "touch \"$HOME/pr-created\"",
                    "git cat-file -e HEAD:release-manifest 2>/dev/null || { echo 'release manifest missing' >&2; exit 1; }; touch \"$HOME/pr-created\"",
                ),
            )?;
            f.ok(&["delivery", "--mode", "pr"])?;
        }
        // The repair turn is held before it writes, until the test lets it go on.
        let repair_write = "printf 'ready\\n' > release-manifest";
        f.patch_provider(
            repair_write,
            &format!(
                "touch \"$HOME/delivery-repair-started\"; while [ ! -f \"$HOME/resume-repair\" ]; do sleep .02; done\n {repair_write}"
            ),
        )?;
        // The repair is held for as long as the terminals below take. The attempt's active
        // time stands on its fixture clock, so that History shows it at one width.
        let mut runner = f.start_past_backoffs()?;
        support::eventually("supervisor repair held after delivery rejection", || {
            f.pass_announced_backoffs()?;
            turn_held(&f, "execution", "delivery-repair-started")
        })?;
        // Path rounds to seconds, so counting the diagnosis must change the displayed time.
        lengthen_diagnosis(&f, 90_000)?;
        let (intent_kind, intent_message) = match stage {
            "Commit" => ("workflow.delivery", "checkpointing"),
            "Push" => ("workflow.publish", "Publishing verified checkpoint"),
            _ => ("workflow.delivery", "pushed"),
        };
        let db = f.db()?;
        let (delivery_ms, diagnosis_ms): (i64, i64) = db.connection().query_row(
            "SELECT s.started_at_ms-e.occurred_at_ms, s.finished_at_ms-s.started_at_ms
             FROM attempt_steps s JOIN ai_sessions ai ON ai.id=s.session_id
             JOIN events e ON e.attempt_id=s.attempt_id
             WHERE ai.provider_scope LIKE '%#supervisor-diagnosis'
               AND e.kind=?1 AND e.message=?2 AND e.occurred_at_ms<=s.started_at_ms
             ORDER BY e.id LIMIT 1",
            [intent_kind, intent_message],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        drop(db);
        let elapsed = ktask_rs_mk3::application::limits::elapsed;
        assert_ne!(
            elapsed(delivery_ms),
            elapsed(delivery_ms + diagnosis_ms),
            "{stage} diagnosis took {diagnosis_ms} ms"
        );
        let failed_visit = format!("✗ {stage} · failed · ");
        let failed = format!("{failed_visit}{}", elapsed(delivery_ms));
        let diagnosed = format!("✓ Repair · passed · {}", elapsed(diagnosis_ms));
        let passed = format!("✓ {stage} · passed · ");
        let turn = format!("↶ {stage} → Repair · The checked release manifest is missing");
        delivery_views(&f, "q\r", |t, mouse, _, _| {
            let rail = t.screen("failed delivery leads to repair on the rail", |s| {
                s.contains("▶ Repair")
                    && s.contains("Why: The checked release manifest is missing")
                    && s.find(&format!("✗ {stage}"))
                        .zip(s.find("▶ Repair"))
                        .is_some_and(|(failed, repair)| failed < repair)
            })?;
            support::record(&format!("{stage} REPAIR RAIL"), mouse, &rail);
            press(t, mouse, "g Path", "g")?;
            let path = t.screen("failed visit has its own time", |s| {
                s.contains("Attempt workflow") && s.contains(&failed_visit) && s.contains(&turn)
            })?;
            assert!(path.contains(&failed), "expected {failed}\n{path}");
            assert!(path.contains(&diagnosed), "expected {diagnosed}\n{path}");
            support::record(&format!("{stage} REPAIR PATH"), mouse, &path);
            t.send("\x1b")?;
            t.screen("path closed", |s| !s.contains("Attempt workflow"))?;
            Ok(())
        })?;
        f.ok(&["pause"])?;
        assert!(runner.0.wait()?.success());
        assert_eq!(f.ok(&["show", "1"])?["status"], "paused");
        fs::write(scratch.join("resume-repair"), "")?;
        f.ok_past_backoffs()?;
        one_attempt(&f)?;
        let branch = f.git(&["branch", "--show-current"])?;
        assert_eq!(
            remote_ref(&bare, &format!("refs/heads/{}", branch.trim()))?,
            Some(f.git(&["rev-parse", "HEAD"])?.trim().into()),
        );
        let history = f.ok(&["list", "--scope", "history"])?;
        assert_eq!(history["tasks"][0]["status"], "succeeded");
        assert_eq!(history["tasks"][0]["remediated"], false);
        let recheck = "↶ Repair → Verify · Worktree changed since verification";
        delivery_views(&f, "q", |t, mouse, cols, rows| {
            t.screen("run one has finished", |s| s.contains("No current task"))?;
            press(t, mouse, "3 History", "3")?;
            t.screen(
                "delivered release in history without a remediation marker",
                |s| shows_view(s, "History") && s.contains(" Done "),
            )?;
            press(t, mouse, "g Path", "g")?;
            let path = t.screen(
                "delivery failure retained in history with the same time",
                |s| s.contains("Attempt workflow") && s.contains(&failed) && s.contains(&turn),
            )?;
            let path = if let Some(retried) = path.rfind(&passed) {
                assert!(path.find(&failed).unwrap() < retried, "{path}");
                path
            } else {
                support::record(&format!("{stage} RETAINED FAILURE"), mouse, &path);
                if mouse {
                    for _ in 0..5 {
                        t.wheel(true, cols / 2, rows / 2)?;
                    }
                } else {
                    t.send("\x1b[4~")?;
                }
                // The retry is in view before the last wheel step reaches the end.
                t.screen("successful retry in the same path", |s| {
                    support::scrolled_to_end(s) && s.contains(&passed)
                })?
            };
            let retry = path.lines().rfind(|line| line.contains(&passed)).unwrap();
            assert!(!retry.contains("time unknown"), "{path}");
            assert!(path.contains(recheck), "{path}");
            support::record(&format!("{stage} RETRIED PATH"), mouse, &path);
            t.send("\x1b")?;
            t.screen("path closed", |s| !s.contains("Attempt workflow"))?;
            if cols == 70 {
                press(t, mouse, "1 Current", "1")?;
                t.screen("returned to Current before resizing", |s| {
                    s.contains("No current task") && !shows_view(s, "History")
                })?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn completed_supervisor_repair_is_not_replayed_after_a_crash() -> Result {
    let f = Fixture::new()?;
    let bare = delivery_repair_fixture(&f)?;
    let scratch = f.scratch.path();
    fs::write(scratch.join("count-delivery-repair"), "")?;
    let check = scratch.join("wait-after-repair");
    support::write_executable(
        &check,
        format!(
            "#!/bin/sh\nif [ -f release-manifest ]; then\n  touch '{0}/repair-check-entered'\n  while [ ! -f '{0}/release-repair-check' ]; do sleep .02; done\nfi\n",
            scratch.display(),
        ),
    )?;
    f.ok(&["check-set", "build", "--command", check.to_str().unwrap()])?;
    let mut supervisor = f.start_past_backoffs()?;
    support::eventually(
        "checks reached after the persisted successful repair",
        || {
            f.pass_announced_backoffs()?;
            f.marked("repair-check-entered")
        },
    )?;
    let db = f.db()?;
    let recorded: (String, bool) = db.connection().query_row(
        "SELECT (SELECT state FROM attempt_steps WHERE role='execution' ORDER BY id DESC LIMIT 1),
                supervisor_repair_prompt IS NULL FROM attempts WHERE task_id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(recorded, ("succeeded".into(), true));
    drop(db);
    assert_eq!(recheck_sources(&f)?, ["repair"]);
    for (cols, rows) in [(70, 22), (120, 35)] {
        for mouse in [false, true] {
            let mut t = Terminal::open_project(BIN, scratch, &f.root, cols, rows)?;
            let rail = t.screen("rail shows verification after supervisor repair", |s| {
                s.contains("▶ Verify") && s.contains("✓ Repair")
            })?;
            support::record("CURRENT · VERIFY AFTER REPAIR", mouse, &rail);
            press(&mut t, mouse, "g Path", "g")?;
            let path = t.screen("path explains verification after supervisor repair", |s| {
                s.contains("Attempt workflow")
                    && s.contains("↶ Repair → Verify · Worktree changed since verification")
            })?;
            support::record("PATH · VERIFY AFTER REPAIR", mouse, &path);
            press(&mut t, mouse, "Close", "\x1b")?;
            t.screen("path closed", |s| !s.contains("Attempt workflow"))?;
            t.send("q")?;
            t.screen("quit confirmation during verification", |s| {
                s.contains("Quit ktask?") && s.contains("The background supervisor keeps running")
            })?;
            t.send("\r")?;
            t.finish()?;
        }
    }
    supervisor.0.kill()?;
    supervisor.0.wait()?;
    f.guardian_finished()?;
    fs::write(scratch.join("release-repair-check"), "")?;

    f.ok_past_backoffs()?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert_eq!(
        fs::read_to_string(scratch.join("delivery-repair-applied"))?,
        "x"
    );
    assert_eq!(
        remote_ref(&bare, "refs/heads/main")?,
        Some(f.git(&["rev-parse", "HEAD"])?.trim().into())
    );
    assert_eq!(recheck_sources(&f)?, ["repair"]);
    one_attempt(&f)
}

#[test]
fn a_dependency_claim_during_delivery_repair_resumes_the_authorized_plan() -> Result {
    for scenario in ["dismissed", "available", "missing"] {
        let f = Fixture::new()?;
        let bare = delivery_repair_fixture(&f)?;
        fs::write(f.scratch.path().join("delivery-dependency-mode"), scenario)?;
        let tool = || {
            support::write_executable(
                &f.scratch.path().join("bin/fixture-release-tool"),
                "#!/bin/sh\necho 'fixture-release-tool 1.2.3'\n",
            )
        };
        if scenario == "available" {
            tool()?;
        }
        f.ok_past_backoffs()?;
        if scenario == "missing" {
            f.question(1)?;
            assert!(!f.root.join("release-manifest").exists());
            tool()?;
            f.reply(1, "The release tool is installed")?;
            f.wait_task_state("done")?;
        }

        let task = f.ok(&["show", "1"])?;
        assert_eq!(task["status"], "succeeded", "{scenario}: {task}");
        assert_eq!(
            remote_ref(&bare, "refs/heads/main")?,
            Some(f.git(&["rev-parse", "HEAD"])?.trim().into())
        );
        assert_eq!(
            fs::read_to_string(f.root.join("release-manifest"))?,
            "ready\n"
        );
        let prompt = fs::read_to_string(f.scratch.path().join("delivery-repair-worker-prompt"))?;
        assert!(prompt.contains("Write the approved release manifest"));
        // A question ends its attempt; the next one authorizes its own repair.
        if scenario == "missing" {
            continue;
        }
        assert!(prompt.contains("Independent dependency findings for this task"));
        let db = f.db()?;
        let decisions: (String, i64, i64) = db.connection().query_row(
            "SELECT q.necessity,
               (SELECT count(*) FROM events WHERE kind='recovery.tried'),
               (SELECT supervisor_repair_prompt IS NULL FROM attempts WHERE task_id=1)
             FROM task_requirements q WHERE q.item='fixture-release-tool'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let expected = if scenario == "dismissed" {
            "dismissed"
        } else {
            "confirmed"
        };
        assert_eq!(decisions, (expected.into(), 1, 1), "{scenario}");
        one_attempt(&f)?;
    }
    Ok(())
}

#[test]
fn delivery_repair_rechecks_and_pushes_without_owner_resume() -> Result {
    let f = Fixture::new()?;
    let bare = delivery_repair_fixture(&f)?;
    f.ok_past_backoffs()?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "succeeded", "{task}");
    assert_eq!(
        remote_ref(&bare, "refs/heads/main")?,
        Some(f.git(&["rev-parse", "HEAD"])?.trim().into())
    );
    assert_eq!(
        fs::read_to_string(f.root.join("release-manifest"))?,
        "ready\n"
    );
    for role in ["review", "validation"] {
        assert_eq!(step_states(&f, role)?, ["succeeded", "succeeded"]);
    }
    let checked: String = f.db()?.connection().query_row(
        "SELECT source_tree FROM attempt_steps WHERE role='check' AND state='succeeded' ORDER BY id DESC LIMIT 1", [], |r| r.get(0))?;
    assert_eq!(checked, f.git(&["rev-parse", "HEAD^{tree}"])?.trim());
    one_attempt(&f)
}

#[test]
fn repeated_delivery_plan_on_unchanged_evidence_is_rejected() -> Result {
    let f = Fixture::new()?;
    // The proposed repair is already present, and cannot unblock this push.
    fs::write(f.root.join("release-manifest"), "ready\n")?;
    f.git(&["add", "release-manifest"])?;
    f.git(&["commit", "-m", "Existing approved manifest"])?;
    let bare = remote(&f)?;
    rejecting_pre_push_hook(&f)?;
    fs::write(f.scratch.path().join("repair-delivery-fixture"), "")?;
    let initial = remote_ref(&bare, "refs/heads/main")?;
    f.ok(&["delivery", "--mode", "direct"])?;
    f.add("Keep the protected remote unchanged")?;
    f.ok_past_backoffs()?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "paused", "{task}");
    assert!(
        task.to_string()
            .contains("Owner action is required before delivery can continue")
    );
    assert_eq!(step_states(&f, "execution")?.len(), 2);
    assert_eq!(remote_ref(&bare, "refs/heads/main")?, initial);
    Ok(())
}
