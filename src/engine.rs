//! Runs a project's queue: takes the next task through its workflow, step by step.
use crate::{
    attempt::{Attempt, Item, Outside, Turn, Work},
    db::{Db, NewStep, Task},
    disk,
    files::{Every, Project, hash},
    git::{Delivered, Repo},
    lead::{Design, Final, Help, Report},
    process::{self, Line, Spec, Tick},
    prompt::{Vars, render},
    review::{self, Decision, Finding, Review},
    shutdown, text,
    turn::{Ask, Crew, CrewKind, End, Halt, Record},
    workflow::{Action, Agent, Check, DONE, Git, Output, STOP, Step, Workflow},
};
use anyhow::{Context, Result, bail};
use std::{fs::File, process::Command, time::Duration};

/// What every reviewer of one review step is given.
struct Reviewing<'a> {
    task: &'a Task,
    step: &'a str,
    vars: &'a Vars,
    tree: &'a str,
    version: &'a str,
}

/// A command of the project to run in its folder.
struct Job<'a> {
    /// What it is called when the operator stops it.
    what: &'a str,
    command: &'a str,
    env: Vec<(&'static str, String)>,
    /// Folders outside the project that it may write to.
    writes: Vec<std::path::PathBuf>,
}

/// How a command of the project ended.
enum Ran {
    Exited(i32),
    TimedOut,
    Stuck(crate::operator::Stuck),
    Interrupted,
    /// The computer could not begin it, with the reason.
    NotStarted(String),
}

/// Whether the project's cleanup command ran. How it went is in its step, which the owner reads
/// in the queue's situation; a failure stops nothing.
#[derive(PartialEq, Eq)]
enum Cleanup {
    NotSet,
    Ran,
    NotStarted,
    Interrupted,
}

/// Where a step leads.
enum Outcome {
    Pass,
    /// With what has to be fixed.
    Fail(String),
    Moved,
    /// To a step that has to be done again, because the files changed since it passed.
    Back(String),
    Blocked(String),
    /// The failure lies outside the project, as the developer found in that step; the task
    /// waits, with what the owner reads.
    Outside {
        step: i64,
        wait: String,
    },
    Interrupted,
}

const MOVES: usize = 5;

/// What the owner reads when a runner could not say how it ended: it was killed, or it crashed,
/// or the computer went down.
const DIED: &str = "The work on the queue ended unexpectedly, without a Pause or Stop from you. It is kept as far as it got, and Run goes on with it.";

/// Refuses while a runner or an export has the project's folder.
fn free(project: &Project) -> Result<()> {
    if running(project) {
        bail!("{} is already running.", project.name);
    }
    if held(project, "export.lock") {
        bail!(
            "{} is being exported. Try again when that has finished.",
            project.name
        );
    }
    Ok(())
}

/// The use of the project's folder, which only one has at a time: a runner, an export, or
/// whoever rewrites or removes it. It says nothing about whether a runner is alive. While a
/// runner or an export has it, this refuses; anyone else is done in a moment and waited for.
pub fn claim(project: &Project) -> Result<File> {
    let file = File::create(project.dir.join("project.lock"))?;
    loop {
        if shutdown::asked(&project.home) {
            return Err(shutdown::Refused.into());
        }
        // Also a runner of an earlier version, which holds only its own lock.
        free(project)?;
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Keeps runners from starting while it is held, for whoever looks at what the last one left
/// behind. Any number can hold it at once. `None` while a runner works.
fn idle(project: &Project) -> Result<Option<File>> {
    let file = File::create(project.dir.join("runner.lock"))?;
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Looks with a shared lock, so that several programs can look at the same time.
pub fn running(project: &Project) -> bool {
    held(project, "runner.lock")
}

fn held(project: &Project, lock: &str) -> bool {
    File::create(project.dir.join(lock)).is_ok_and(|file| {
        matches!(
            file.try_lock_shared(),
            Err(std::fs::TryLockError::WouldBlock)
        )
    })
}

/// Whether a process replies to the owner.
pub fn replying(project: &Project) -> bool {
    held(project, "reply.lock")
}

/// Has the Lead take up what the owner wrote and has no answer yet, unless a reply is on it: the
/// one that was may have been shut down or killed, or have failed.
pub fn wake_lead(project: &Project, db: &Db) -> Result<()> {
    if db.unanswered()? && !replying(project) {
        detach(project, "__reply")?;
    }
    Ok(())
}

/// Held by a reply of the Lead while it can change something, but not while it only waits for a
/// provider's limit, and by an export.
pub const REPLY_WORKS: &str = "reply-work.lock";

/// Why the Lead's latest try to answer the owner failed; empty when it did not.
pub const REPLY_FAILED: &str = "reply_failed";

/// Lets the Lead answer what the owner wrote. Nobody watches this process, so Discussion tells
/// why it failed.
pub fn reply(project: Project, db: &Db) -> Result<()> {
    let home = project.home.clone();
    let end = Crew::open(project, CrewKind::Reply).and_then(|crew| crew.reply_to_owner());
    if let Err(error) = &end
        && !shutdown::asked(&home)
    {
        db.set_meta(REPLY_FAILED, &format!("{error:#}"))?;
    }
    end
}

/// The name under which the owner can start a runner now: after a pause it goes on. `None` while
/// one works. A screen offers it and a text names it only by this.
pub fn run_name(runner: &Runner, next: Option<&Task>) -> Option<&'static str> {
    match runner {
        Runner::Working => None,
        Runner::Idle if next.is_some_and(|task| task.state == "active") => Some("Resume"),
        Runner::Idle | Runner::Stopped(_) => Some("Run"),
    }
}

/// What the owner reads beside messages that the Lead has not answered, if its latest try failed.
pub fn reply_failed(project: &Project, db: &Db, runner: &Runner) -> Result<Option<String>> {
    let why = db.meta(REPLY_FAILED)?;
    if why.is_empty() || replying(project) {
        return Ok(None);
    }
    let press = run_name(runner, db.next()?.as_ref())
        .map_or(String::new(), |run| format!(" or press {run}"));
    Ok(Some(format!(
        "The Lead could not reply: {}. Write again{press} once that is solved, and the Lead answers everything that is still open.",
        why.trim_end_matches('.')
    )))
}

/// Keeps everything that can change the project waiting or out while the result is held, for an
/// export. Refuses while something works.
pub fn hold_still(project: &Project) -> Result<[File; 3]> {
    if running(project) {
        bail!("Pause {} first.", project.name);
    }
    let folder = claim(project)?;
    let replies = File::create(project.dir.join(REPLY_WORKS))?;
    match replies.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "The Lead is answering in Discussion. Export {} when it has finished.",
            project.name
        ),
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    // Tells whoever is refused meanwhile why.
    let exporting = File::create(project.dir.join("export.lock"))?;
    exporting.lock()?;
    Ok([folder, replies, exporting])
}

/// What the queue's runner is doing.
pub enum Runner {
    Working,
    /// No runner works, and the queue did not stop by itself.
    Idle,
    /// The queue stopped without the owner asking for it, and why.
    Stopped(String),
}

/// Looks once. Whatever is said together about the runner has to come from one look: it can
/// end between two, and then a screen says that the queue stopped and offers no Run.
pub fn runner(project: &Project, db: &Db) -> Result<Runner> {
    let Some(_idle) = idle(project)? else {
        return Ok(Runner::Working);
    };
    db.recover_stop(DIED)?;
    let why = db.meta("halted")?;
    Ok(if why.is_empty() {
        Runner::Idle
    } else {
        Runner::Stopped(why)
    })
}

/// Starts a runner in the background, or says at once why it cannot.
pub fn start(project: &Project) -> Result<()> {
    free(project)?;
    // A runner in the background can only write to its log, so settings that it could not read
    // are reported here, to the one who asked.
    project.home.project(&project.name)?;
    if !detach(project, "__run")? {
        return Err(shutdown::Refused.into());
    }
    Ok(())
}

/// Starts a runner, or a reply of the Lead, that lives on when this program ends. Returns once
/// a shutdown would find it, and false if one goes on that refused it. A reply is also seen by
/// then by whoever asks whether one is at work.
pub fn detach(project: &Project, command: &str) -> Result<bool> {
    let log = File::options()
        .create(true)
        .append(true)
        .open(project.dir.join("runner.log"))?;
    let mut child = Command::new("setsid")
        .arg(std::env::current_exe()?)
        .args(["--project", &project.name, command])
        .env("KTASK_MK4_HOME", &project.home.0)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code() != Some(shutdown::Refused::CODE.into()));
        }
        if shutdown::knows(&project.home, child.id()) && (command != "__reply" || replying(project))
        {
            // The screens can outlive it and must not keep it as a dead process.
            std::thread::spawn(move || child.wait());
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Asks a working runner to pause or stop. Without one, a stop takes effect at once.
pub fn control(project: &Project, db: &Db, what: &str) -> Result<()> {
    let Some(_idle) = idle(project)? else {
        return db.set_meta("control", what);
    };
    if what == "stop" {
        // The owner has now stopped the work, however it had ended before, also under an
        // earlier version.
        db.recover_stop(DIED)?;
        db.set_meta("halted", "")?;
        if let Some(task) = db.next()?.filter(|t| t.state == "active") {
            db.transition(
                task.id,
                "ready",
                "Stopped by the owner. The work so far is kept.",
            )?;
        }
    }
    Ok(())
}

/// Closes the task, delivering any work in the project's folder as it is and cleaning up
/// after delivery, while still holding the folder.
pub fn mark_done(project: &Project, db: &Db, id: i64, reason: &str) -> Result<Option<String>> {
    let reason = reason.trim();
    if reason.is_empty() {
        bail!("Say why the task is done.");
    }
    let task = db.task(id)?;
    // Before anything is published, which cannot be taken back.
    crate::db::may_become(&task, "done")?;
    if !Repo::holds(project, id) {
        return close_manual(db, id, reason, None);
    }
    if running(project) {
        bail!(
            "#{} is not marked as done: the runner works in the project's folder, where its changes are. Pause, then mark it done again.",
            task.id
        );
    }
    let _folder = claim(project)?;
    // Nothing here needs origin: a task without a change is closed also while it is away.
    let repo = Repo::offline(project)?;
    repo.save(task.id)?;
    if !repo.changes_anything()? {
        return close_manual(db, id, reason, None);
    }
    // The action that the task's screen offers to let the work go on.
    let next = match task.state.as_str() {
        _ if crate::cli::wants_approval(db, &task)? => "Choose Approve the change",
        "blocked" | "failed" => "Choose Try again",
        _ => "Press Run",
    };
    // A conflict that was open when the task stopped is in the work now that it is saved.
    let markers = repo.markers()?;
    if !markers.is_empty() {
        bail!(
            "#{} is not marked as done: these files still contain conflict markers from newer work on the base branch:\n{}\n{next}, and the developer brings both together before the task is delivered.",
            task.id,
            markers.trim()
        );
    }
    let crew = Crew::open(project.clone(), CrewKind::ManualDelivery)?;
    let (message, _) = crew.commit_message(&task, reason)?;
    for _ in 0..MOVES {
        let delivered = repo.deliver(&message, |_| Ok(true)).with_context(|| {
            format!(
                "#{} is not marked as done, and its changes are not delivered. Mark it done again once this is fixed; {next} to let the work go on instead",
                task.id
            )
        })?;
        match delivered {
            Delivered::Commit(commit) => {
                repo.finish(task.id)?;
                // Delivery is already complete even if the cleanup is interrupted.
                let delivered = close_manual(db, id, reason, Some(commit))?;
                crew.clean_up()?;
                return Ok(delivered);
            }
            Delivered::Moved => {
                if repo.integrate()?.is_some() {
                    repo.abandon_merge()?;
                    bail!(
                        "#{} is not marked as done: newer work on the base branch conflicts with its changes. {next}, and the developer brings both together before the task is delivered.",
                        task.id
                    );
                }
            }
            Delivered::Unchecked => unreachable!("every tree is accepted"),
        }
    }
    bail!(
        "#{} is not marked as done: the base branch kept changing while its changes were delivered. Mark it done again.",
        task.id
    )
}

/// Records the owner's closing state and the delivered commit, if any, together.
fn close_manual(
    db: &Db,
    id: i64,
    reason: &str,
    delivered: Option<String>,
) -> Result<Option<String>> {
    // A screen can now read the task while this command finishes. Publish its closing
    // state, commit and manual flag together. Take the write lock before reading the
    // task again so an unrelated writer cannot invalidate a deferred read snapshot.
    let closed =
        rusqlite::Transaction::new_unchecked(&db.conn, rusqlite::TransactionBehavior::Immediate)?;
    let sentence = match &delivered {
        Some(commit) => {
            db.set(id, "delivered_commit", commit)?;
            format!("Marked as done, and its changes were delivered as they were: {reason}")
        }
        None => format!("Marked as done: {reason}"),
    };
    db.transition(id, "done", &sentence)?;
    db.set(id, "manual", true)?;
    closed.commit()?;
    Ok(delivered)
}

/// Works through the queue until it is empty, or the owner or a problem stops it.
pub fn run(project: Project) -> Result<()> {
    let _folder = claim(&project)?;
    // Says that a runner is alive. Those that look hold it for a moment.
    let alive = File::create(project.dir.join("runner.lock"))?;
    alive.lock()?;
    let crew = Crew::open(project, CrewKind::Runner)?;
    crew.db.set_meta("control", "")?;
    crew.db.note_runner_start()?;
    // What an earlier version left is settled before this runner writes its own.
    crew.db.recover_stop(DIED)?;
    // Stays if this process ends before it can say how it ended.
    crew.db.set_meta("halted", DIED)?;
    let mut end = wake_lead(&crew.project, &crew.db).and_then(|()| crew.work());
    if end.is_err() && shutdown::asked(&crew.project.home) {
        // Cut off in the middle of a step, which is repeated like after Pause.
        end = Ok(());
    }
    crew.db.set_meta("control", "")?;
    let why = end.as_ref().err().map(|error| format!("{error:#}"));
    crew.db
        .set_meta("halted", why.as_deref().unwrap_or_default())?;
    if let Some(why) = why {
        crew.db.event(None, &format!("Stopped: {why}"))?;
    }
    end
}

/// How often a runner records that it still works on its open steps. If it dies, they keep
/// their time up to that moment.
const ALIVE_EVERY: Duration = Duration::from_secs(5);

/// Records that the runner lives until the result is dropped, with a connection of its own so
/// that a long write of the work does not hold it up. A busy database only skips one record.
fn keep_alive(project: &Project) -> Result<std::sync::mpsc::Sender<()>> {
    let db = Db::open(project)?;
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
            stopped.recv_timeout(ALIVE_EVERY)
        {
            db.runner_alive().ok();
        }
    });
    Ok(stop)
}

impl Crew {
    /// Everything a runner does while it holds the lock.
    fn work(&self) -> Result<()> {
        // Only a runner that died leaves a step open. A reply of the Lead is a process of its own.
        self.db.end_abandoned(false)?;
        let _alive = keep_alive(&self.project)?;
        self.remove_old_logs()?;
        process::remove_old_scratch();
        let end = self.run_queue();
        if self.db.meta("control")? == "stop"
            && let Some(task) = self.db.next()?.filter(|t| t.state == "active")
        {
            Repo::open(&self.project)?.save_if_there(task.id)?;
            self.db.transition(
                task.id,
                "ready",
                "Stopped by the owner. The work so far is kept.",
            )?;
        }
        end
    }

    /// The database keeps what happened; only the files of long finished steps go.
    fn remove_old_logs(&self) -> Result<()> {
        let days = self.config.keep_logs_days;
        if days == 0 {
            return Ok(());
        }
        let old = self.db.query_steps(
            "WHERE dir <> '' AND finished < ?1 AND (task IS NULL OR
               task IN (SELECT id FROM tasks WHERE state IN ('done', 'canceled')))",
            [crate::db::now() - days * 86_400],
        )?;
        for step in old {
            std::fs::remove_dir_all(self.project.artifacts().join(&step.dir)).ok();
            self.db
                .conn
                .execute("UPDATE steps SET dir='' WHERE id=?1", [step.id])?;
        }
        Ok(())
    }

    /// Adds the prepared tasks that are due, each only once at a time. Counting starts when the
    /// schedule is first seen.
    fn queue_scheduled(&self) -> Result<()> {
        for (name, every) in &self.project.settings.schedule {
            let key = format!("scheduled:{name}");
            let delivered = self.db.deliveries()?;
            let now = crate::db::now();
            // "deliveries time task", as they were when it was last queued.
            let last = self.db.meta(&key)?;
            let last: Vec<i64> = last.split(' ').filter_map(|n| n.parse().ok()).collect();
            let &[count, time, task] = &last[..] else {
                self.db.set_meta(&key, &format!("{delivered} {now} 0"))?;
                continue;
            };
            let due = match every {
                Every::Tasks(n) => delivered - count >= *n,
                Every::Days(n) => now - time >= n * 86_400,
            };
            if !due || self.db.task(task).is_ok_and(|t| t.open()) {
                continue;
            }
            let id = self.db.add(&Task {
                // Like a follow-up: what comes out of it waits for the owner.
                source: "lead".into(),
                generation: 1,
                why: format!("project.yaml asks for it {every}."),
                ..crate::cli::prepared_task(&self.project, name)?
            })?;
            self.db.set_meta(&key, &format!("{delivered} {now} {id}"))?;
            self.db
                .event(Some(id), &format!("#{id} is queued, as scheduled: {name}."))?;
        }
        Ok(())
    }

    /// Puts the review that the project's health calls for into Incoming, where the owner
    /// decides. It is suggested again only after as many deliveries as the health looks at.
    fn suggest_review(&self) -> Result<()> {
        let health = crate::health::of(&self.db)?;
        let Some(advice) = health.advice else {
            return Ok(());
        };
        let key = format!("advised:{}", advice.prepared());
        let delivered = self.db.deliveries()?;
        // "deliveries task", as they were when it was last suggested.
        let last = self.db.meta(&key)?;
        let last: Vec<i64> = last.split(' ').filter_map(|n| n.parse().ok()).collect();
        if let &[count, task] = &last[..] {
            let waits = |t: Task| t.open() || t.state == "incoming";
            if delivered - count < crate::health::WINDOW as i64
                || self.db.task(task).is_ok_and(waits)
            {
                return Ok(());
            }
        }
        let id = self.db.add(&Task {
            state: "incoming".into(),
            source: "lead".into(),
            generation: 1,
            why: health.sentence.clone(),
            ..crate::cli::prepared_task(&self.project, advice.prepared())?
        })?;
        self.db.set_meta(&key, &format!("{delivered} {id}"))?;
        self.db.event(
            Some(id),
            &format!("#{id} is in Incoming. {}", health.sentence),
        )
    }

    fn run_queue(&self) -> Result<()> {
        loop {
            if self.interrupted()? {
                return Ok(());
            }
            if let Err(gone) = self.project.folder() {
                return Err(Halt(format!("{gone}, then press Run.")).into());
            }
            self.queue_scheduled()?;
            // Looked up before the next task: a reply that ends in between has made it ready.
            let answering = self.answering()?;
            let Some(task) = self.db.next()? else {
                if self.groom()? {
                    continue;
                }
                if answering {
                    // The answer can unblock a task, which this runner then works on.
                    while self.answering()? && self.db.next()?.is_none() && !self.interrupted()? {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    continue;
                }
                return self.db.event(None, "Nothing is ready to run.");
            };
            // A task that is already being worked on can finish.
            if task.state == "ready" && !self.need_room()? {
                return Ok(());
            }
            self.run_task(task.id)?;
            self.suggest_review()?;
            let task = self.db.task(task.id)?;
            if task.state == "done" {
                self.measure_coverage()?;
                self.clean_up()?;
            }
            if task.stop_after && !matches!(task.state.as_str(), "active" | "ready") {
                self.db.set(task.id, "stop_after", false)?;
                return self.db.event(
                    None,
                    &format!("The queue stops after #{}, as you asked.", task.id),
                );
            }
        }
    }

    /// Whether the Lead is at what the owner wrote about a blocked task.
    fn answering(&self) -> Result<bool> {
        Ok(replying(&self.project) && self.db.blocked_unanswered()?.is_some())
    }

    /// Halts the queue when the disk is too full to begin a task, after the project's cleanup
    /// command had its chance to free space: a disk that fills up during a task breaks its checks
    /// for a reason that has nothing to do with it. False if the owner interrupted the cleanup.
    fn need_room(&self) -> Result<bool> {
        let Some(limit) = self.project.disk_limit()? else {
            return Ok(true);
        };
        let folder = self.project.work();
        let over = || -> Result<Option<u64>> {
            let full = disk::of(&folder)?.used_percent;
            Ok((full > u64::from(limit)).then_some(full))
        };
        if over()?.is_none() {
            return Ok(true);
        }
        let cleaned = self.clean_up()?;
        if cleaned == Cleanup::Interrupted {
            return Ok(false);
        }
        let Some(full) = over()? else {
            return Ok(true);
        };
        let held = format!(
            "The next task waits in the queue: the disk with {} is {full}% full, and the limit is {limit}%",
            folder.display()
        );
        let free =
            "or change disk_limit_percent in project.yaml (0 turns the check off), then press Run.";
        let halt = match cleaned {
            Cleanup::Ran => format!(
                "{held}, also after the cleanup command in project.yaml ran. Free space, {free}"
            ),
            _ => format!("{held}. Free space, {free}"),
        };
        Err(Halt(halt).into())
    }

    /// Runs the project's cleanup command in its folder, if it has one.
    fn clean_up(&self) -> Result<Cleanup> {
        let Some(command) = self.project.cleanup()? else {
            return Ok(Cleanup::NotSet);
        };
        let _alive = if self.obeys {
            None
        } else {
            // Like the runner, this delivery owns the folder. Do not keep steps of a
            // previous process alive while recording the cleanup's time.
            self.db.end_abandoned(false)?;
            Some(keep_alive(&self.project)?)
        };
        let id = self.db.start_step(&NewStep {
            step: "cleanup",
            kind: "check",
            command: Some(&command),
            ..NewStep::default()
        })?;
        let mut record = self.record(id, None, "cleanup")?;
        let job = Job {
            what: "the cleanup",
            command: &command,
            env: Vec::new(),
            writes: Vec::new(),
        };
        let (state, sentence, cleanup) = match self.execute(None, job, &mut record)? {
            Ran::Interrupted => (
                "interrupted",
                "Interrupted by the owner.".into(),
                Cleanup::Interrupted,
            ),
            Ran::Exited(0) => ("passed", "Cleaned up.".into(), Cleanup::Ran),
            ran => {
                let log = std::fs::read_to_string(record.dir.join("log.txt"))?;
                let cleanup = match ran {
                    Ran::NotStarted(_) => Cleanup::NotStarted,
                    _ => Cleanup::Ran,
                };
                ("failed", self.failure(&command, ran, &log), cleanup)
            }
        };
        self.db.end_step(id, state, &sentence, None)?;
        Ok(cleanup)
    }

    fn run_task(&self, id: i64) -> Result<()> {
        let mut task = self.db.task(id)?;
        let source = self
            .project
            .read(&format!("workflows/{}.yaml", task.workflow))?;
        let workflow = Workflow::parse(&source)
            .with_context(|| format!("The workflow {} is not usable", task.workflow))?;
        let version = hash(&source);
        self.db
            .remember_version(&version, &task.workflow, &source)?;
        // First, so that a folder that is not ready leaves the task as it was.
        let repo = Repo::open(&self.project)?;
        repo.start(id)?;
        self.note_what_lay_there(id, &repo)?;
        if task.state == "ready" {
            if task.cursor.is_none() {
                self.db.set(id, "run", task.run + 1)?;
                self.db.set(id, "round", 0)?;
            }
            if task.started.is_none() {
                self.db.set(id, "started", crate::db::now())?;
            }
            self.db.set_meta(&format!("asked:{id}"), "")?;
            self.db.transition(id, "active", "")?;
        }
        let mut moves = 0;
        loop {
            task = self.db.task(id)?;
            let cursor = match &task.cursor {
                Some(cursor) if workflow.step(cursor).is_ok() => cursor.clone(),
                // A new attempt, or a workflow that was changed meanwhile.
                _ => workflow
                    .steps
                    .first()
                    .context("The workflow has no steps.")?
                    .id
                    .clone(),
            };
            self.db.set(id, "cursor", &cursor)?;
            let step = workflow.step(&cursor)?;
            if !step.applies(&task.complexity) {
                self.db.set(id, "cursor", workflow.after(step))?;
                continue;
            }
            let outcome = match self.bring_in_awaited(&task, step, &repo, &version)? {
                Some(conflict) => conflict,
                None => match step.action()? {
                    Action::Agent(agent, prompts, output) => self.agent_step(
                        &task, step, agent, prompts, output, &repo, &workflow, &version,
                    )?,
                    Action::Check(check) => self.check_step(&task, step, check, &repo, &version)?,
                    Action::Git(Git::Integrate) => {
                        self.integrate_step(&task, step, &repo, &version)?
                    }
                    Action::Git(Git::Deliver) => {
                        if let Some(judge) = workflow.judge()
                            && self.owner_spoke_since_judgement(id)?
                        {
                            self.db.event(
                                Some(id),
                                "The owner wrote meanwhile, so the work is judged again.",
                            )?;
                            self.db.set(id, "cursor", &judge.id)?;
                            continue;
                        }
                        self.deliver_step(&task, step, &repo, &version)?
                    }
                },
            };
            let next = match outcome {
                Outcome::Pass => workflow.after(step),
                Outcome::Moved => {
                    moves += 1;
                    if moves > MOVES {
                        let halt = "Delivery was tried several times: the base branch keeps changing, or no step of the workflow runs the full check before delivery. Press Run to try again.";
                        return Err(Halt(halt.into()).into());
                    }
                    step.moved.clone().unwrap_or_else(|| step.id.clone())
                }
                Outcome::Back(step) => step,
                Outcome::Fail(guidance) => {
                    self.db.set(id, "guidance", &guidance)?;
                    step.fail.clone().unwrap_or(STOP.into())
                }
                Outcome::Blocked(question) => {
                    repo.save(id)?;
                    return self.ask_owner(id, &question);
                }
                Outcome::Outside { step, wait } => {
                    repo.save(id)?;
                    return self.wait_outside(&task, step, &wait);
                }
                Outcome::Interrupted => return Ok(()),
            };
            match self.enter(id, &next, &workflow, &repo)? {
                Entered::Step => {}
                Entered::Interrupted => return Ok(()),
                Entered::Done => {
                    self.db.set(id, "cursor", None::<String>)?;
                    let sentence = Attempt::of(&self.db, &task)?.sentence();
                    repo.finish(id)?;
                    return self.db.transition(id, "done", &sentence);
                }
                Entered::Failed => {
                    repo.save(id)?;
                    self.db.set(id, "cursor", None::<String>)?;
                    let sentence = Attempt::of(&self.db, &task)?.stop_sentence();
                    return self.db.transition(id, "failed", &sentence);
                }
            }
        }
    }

    /// Moves on to `next`. Coming to a step with a limit begins a new round; when its limit is
    /// used up, the workflow's `exhausted:` step follows instead.
    fn enter(&self, id: i64, next: &str, workflow: &Workflow, repo: &Repo) -> Result<Entered> {
        let mut next = next.to_owned();
        let task = self.db.task(id)?;
        let limited = workflow.step(&next).ok().filter(|s| s.limit.is_some());
        if let Some((step, limit)) = limited.and_then(|s| Some((s, s.limit?))) {
            let round = task.round + 1;
            let attempt = Attempt::of(&self.db, &task)?;
            let used = attempt.tries(&next, round);
            if used >= limit {
                next = step.exhausted.clone().unwrap_or(workflow.exhausted.clone());
                // It may have its say again once the developer has changed something since.
                if attempt.unchanged_since(&next) {
                    next = STOP.into();
                }
            } else {
                // Twice the same trouble: the Lead looks for the cause before the next try.
                if used > 0 {
                    let mut vars = self.vars(Some(&task))?;
                    vars.insert("round", (used + 1).to_string());
                    vars.insert("repair_limit", limit.to_string());
                    vars.insert("attempts", self.attempts(&task)?);
                    vars.insert("base", repo.base()?);
                    match self.lead::<Help>(Some(&task), "help", "lead-help", "help", vars, None)? {
                        End::Answer { answer, .. } => {
                            let plan =
                                format!("{}\n\n### What failed\n{}", answer.plan, task.guidance);
                            self.db.set(id, "guidance", plan)?;
                        }
                        // The cursor still points at the failed step, which runs again after Run.
                        _ => return Ok(Entered::Interrupted),
                    }
                }
                self.db.set(id, "round", round)?;
            }
        }
        match next.as_str() {
            DONE => Ok(Entered::Done),
            STOP => Ok(Entered::Failed),
            _ => {
                self.db.set(id, "cursor", &next)?;
                Ok(Entered::Step)
            }
        }
    }

    /// Notes that the owner changed the files while this review step or the Lead's decision was
    /// paused, once: what was made until now no longer counts. Returns the earliest review step
    /// of this round to make again, when it is not this one, and goes there in the same write.
    fn note_change(
        &self,
        task: &Task,
        step: &Step,
        workflow: &Workflow,
        repo: &Repo,
    ) -> Result<Option<String>> {
        let attempt = Attempt::of(&self.db, task)?;
        if !attempt.changed_during_pause(&step.id, task.round, &repo.tree()?) {
            return Ok(None);
        }
        let earliest = attempt
            .review_order(task.round)
            .into_iter()
            .find(|earlier| workflow.step(earlier).is_ok())
            .filter(|earlier| *earlier != step.id);
        self.db.conn.execute(
            "UPDATE tasks SET files_changed=(SELECT COALESCE(MAX(id), 0) FROM steps),
                              cursor=COALESCE(?2, cursor)
             WHERE id=?1",
            (task.id, earliest),
        )?;
        Ok(earliest.map(str::to_owned))
    }

    #[allow(clippy::too_many_arguments)]
    fn agent_step(
        &self,
        task: &Task,
        step: &Step,
        agent: Agent,
        prompts: &[String],
        output: Output,
        repo: &Repo,
        workflow: &Workflow,
        version: &str,
    ) -> Result<Outcome> {
        // What the owner decided about suggestions is in the memory before anyone files more.
        if !self.learn()? {
            return Ok(Outcome::Interrupted);
        }
        if matches!(output, Output::Review | Output::Decision) {
            // Files the owner mended by hand while the task was paused are its work now, the
            // ones the reviewers read and the Lead is told about.
            repo.save(task.id)?;
            if let Some(back) = self.note_change(task, step, workflow, repo)? {
                return Ok(Outcome::Back(back));
            }
        }
        let heard = self.last_word(task.id)?;
        let mut vars = self.vars(Some(task))?;
        let attempt = Attempt::of(&self.db, task)?;
        if let Some(limit) = step.limit {
            let time = attempt.tries(&step.id, task.round) + 1;
            vars.insert("round", time.to_string());
            vars.insert("repair_limit", limit.to_string());
        }
        // An earlier round, not this one: a step that was interrupted goes on as it began.
        let before = attempt.passed_before(&step.id, task.round);
        let prompts = match (&step.again, &before) {
            (Some(again), Some(_)) => std::slice::from_ref(again),
            _ => prompts,
        };
        let prompt = prompts[0].as_str();
        match agent {
            Agent::Developer => {
                self.describe_change(task, repo, &mut vars)?;
                let outcome = self.developer_step(task, step, prompt, vars, version)?;
                repo.save(task.id)?;
                return Ok(outcome);
            }
            // Whatever happens there, the task is delivered.
            Agent::Operator => {
                return Ok(match self.tidy(task, step, prompt, repo, version)? {
                    true => Outcome::Pass,
                    false => Outcome::Interrupted,
                });
            }
            Agent::Lead | Agent::Reviewer => {}
        }
        self.describe_change(task, repo, &mut vars)?;
        match output {
            Output::Review => {
                let tree = repo.tree()?;
                let last = before.and_then(|s| s.tree.clone());
                vars.insert("reviewed", last.unwrap_or(repo.base()?));
                // A review that had finished before an interruption is not asked again.
                let open: Vec<&String> = prompts
                    .iter()
                    .filter(|prompt| !attempt.reviewed_in(&step.id, task.round, prompt, &tree))
                    .collect();
                let review = Reviewing {
                    task,
                    step: &step.id,
                    vars: &vars,
                    tree: &tree,
                    version,
                };
                let finished = match &open[..] {
                    [only] => vec![self.review(&review, only)],
                    // Each reviewer in its own thread, with its own connection to the database.
                    several => std::thread::scope(|scope| {
                        let reviews: Vec<_> = several
                            .iter()
                            .map(|prompt| {
                                let (review, project) = (&review, self.project.clone());
                                scope.spawn(move || {
                                    Self::open(project, CrewKind::Runner)?.review(review, prompt)
                                })
                            })
                            .collect();
                        reviews
                            .into_iter()
                            .map(|review| review.join().expect("a reviewer's thread"))
                            .collect()
                    }),
                };
                let mut all = true;
                for finished in finished {
                    all &= finished?;
                }
                Ok(if all {
                    Outcome::Pass
                } else {
                    Outcome::Interrupted
                })
            }
            Output::Design => {
                let End::Answer { answer, .. } = self.lead::<Design>(
                    Some(task),
                    &step.id,
                    prompt,
                    "design",
                    vars,
                    Some(version),
                )?
                else {
                    return Ok(Outcome::Interrupted);
                };
                self.db.set(task.id, "design", &answer.design)?;
                if let Some(complexity) = answer.complexity.filter(|c| *c != task.complexity) {
                    self.db.event(
                        Some(task.id),
                        &format!(
                            "The Lead changed the complexity of #{} to {complexity}.",
                            task.id
                        ),
                    )?;
                    self.db.set(task.id, "complexity", complexity)?;
                }
                Ok(
                    match answer.owner_question.filter(|q| !q.trim().is_empty()) {
                        Some(question) => {
                            // Designing again after the reply would only repeat this.
                            self.db.set(task.id, "cursor", workflow.after(step))?;
                            Outcome::Blocked(question)
                        }
                        None => Outcome::Pass,
                    },
                )
            }
            Output::Decision => {
                let tree = repo.tree()?;
                let shown: Vec<i64> = attempt
                    .reviews(task.round)
                    .into_iter()
                    .map(|review| review.id)
                    .collect();
                let (findings, vague) = self.findings(task, task.round, Some(&shown))?;
                let reported = findings.iter().any(|f| matches!(f, Finding::Problem(_)));
                let (id, decision) = if reported || self.owner_spoke_since_judgement(task.id)? {
                    vars.insert("review", review::numbered(&findings));
                    let End::Answer { step, answer } = self.lead_on::<Decision>(
                        Some(task),
                        &step.id,
                        prompt,
                        "decision",
                        vars,
                        Some(version),
                        Some(&tree),
                    )?
                    else {
                        return Ok(Outcome::Interrupted);
                    };
                    (step, answer)
                } else {
                    let id = self.db.start_step(&NewStep {
                        task: Some(task),
                        step: &step.id,
                        kind: "lead",
                        workflow_hash: Some(version),
                        ..NewStep::default()
                    })?;
                    let decision = Decision {
                        sentence: "Nothing to decide: the reviewer reported no problem.".into(),
                        findings: Vec::new(),
                        missing: Vec::new(),
                    };
                    let result = serde_json::to_string(&decision)?;
                    self.db
                        .end_step(id, "passed", &decision.sentence, Some(&result))?;
                    (id, decision)
                };
                // What the Lead was shown, for reading its decision back.
                self.db.conn.execute(
                    "UPDATE steps SET shown=?2 WHERE id=?1",
                    (id, serde_json::to_string(&shown)?),
                )?;
                self.heard(task, heard)?;
                self.keep_findings(task, &decision, &findings)?;
                let mut record = self.record(id, Some(task.id), &step.id)?;
                for (finding, label, reason) in decision.labelled(&findings) {
                    let (label, title) = (label.name(), finding.title());
                    record.log(&format!("{label}: {title}. {reason}"))?;
                }
                let unexplained = vague.iter().map(Finding::title);
                let missing = decision.missing.iter().filter(|p| !p.explained());
                for title in unexplained.chain(missing.map(|p| p.title.as_str())) {
                    record.log(&format!(
                        "rejected: {title}. It does not say what someone does, what goes wrong \
                         and how that affects them."
                    ))?;
                }
                let blocking = decision.blocking(&findings);
                if blocking.is_empty() {
                    return Ok(Outcome::Pass);
                }
                self.sentence(id, "failed", &decision.sentence)?;
                Ok(Outcome::Fail(blocking))
            }
            Output::Final => {
                let End::Answer { step, answer } =
                    self.lead::<Final>(Some(task), &step.id, prompt, "final", vars, Some(version))?
                else {
                    return Ok(Outcome::Interrupted);
                };
                if answer.action == "accept" {
                    self.deliverable(task, answer.summary.as_deref().unwrap_or(&answer.sentence))?;
                    return Ok(Outcome::Pass);
                }
                if let Some(replacement) = &answer.replacement {
                    self.file_follow_up(task, step, replacement, false)?;
                }
                self.sentence(step, "failed", &answer.sentence)?;
                Ok(Outcome::Fail(task.guidance.clone()))
            }
            Output::Report => {
                vars.insert("commit", task.delivered_commit.clone().unwrap_or_default());
                let End::Answer { step: id, answer } = self.lead::<Report>(
                    Some(task),
                    &step.id,
                    prompt,
                    "report",
                    vars,
                    Some(version),
                )?
                else {
                    return Ok(Outcome::Interrupted);
                };
                for item in &answer.follow_ups {
                    self.file_follow_up(task, id, item, false)?;
                }
                for item in &answer.edge_cases {
                    self.file_follow_up(task, id, item, true)?;
                }
                self.keep_limits(task, &answer.known_limits)?;
                self.deliverable(task, &answer.summary)?;
                Ok(Outcome::Pass)
            }
            Output::Work | Output::Tidy => {
                bail!(
                    "Step {}: this is not a step of the Lead or a reviewer.",
                    step.id
                )
            }
        }
    }

    fn sentence(&self, step: i64, state: &str, sentence: &str) -> Result<()> {
        self.db.conn.execute(
            "UPDATE steps SET state=?2, sentence=?3 WHERE id=?1",
            (step, state, sentence),
        )?;
        Ok(())
    }

    /// One reviewer's look at the work. Returns false if the owner interrupted.
    fn review(&self, review: &Reviewing, prompt: &str) -> Result<bool> {
        let (step, answer) = loop {
            // A model named like the prompt is that review's own.
            let model = self.model(prompt, "reviewer")?;
            let end = self.turn::<Review>(Ask {
                task: Some(review.task),
                step: review.step,
                kind: "reviewer",
                role: prompt,
                model: &model,
                session: None,
                prompt: render(&self.project, prompt, review.vars)?,
                schema: "review",
                part: None,
                workflow_hash: Some(review.version),
                tree: Some(review.tree),
                vars: review.vars.clone(),
            })?;
            match end {
                End::Answer { step, answer } => break (step, answer),
                End::ModelChanged => {}
                End::Interrupted | End::Blocked(_) => return Ok(false),
            }
        };
        let name = review::name(prompt);
        let sentence = match &answer.blockers[..] {
            [] => format!("The {name} found nothing that blocks."),
            [only] => format!("The {name} reports: {}", only.title),
            [first, ..] => format!(
                "The {name} reports {} problems, first: {}",
                answer.blockers.len(),
                first.title
            ),
        };
        self.sentence(step, "passed", &sentence)?;
        Ok(true)
    }

    /// Runs a command of the project in its folder, with the output in the step's log. The
    /// operator watches it like every command.
    fn execute(&self, task: Option<&Task>, job: Job, record: &mut Record) -> Result<Ran> {
        record.log(&format!("$ {}", job.command))?;
        let spec = Spec {
            program: "sh",
            args: vec!["-c".into(), job.command.into()],
            input: String::new(),
            env: job.env,
            write: true,
            extra: job.writes,
            one_stream: true,
        };
        let limit = Duration::from_secs(self.config.check_timeout_minutes * 60);
        let mut running = match process::start(&self.project, &self.config, spec, limit) {
            Ok(running) => running,
            Err(why) => return Ok(Ran::NotStarted(format!("{why:#}"))),
        };
        let mut looked = std::time::Instant::now();
        let mut watch = self.watch();
        let whole = process::Command {
            text: job.command.into(),
            ..Default::default()
        };
        loop {
            match running.tick()? {
                Tick::Line(Line::Out(text) | Line::Err(text)) => record.log(&text)?,
                Tick::Exited(code) => return Ok(Ran::Exited(code)),
                Tick::TimedOut => return Ok(Ran::TimedOut),
                Tick::Quiet => {}
            }
            if looked.elapsed() > Duration::from_millis(500) {
                looked = std::time::Instant::now();
                if self.interrupted()? {
                    return Ok(Ran::Interrupted);
                }
                if let Some(stuck) = self.stuck(task, &mut watch, &running, &whole, record)? {
                    self.note_stop(task, job.what, &stuck, record)?;
                    return Ok(Ran::Stuck(stuck));
                }
            }
        }
    }

    /// One sentence on a command that did not succeed, with the most telling line of its output.
    fn failure(&self, command: &str, ran: Ran, log: &str) -> String {
        let output = output_of(command, log);
        let (how, line) = match ran {
            // A shell's "not found" and most programs' last words say why, in words of their own.
            Ran::Exited(code) => (
                format!("ended with exit code {code}"),
                telling_line(&output).or_else(|| output.last().map(|line| shortened(line))),
            ),
            Ran::Stuck(stuck) => (
                format!("was stopped after {}, stuck", stuck.minutes),
                Some(stuck.sentence),
            ),
            Ran::NotStarted(why) => (format!("could not be started: {why}"), None),
            Ran::TimedOut | Ran::Interrupted => (
                format!(
                    "took longer than {} minutes",
                    self.config.check_timeout_minutes
                ),
                telling_line(&output),
            ),
        };
        match line {
            Some(line) => format!("`{command}` {how}: {line}"),
            None => format!("`{command}` {how}."),
        }
    }

    /// Measures how much of the code the tests reach, when the project has a command for it
    /// and the last measurement is old enough. Whatever happens there, work goes on.
    fn measure_coverage(&self) -> Result<()> {
        // As project.yaml says now, like the cleanup: the notice about a failed measurement reads
        // it the same way, so a command the owner changed meanwhile is the one tried and told.
        let Some(command) = self.project.coverage()? else {
            return Ok(());
        };
        let command = &command;
        // A changed command is tried at once, the same one only when its time has come.
        let last: Option<i64> = self.db.conn.query_row(
            "SELECT max(started) FROM steps WHERE task IS NULL AND step='coverage'
               AND command=?1 AND state IN ('passed','failed')",
            [command],
            |r| r.get(0),
        )?;
        let every = self.config.coverage_every_days as i64 * 86_400;
        if last.is_some_and(|at| crate::db::now() - at < every) {
            return Ok(());
        }
        let id = self.db.start_step(&NewStep {
            step: "coverage",
            kind: "check",
            command: Some(command),
            ..NewStep::default()
        })?;
        let mut record = self.record(id, None, "coverage")?;
        let report = record.dir.join("coverage.lcov");
        let job = Job {
            what: "the coverage measurement",
            command,
            env: vec![("KTASK_MK4_COVERAGE", report.to_string_lossy().into_owned())],
            writes: vec![record.dir.clone()],
        };
        let ran = self.execute(None, job, &mut record)?;
        let measured = std::fs::read_to_string(&report)
            .ok()
            .and_then(|report| crate::stats::Coverage::of_lcov(&report));
        // The numbers stay, the report with every line of the project does not.
        std::fs::remove_file(&report).ok();
        let (state, sentence, result) = match (ran, measured) {
            (Ran::Interrupted, _) => ("interrupted", "Interrupted by the owner.".into(), None),
            (Ran::Exited(0), Some(coverage)) => (
                "passed",
                coverage.sentence(),
                Some(serde_json::to_string(&coverage)?),
            ),
            (Ran::Exited(0), None) => (
                "failed",
                format!(
                    "`{command}` wrote no lcov report to the file named in $KTASK_MK4_COVERAGE."
                ),
                None,
            ),
            (ran, _) => {
                let log = std::fs::read_to_string(record.dir.join("log.txt"))?;
                ("failed", self.failure(command, ran, &log), None)
            }
        };
        self.db.end_step(id, state, &sentence, result.as_deref())?;
        self.db.event(None, &sentence)
    }

    /// Remembers the owner's last message that a judgement took into account.
    fn heard(&self, task: &Task, message: i64) -> Result<()> {
        self.db
            .set_meta(&format!("heard:{}", task.id), &message.to_string())
    }

    /// The message of the commit that delivers the task, and what it says the work is: the latest
    /// passed developer step, or `otherwise` when there is none.
    fn commit_message(&self, task: &Task, otherwise: &str) -> Result<(String, String)> {
        let mut vars = self.vars(Some(task))?;
        let said = Attempt::of(&self.db, task)?
            .work()
            .map_or(otherwise.to_owned(), |s| s.sentence.clone());
        vars.insert("sentence", said.clone());
        Ok((
            render(&self.project, "commit-message", &vars)?
                .text()
                .to_owned(),
            said,
        ))
    }

    /// Keeps what History shows about the result.
    fn deliverable(&self, task: &Task, summary: &str) -> Result<()> {
        self.db.set(task.id, "summary", summary)
    }

    fn developer_step(
        &self,
        task: &Task,
        step: &Step,
        prompt: &str,
        mut vars: Vars,
        version: &str,
    ) -> Result<Outcome> {
        self.tell_developer(task.id, &mut vars)?;
        let model = self.model(&task.complexity, "developer")?;
        // The developer keeps its session for the whole task while the model stays the same.
        let label = [Some(&model.model), model.effort.as_ref()];
        let label = label
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let attempt = Attempt::of(&self.db, task)?;
        let before = attempt.last_turn();
        let session = before
            .filter(|s| s.model == label)
            .and_then(|s| s.session.clone());
        let resumes = session.is_some()
            && before.is_some_and(|s| s.step == step.id && Turn::of(s) == Turn::Unfinished);
        let starts = if resumes { "developer-resume" } else { prompt };
        let end = self.turn::<Work>(Ask {
            task: Some(task),
            step: &step.id,
            kind: "developer",
            role: &task.complexity,
            model: &model,
            session,
            prompt: render(&self.project, starts, &vars)?,
            schema: "work",
            part: None,
            workflow_hash: Some(version),
            tree: None,
            vars: vars.clone(),
        })?;
        match end {
            // The new model starts this step anew, on the work as it is.
            End::ModelChanged => self.developer_step(task, step, prompt, vars, version),
            End::Interrupted => Ok(Outcome::Interrupted),
            End::Blocked(question) => Ok(Outcome::Blocked(question)),
            End::Answer { step, answer } => {
                for item in &answer.environment {
                    self.file(
                        task,
                        item,
                        &format!(
                            "Until it is done, part of #{} can be tried only in a special environment.",
                            task.id
                        ),
                    )?;
                }
                match answer.turn() {
                    Turn::Outside => {
                        let outside = answer
                            .outside
                            .as_ref()
                            .context("The report names no failure outside the project.")?;
                        let wait =
                            self.file_outside(task, outside, answer.blocked_on.as_deref())?;
                        Ok(Outcome::Outside { step, wait })
                    }
                    Turn::Unfinished => {
                        let need = answer
                            .blocked_on
                            .unwrap_or("something outside the project".into());
                        Ok(Outcome::Blocked(format!(
                            "The developer cannot go on without this: {need}"
                        )))
                    }
                    Turn::Work => {
                        let demo: String = self.db.conn.query_row(
                            "SELECT coalesce(json_extract(result, '$.demo'), '') FROM steps WHERE id=?1",
                            [step],
                            |r| r.get(0),
                        )?;
                        self.db.set(task.id, "demo", demo)?;
                        Ok(Outcome::Pass)
                    }
                }
            }
        }
    }

    /// Files separate work in Incoming, unless an open item already describes it or the owner
    /// rejected it before, and tells what it means for the task. Gives the item that describes it.
    fn file(&self, task: &Task, item: &Item, means: &str) -> Result<Option<Task>> {
        let known = item
            .same_as
            .and_then(|id| self.db.task(id).ok())
            .filter(|t| t.open() || t.state == "incoming");
        if known.is_some() {
            return Ok(known);
        }
        if [&item.title, &item.why, &item.who, &item.if_skipped]
            .iter()
            .any(|text| text.trim().is_empty())
        {
            return Ok(None);
        }
        let id = self.db.add(&Task {
            title: item.title.clone(),
            why: item.why.clone(),
            who: item.who.clone(),
            if_skipped: item.if_skipped.clone(),
            advice: item.advice.clone(),
            details: item.technical.clone(),
            complexity: item.complexity.clone(),
            workflow: task.workflow.clone(),
            state: "incoming".into(),
            source: "lead".into(),
            generation: 1,
            filed_by: Some(task.id),
            ..Task::default()
        })?;
        self.db.event(
            Some(id),
            &format!("#{id} is in Incoming: {}. {means}", item.title),
        )?;
        Ok(Some(self.db.task(id)?))
    }

    /// Files a failure outside the project and says what the owner reads about the waiting task.
    fn file_outside(&self, task: &Task, outside: &Outside, need: Option<&str>) -> Result<String> {
        let need = need
            .map(|n| n.trim().trim_end_matches('.'))
            .filter(|n| !n.is_empty());
        let again = format!(
            "choose Try again on #{}: the check runs again, and nothing is delivered before it passes.",
            task.id
        );
        if !outside.special_environment {
            let filed = self.file(
                task,
                &outside.item,
                &format!("#{} cannot pass its check until it is solved.", task.id),
            )?;
            let filed = filed
                .map(|item| format!(" #{} {} describes it.", item.id, place(&item)))
                .unwrap_or_default();
            return Ok(format!(
                "#{task} waits: its check fails for a reason outside the project, which no change of the task can repair. What has to work again: {need}.{filed} When it works, {again}",
                task = task.id,
                need = need.unwrap_or("the place where the checks run"),
            ));
        }
        let filed = self.file(
            task,
            &outside.item,
            &format!("#{} cannot pass its check until it is delivered.", task.id),
        )?;
        self.db.set_meta(&format!("awaits:{}", task.id), "1")?;
        let next = match filed {
            Some(item) if item.state == "incoming" => format!(
                "#{id} in Incoming makes it testable: approve #{id}, and once it is delivered, {again}",
                id = item.id
            ),
            Some(item) => format!(
                "#{id} {place} makes it testable: once #{id} is delivered, {again}",
                id = item.id,
                place = place(&item)
            ),
            None => format!(
                "Nothing in Incoming or the queue makes it testable now. Once a task of yours does, or this computer has it, {again}"
            ),
        };
        Ok(format!(
            "#{task} waits: its check needs something that standard Linux does not have, so it cannot pass here. What it needs: {need}. Making it testable on standard Linux is separate work. {next}",
            task = task.id,
            need = need.unwrap_or("a special environment"),
        ))
    }

    /// The separate work a task waited for is delivered to the base branch, not to the task:
    /// before the check that waited runs again, the newest base comes in, next to what the task
    /// has done so far. Gives the failure when they conflict.
    fn bring_in_awaited(
        &self,
        task: &Task,
        step: &Step,
        repo: &Repo,
        version: &str,
    ) -> Result<Option<Outcome>> {
        let key = format!("awaits:{}", task.id);
        if self.db.meta(&key)?.is_empty() {
            return Ok(None);
        }
        self.db.set_meta(&key, "")?;
        Ok(match self.integrate_step(task, step, repo, version)? {
            Outcome::Pass => None,
            conflict => Some(conflict),
        })
    }

    /// Parks the task where it can go on: at the check or delivery whose failure lies outside,
    /// which runs again then.
    fn wait_outside(&self, task: &Task, found: i64, wait: &str) -> Result<()> {
        let attempt = Attempt::of(&self.db, task)?;
        let evidence = attempt
            .evidence_before(found)
            .filter(|s| s.state == "failed" && matches!(s.kind.as_str(), "check" | "git"));
        if let Some(evidence) = evidence {
            self.db.set(task.id, "cursor", &evidence.step)?;
        }
        let topic = self.db.topic_for(Some(task.id))?;
        self.db.post(topic, "lead", wait)?;
        self.db.transition(task.id, "blocked", wait)
    }

    fn check_step(
        &self,
        task: &Task,
        step: &Step,
        check: Check,
        repo: &Repo,
        version: &str,
    ) -> Result<Outcome> {
        repo.save(task.id)?;
        let Some(command) = &self.command(check)? else {
            return Ok(Outcome::Pass);
        };
        let tree = repo.tree()?;
        let id = self.db.start_step(&NewStep {
            task: Some(task),
            step: &step.id,
            kind: "check",
            workflow_hash: Some(version),
            command: Some(command),
            tree: Some(&tree),
            ..NewStep::default()
        })?;
        if self.passed(command, &tree)? {
            self.db
                .end_step(id, "passed", "Passed before on exactly these files.", None)?;
            return Ok(Outcome::Pass);
        }
        let attempt = Attempt::of(&self.db, task)?;
        if let Some(enough) = &step.once_reviewed
            && attempt.reviewed()
            && attempt
                .checks()
                .iter()
                .any(|run| run.step == *enough && run.state == "passed")
        {
            let sentence = "Not run yet: it runs before delivery.";
            self.db.end_step(id, "skipped", sentence, None)?;
            return Ok(Outcome::Pass);
        }
        let mut record = self.record(id, Some(task.id), &step.id)?;
        let job = Job {
            what: "the check",
            command,
            env: vec![("KTASK_MK4_BASE_COMMIT", repo.base()?)],
            writes: Vec::new(),
        };
        let ran = self.execute(Some(task), job, &mut record)?;
        match ran {
            // Nothing can be checked, so the queue stops, as it always did.
            Ran::NotStarted(why) => bail!("The check could not be started: {why}"),
            Ran::Interrupted => {
                self.db
                    .end_step(id, "interrupted", "Interrupted by the owner.", None)?;
                return Ok(Outcome::Interrupted);
            }
            Ran::Exited(0) => {
                // A pass vouches for files that the check left as they were. When it rewrote
                // some, what it tested is neither what it was given nor surely what it left.
                let (sentence, verified) = if repo.changes()?.is_empty() && repo.tree()? == tree {
                    ("", Some(tree.as_str()))
                } else {
                    ("Passed, but changed files while it ran.", None)
                };
                self.db.pass_check(id, sentence, verified)?;
                return Ok(Outcome::Pass);
            }
            _ => {}
        }
        let log = std::fs::read_to_string(record.dir.join("log.txt"))?;
        let sentence = self.failure(command, ran, &log);
        self.db.end_step(id, "failed", &sentence, None)?;
        Ok(Outcome::Fail(format!(
            "The check {sentence}\n\nThe end of its output:\n\n```\n{}\n```\n\nThe complete output is in {}.",
            text::tail(&log, 120, 10_000),
            record.dir.join("log.txt").display()
        )))
    }

    /// The project's command for a check, if it has one. Read anew, so that the owner can set
    /// one for work that waits for it, without a restart.
    pub fn command(&self, check: Check) -> Result<Option<String>> {
        let project = self.project.home.project(&self.project.name)?;
        Ok(match check {
            Check::Focused => project.settings.checks.focused,
            Check::Full => project.settings.checks.full,
        })
    }

    /// Whether this check command has passed on exactly these files. It decides both whether to
    /// run it again and whether the files may be delivered.
    fn passed(&self, command: &str, tree: &str) -> Result<bool> {
        Ok(self.db.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM steps WHERE command=?1 AND verified_tree=?2)",
            [command, tree],
            |r| r.get(0),
        )?)
    }

    fn git_step(&self, task: &Task, step: &Step, git: Git, version: &str) -> Result<i64> {
        self.db.start_step(&NewStep {
            task: Some(task),
            step: &step.id,
            kind: "git",
            git: Some(git),
            workflow_hash: Some(version),
            ..NewStep::default()
        })
    }

    fn integrate_step(
        &self,
        task: &Task,
        step: &Step,
        repo: &Repo,
        version: &str,
    ) -> Result<Outcome> {
        let id = self.git_step(task, step, Git::Integrate, version)?;
        let markers = repo.markers()?;
        let (sentence, files) = if markers.is_empty() {
            repo.save(task.id)?;
            match repo.integrate()? {
                None => {
                    self.db.end_step(id, "passed", "", None)?;
                    return Ok(Outcome::Pass);
                }
                Some(files) => (
                    "Newer work on the base branch conflicts with this change.",
                    files,
                ),
            }
        } else {
            ("Conflict markers are still in the files.", markers)
        };
        self.db.end_step(id, "failed", sentence, None)?;
        Ok(Outcome::Fail(format!(
            "{sentence} Resolve the conflict markers so that both changes work. Do not commit. The files:\n{files}"
        )))
    }

    fn deliver_step(
        &self,
        task: &Task,
        step: &Step,
        repo: &Repo,
        version: &str,
    ) -> Result<Outcome> {
        let id = self.git_step(task, step, Git::Deliver, version)?;
        let (message, said) = self.commit_message(task, "")?;
        // What a check or anything else left behind becomes part of the work here.
        let left = repo.changes()?;
        repo.save(task.id)?;
        let change = repo.change_in(&self.project.settings.protected)?;
        if !change.is_empty() && self.db.meta(&format!("approved:{}", task.id))? != hash(&change) {
            self.record(id, Some(task.id), &step.id)?.log(&change)?;
            self.db
                .set_meta(&format!("asked:{}", task.id), &hash(&change))?;
            self.db.end_step(
                id,
                "interrupted",
                "Changes protected files, so it waits for your approval.",
                None,
            )?;
            let files = change.split("\n\n").next().unwrap_or_default();
            return Ok(Outcome::Blocked(format!(
                "The work is finished, but it changes files that you protect:\n\n{files}\n\nThe log of the {} step shows the exact change. Approve it, or write here what should happen instead.",
                step.id
            )));
        }
        let full = self.command(Check::Full)?;
        // Whatever the workflow ran or left for later: only checked files are published. A
        // short check alone never delivers; a project without any check has nothing to ask.
        let checked = |tree: &str| match &full {
            Some(command) => self.passed(command, tree),
            None => Ok(self.command(Check::Focused)?.is_none()),
        };
        match repo.deliver(&message, checked) {
            Ok(Delivered::Commit(commit)) => {
                self.db.set(task.id, "delivered_commit", &commit)?;
                if task.summary.is_empty() {
                    self.deliverable(task, &said)?;
                }
                self.db.end_step(
                    id,
                    "passed",
                    &format!("Delivered as {}.", &commit[..10]),
                    None,
                )?;
                Ok(Outcome::Pass)
            }
            Ok(Delivered::Unchecked) => {
                let Some(command) = &full else {
                    let sentence = "Waits for a full check.";
                    self.db.end_step(id, "interrupted", sentence, None)?;
                    return Ok(Outcome::Blocked("The work is finished, but it is not delivered: this project has a focused check and no full check. Set full under checks in project.yaml, on Settings (it can be the same command as focused), then choose Try again.".into()));
                };
                // What commit hooks changed is still there, not committed.
                let changed = format!("{left}\n{}", repo.changes()?);
                if changed.trim().is_empty() {
                    // Nothing rewrote them: they were just never checked, so check them.
                    let sentence = "The full check has not run on these files yet.";
                    self.db.end_step(id, "interrupted", sentence, None)?;
                    return Ok(Outcome::Moved);
                }
                let sentence =
                    "These files have not passed the full check, so nothing was delivered.";
                self.db.end_step(id, "failed", sentence, None)?;
                Ok(Outcome::Fail(format!(
                    "The full check `{command}` has not passed on exactly the files to deliver. What changed after the last step, by a check or a commit hook:\n{}",
                    changed.trim()
                )))
            }
            Ok(Delivered::Moved) => {
                self.db.end_step(
                    id,
                    "interrupted",
                    "The base branch moved; the work is checked again.",
                    None,
                )?;
                Ok(Outcome::Moved)
            }
            Err(_) if shutdown::asked(&self.project.home) => {
                self.db
                    .end_step(id, "interrupted", "Interrupted by the owner.", None)?;
                Ok(Outcome::Interrupted)
            }
            Err(error) => {
                let sentence = format!("{error:#}");
                self.db.end_step(id, "failed", &sentence, None)?;
                Ok(Outcome::Fail(sentence))
            }
        }
    }
}

/// Where an item that describes separate work is now.
fn place(item: &Task) -> &'static str {
    if item.state == "incoming" {
        "in Incoming"
    } else {
        "in the queue"
    }
}

enum Entered {
    Step,
    Done,
    Failed,
    Interrupted,
}

/// What the command itself wrote into its step's log: not the command, which opens the log and
/// may take several lines, and not the program's own notes.
fn output_of<'a>(command: &str, log: &'a str) -> Vec<&'a str> {
    let opening = format!("$ {command}");
    log.strip_prefix(opening.trim_end())
        .unwrap_or(log)
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with("── "))
        .collect()
}

/// The line of a failed command's output that names a failure, if one does.
fn telling_line(output: &[&str]) -> Option<String> {
    let words = ["panicked at", "error", "failed", "failure"];
    words.iter().find_map(|word| {
        output
            .iter()
            .find(|line| line.to_lowercase().contains(word))
            .map(|line| shortened(line))
    })
}

/// A line of output, short enough to stand in a sentence.
fn shortened(line: &str) -> String {
    line.trim().chars().take(160).collect()
}
