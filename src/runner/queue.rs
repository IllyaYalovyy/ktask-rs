//! A supervisor run: its execution session, the next task in execution order, and whether
//! that task may start an attempt now.
use super::{
    Options, Workspace,
    attempt::{self, Then},
    control, cycle, escalation, evidence, process, provider,
    provider::Provider,
    queue_review,
    registration::Registration,
    reversal, sandbox, session, workspace,
};
use crate::{
    application::{
        Definition, Kind, ROLES, Service, Task, VersionedTask,
        interventions::Intervention,
        lifecycle::State,
        require,
        retention::{HousekeepingProgress, Preview, ScanProgress, contention_backoff},
        session::ExecutionSession,
    },
    instance::Paths,
    resource::PauseLimit,
    scratch::Scratch,
    storage::{Error, Result},
};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    ops::ControlFlow,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

pub fn run(service: &mut Service, paths: &Paths, options: &Options) -> Result<String> {
    let startup = Startup {
        terminal: options.terminal_startup,
        timings: RefCell::default(),
        reclaimed_scratch: Cell::default(),
    };
    let result = run_queue(service, paths, options, &startup);
    startup.flush(service);
    result
}

fn run_queue(
    service: &mut Service,
    paths: &Paths,
    options: &Options,
    startup: &Startup,
) -> Result<String> {
    let (mut registration, workspace) =
        startup.step(service, "Acquiring runner lease", |service| {
            let registration = session::notify_startup_busy(
                Registration::start(paths, service.project_id),
                options.notify,
            )?;
            let workspace = session::retry_startup_check(
                service,
                options.observed_launch.as_ref(),
                options.fixture_startup_clock,
                Workspace::for_run(service),
            );
            Ok((
                registration,
                session::notify_startup_busy(workspace, options.notify)?,
            ))
        })?;
    if let Some(request) = &options.storage_resume {
        service.require_storage_resume(&request.pause)?;
    }
    if let Some(claim) = &options.observed_launch {
        service.start_observed_launch(claim)?;
    }
    // Holding the lease proves no supervisor owns the project: a running attempt is orphaned.
    service.settle_orphan()?;
    control::finish_pending_with_workspace(service, &workspace)?;
    // Existing observed launches and storage offers must revalidate startup before consuming
    // their handoff. An explicit Run records missing setup on its own attempt instead.
    if options.storage_resume.is_some()
        || options.observed_launch.is_some() && service.launch_storage_pause()?.is_some()
    {
        session::retry_startup_check(
            service,
            options.observed_launch.as_ref(),
            options.fixture_startup_clock,
            workspace::git_identity(&workspace.root),
        )?;
    }
    let stop = process::stopped()?;
    let raising_storage = options.storage_resume.is_some();
    require_resume_ready(service, paths, &workspace, &stop, options, startup)?;
    if raising_storage {
        if let ControlFlow::Break(halt) =
            startup.step(service, "Reconciling storage allocation", |service| {
                reconcile_before_resume(service, &stop)
            })?
        {
            return Ok(halt);
        }
        if stop.load(Ordering::Relaxed) {
            return Ok(STOPPED.into());
        }
    }
    if let Some(task) = service.current_task()?
        && service
            .observer_plan_key(task.id, task.definition().number)?
            .is_some()
    {
        require(
            !task.definition().runs_checks() || !service.checks()?.is_empty(),
            "Configure at least one real check before adopting the retained repair plan",
        )?;
    }
    open_session(service, options)?;
    let generation = service
        .execution_session()?
        .map(|session| session.generation);
    registration.admitted();
    let control = startup.open(service);
    if options.observed_launch.is_none() {
        super::observer::ensure(paths);
    }
    let result = control.and_then(|()| {
        run_inner(
            service,
            paths,
            options,
            &attempt::Launch {
                paths,
                workspace: &workspace,
                stop: &stop,
                fixture_active_clock: options.fixture_active_clock,
            },
            startup,
        )
    });
    // Runs that admitted no attempt still own recovery until they release the leases.
    startup.recover_scratch(service, paths, &workspace);
    if stop.load(Ordering::Relaxed) {
        service.disable_observer()?;
    }
    let requested = settle_session(service, &result)?;
    if let Err(error) = &result
        && let Ok(Some(current)) = service.current_id()
    {
        super::ops::summarize(service, paths, current, Some(&error.to_string()), &stop);
        super::ops::tag_causes(service, paths, current, &stop);
    }
    // The control is owned by this supervisor, not the terminal that requested it.
    control::finish_pending_with_workspace(service, &workspace)?;
    if workspace.setup_problem.is_none()
        && let Err(error) = restore_owner_work(service, &workspace)
    {
        note!("Owner work remains recoverable in Git ({error})");
    }
    // Keep the lease until the final state is committed. An intervention that
    // arrived during this handoff is retained and claims the next supervisor.
    drop(workspace);
    drop(registration);
    if let Some(generation) = generation
        && let Err(error) = control::settle_pause(service, paths, generation)
    {
        note!("Pause settlement deferred ({error})");
    }
    if requested
        || service
            .execution_session()?
            .is_some_and(|s| s.state == "resume_requested")
    {
        let _ = session::continue_pending_session(service, paths);
    } else {
        match session_paused(service) {
            Ok(false) if !stop.load(Ordering::Relaxed) => {
                super::checks::archive_pending(service, paths, &stop);
                if !stop.load(Ordering::Relaxed) {
                    service.compact_retained_evidence();
                    match service.enable_incremental_vacuum() {
                        Ok(Some(freed)) => note!(
                            "storage: enabled incremental vacuum; the SQLite file shrank by {freed} bytes"
                        ),
                        Ok(None) => {}
                        Err(error) => {
                            note!("storage: incremental-vacuum conversion deferred ({error})")
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(error) => note!("Transcript recovery deferred ({error})"),
        }
    }
    // What this run filed or revised, should the observer not be watching any more.
    if !stop.load(Ordering::Relaxed)
        && let Err(error) = queue_review::request(service, paths)
    {
        note!("Planner review could not be requested: {error}");
    }
    result
}

struct Startup {
    terminal: bool,
    timings: RefCell<Vec<(i64, String)>>,
    reclaimed_scratch: Cell<bool>,
}

impl Startup {
    fn open(&self, service: &mut Service) -> Result<()> {
        if self.terminal
            && let Some(session) = service.execution_session()?
        {
            self.notify(format_args!("session {}", session.generation));
            let mut command = String::new();
            // EOF means the launcher closed its window. Its Run continues.
            std::io::stdin().read_line(&mut command)?;
            if let "pause" | "stop" = command.trim() {
                service.request_startup_control(session.generation, command.trim() == "stop")?;
            }
        }
        Ok(())
    }

    fn notify(&self, message: std::fmt::Arguments<'_>) {
        if self.terminal {
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(stdout, "{message}").and_then(|()| stdout.flush());
        }
    }

    fn step<T>(
        &self,
        service: &mut Service,
        label: &str,
        run: impl FnOnce(&mut Service) -> Result<T>,
    ) -> Result<T> {
        self.notify(format_args!("step {label}"));
        let start = Instant::now();
        let result = run(service);
        let status = if result.is_ok() { "finished" } else { "failed" };
        let message = format!(
            "Startup · {label} {status} in {} ms",
            start.elapsed().as_millis()
        );
        self.timings
            .borrow_mut()
            .push((crate::application::now_ms(), message));
        result
    }

    fn flush(&self, service: &mut Service) {
        let steps = self.timings.take();
        if let Err(error) = service.record_startup_steps(&steps) {
            note!("Could not record startup timings ({error})");
            for (_, message) in steps {
                note!("{message}");
            }
        }
    }

    fn recover_scratch(&self, service: &mut Service, paths: &Paths, workspace: &Workspace) {
        if self.reclaimed_scratch.replace(true) {
            return;
        }
        // Recover this project's evidence before reclaiming abandoned scratch.
        // Neither job is required for an attempt receipt or consumes active time.
        let _ = self.step(service, "Reclaiming scratch", |service| {
            if let Err(error) = evidence::finish(service, workspace, &paths.cache.join("workers")) {
                note!("Deferred evidence recovery could not finish ({error})");
            }
            reclaim_scratch(paths);
            Ok(())
        });
        self.flush(service);
    }
}

/// Reclaim abandoned instance runs without touching scratch with a live lease.
fn reclaim_scratch(paths: &Paths) {
    for name in ["scratch", "workers"] {
        match Scratch::reclaim(&paths.cache.join(name)) {
            Ok(count) if count > 0 => note!("scratch: reclaimed {count} abandoned {name} run(s)"),
            Ok(_) => {}
            Err(error) => note!("scratch: could not reclaim abandoned {name} runs: {error}"),
        }
    }
}

/// Refuse an explicit Resume that needs an owner decision before replacing the paused session.
fn require_resume_ready(
    service: &mut Service,
    paths: &Paths,
    workspace: &Workspace,
    stop: &AtomicBool,
    options: &Options,
    startup: &Startup,
) -> Result<()> {
    let Some(task) = service.current_task()? else {
        return Ok(());
    };
    if !options.continue_session && task.state() == State::Paused {
        require_revision_adoption(&task)?;
    }
    let Some(attempt) = task.attempts.last() else {
        return Ok(());
    };
    let Some(pause) = attempt
        .resource_pause
        .as_ref()
        .filter(|pause| pause.repeats())
    else {
        return Ok(());
    };
    if task.state() != State::Paused || attempt.revision != task.definition().number {
        return Ok(());
    }
    // Room is judged after the safe-point cleanup: reclaimed capacity resumes by itself.
    if matches!(pause.limit, PauseLimit::Storage(_)) {
        if options.storage_resume.is_some() {
            // The storage transaction checks this claim against the candidate budgets.
            return Ok(());
        }
        let _ = startup.step(service, "Reconciling storage allocation", |service| {
            reconcile_before_resume(service, stop)
        })?;
    }
    if pause.source_tree.is_some() {
        startup.step(service, "Fingerprinting working tree", |service| {
            let tree = workspace.fingerprint(&paths.cache.join("workers"))?;
            service.require_changed_cause(attempt.id, &tree)
        })
    } else {
        service.require_changed_cause(attempt.id, "")
    }
}

fn reconcile_before_resume(
    service: &mut Service,
    stop: &AtomicBool,
) -> Result<ControlFlow<String, Preview>> {
    let (storage, progress) = service.reconcile_storage()?;
    // The session's earlier pause does not apply to this new Run.
    reclaim(service, stop, |_| Ok(false), storage, progress)
}

/// Records how this run left its session; true when a continuation was requested meanwhile.
fn settle_session(service: &mut Service, result: &Result<String>) -> Result<bool> {
    let Some(session) = service.session_before_admission()? else {
        return Ok(false);
    };
    if session.state == "paused" || session.completion_stop_applied() {
        return Ok(false);
    }
    let (state, reason) = session_end(service, result)?;
    service.settle_execution_session(state, &reason)
}

/// The session state a run leaves, and why.
fn session_end(service: &mut Service, result: &Result<String>) -> Result<(&'static str, String)> {
    let current = service.current_task()?;
    let message = match result {
        Err(error) => {
            let failed = current.is_some_and(|t| t.status == "failed");
            return Ok(if failed {
                ("waiting", error.to_string())
            } else {
                ("stopped", error.to_string())
            });
        }
        Ok(message) => message.clone(),
    };
    Ok(match current {
        None => ("completed", message),
        Some(_) if service.launch_storage_pause()?.is_some() => ("waiting", message),
        Some(task) if task.status == "paused" => ("paused", message),
        Some(task)
            if task.status == "waiting"
                || task.status == "failed"
                || task.state() == State::NeedsApproval
                || message.starts_with(SETUP_ASKED)
                || task.definition().definition.kind == Kind::Human =>
        {
            ("waiting", message)
        }
        _ => ("stopped", message),
    })
}

fn run_inner(
    service: &mut Service,
    paths: &Paths,
    options: &Options,
    launch: &attempt::Launch<'_>,
    startup: &Startup,
) -> Result<String> {
    let workspace = launch.workspace;
    let stop = launch.stop;
    let mut expected = options
        .storage_resume
        .as_ref()
        .map(|request| request.pause.task);
    let mut notified = false;
    // The launcher is told once that the run has begun.
    let mut announced = false;
    // The revision this run has already had checked against earlier decisions.
    let mut checked = None;
    // Only a run the owner started skips a provider-limit wait; continuations honour it.
    let mut owner_start = !options.continue_session;
    let mut unrecorded_start = owner_start && !options.restarted;
    // Set by a failure: the next attempt is the supervisor's own repair. A replanned task's
    // is too, whenever it is current again (after any inserted prerequisites).
    let mut repairing = false;
    let mut observed_target = options.observed_launch.as_ref().map(|claim| VersionedTask {
        id: claim.task,
        version: claim.version,
    });
    loop {
        if let Some(halt) = halted(service, stop)? {
            return Ok(halt);
        }
        if std::mem::take(&mut owner_start) {
            service.end_limit_wait()?;
        }
        let Some(task) = current_for_launch(service, expected)? else {
            // Also run housekeeping after the last task closes.
            service.reconcile_storage()?;
            return Ok("Queue complete".into());
        };
        // A run that has started nothing tries the replies again before it can stop on a
        // question; afterwards each boundary between tasks does. Current asks only once
        // every unfinished task does.
        if !notified && task.escalation.is_some() && act_on_replies(service, paths, stop) {
            continue;
        }
        let observed_opening = options
            .observed_launch
            .as_ref()
            .filter(|_| observed_target.is_some());
        if let Some(target) = observed_target {
            require(
                task.id == target.id && task.version == target.version,
                "Current task changed after the observer reserved its launch",
            )?;
        }
        let start = std::mem::take(&mut unrecorded_start)
            .then(|| Intervention::start(task.state()))
            .flatten();
        if let Some(stopped) = admit(service, &task, notified)? {
            return Ok(stopped);
        }
        let capacity = |service: &mut Service| check_launch_capacity(service, stop, task.id);
        let halt = if !notified {
            startup.step(service, "Reconciling storage allocation", capacity)?
        } else {
            capacity(service)?
        };
        if let Some(halt) = halt {
            if let Some(control) = halted(service, stop)? {
                return Ok(control);
            }
            if let Some(start) = start {
                service.record_start(task.id, start)?;
            }
            service.await_owner(task.id)?;
            return Ok(halt);
        }
        let preflight =
            |service: &mut Service| attempt::setup_already_asked(service, workspace, &task);
        let asking = if !notified {
            startup.step(service, "Checking preflight", preflight)?
        } else {
            preflight(service)?
        };
        if let Some(asking) = asking {
            if !notified && act_on_replies(service, paths, stop) {
                // The revised task may be current now: it is the one this run starts.
                unrecorded_start = start.is_some();
                observed_target = None;
                continue;
            }
            return Ok(format!(
                "{SETUP_ASKED}: reply to task #{asking}; no other task can run until the project setup is fixed"
            ));
        }
        // Before the revision is adopted: a changed task is read and admitted again.
        let revision = (task.id, task.definition().number);
        if checked != Some(revision) && reversal::needed_before_start(service, &task)? {
            checked = Some(revision);
            // CLI launchers have a bounded wait. A terminal can keep showing
            // which prerequisite is running until an attempt is recorded.
            if !startup.terminal {
                announce(service, options, &mut announced, task.id)?;
            }
            let changed =
                startup.step(service, "Checking earlier project decisions", |service| {
                    reversal::before_start(service, paths, &workspace.root, task.id, |service| {
                        !stop.load(Ordering::Relaxed) && !session_paused(service).unwrap_or(false)
                    })
                })?;
            if changed {
                observed_target = None;
            }
            unrecorded_start = start.is_some();
            continue;
        }
        let (task, revised) = adopt_revision(service, task)?;
        require_expected_task(expected, Some(&task))?;
        // Incomplete approved revisions need an edit before the storage layer can
        // open an attempt. Allow the owner to fix them directly from Pending.
        session::retry_startup_check(
            service,
            observed_opening,
            options.fixture_startup_clock,
            configured_models(&task.definition().definition),
        )?;
        let repair = std::mem::take(&mut repairing)
            || continuing_failed_revision(&task)
                && (observed_target.is_some()
                    || service
                        .observer_plan_key(task.id, task.definition().number)?
                        .is_some());
        let inspect = |service: &mut Service| {
            if workspace.setup_problem.is_some() {
                return Ok(true);
            }
            let fresh = !repair && !revised && !retains_task_work(service, &task)?;
            if fresh {
                session::retry_startup_check(
                    service,
                    observed_opening,
                    options.fixture_startup_clock,
                    check_fresh_git(service, &workspace.root, &task),
                )?;
            }
            let clean = workspace.clean()?;
            if fresh && !clean {
                workspace.preserve_owner_work()?;
                return workspace.clean();
            }
            Ok(clean)
        };
        let clean = if !notified {
            startup.step(service, "Inspecting working tree", inspect)?
        } else {
            inspect(service)?
        };
        if let Some(halt) = halted(service, stop)? {
            return Ok(halt);
        }
        let opening = opening(service, clean, &task, revised, repair)?;
        // Before the attempt moves, so the owner's action ends the wait it answers.
        if let Some(start) = start {
            service.record_start(task.id, start)?;
        }
        let begin =
            |service: &mut Service| attempt::begin(service, workspace, &task, opening, clean);
        let begun = match if !notified {
            startup.step(service, "Recording attempt", begin)
        } else {
            begin(service)
        } {
            Ok(begun) => begun,
            // The planner revised the task or returned it to draft as this run reached it.
            Err(_) if changed(service, &task)? => continue,
            Err(error) => return halted(service, stop)?.ok_or(error),
        };
        expected = None;
        observed_target = None;
        startup.flush(service);
        announce(service, options, &mut announced, task.id)?;
        notified = true;
        startup.recover_scratch(service, paths, workspace);
        let result = attempt::run(service, launch, begun);
        super::ops::summarize(service, paths, task.id, None, stop);
        super::ops::tag_causes(service, paths, task.id, stop);
        // What ktask itself posted as the attempt ended.
        super::brief::refresh(service, paths, task.id, |_| {
            Ok(!stop.load(Ordering::Relaxed))
        });
        let next = result?;
        let between_tasks = match next {
            Then::Continue => service.current_id().is_ok_and(|id| id != Some(task.id)),
            Then::Repair => false,
            Then::Return(_) => true,
        };
        if between_tasks {
            // A reply that arrived while this task ran, or that the planner could not act on.
            act_on_replies(service, paths, stop);
        }
        match next {
            Then::Continue => {}
            Then::Repair => repairing = true,
            Then::Return(message) => return Ok(completion_stop(service)?.unwrap_or(message)),
        }
    }
}

/// Records that the queue goes on and, once, confirms the launch to whoever waits for it.
fn announce(
    service: &mut Service,
    options: &Options,
    announced: &mut bool,
    task: i64,
) -> Result<()> {
    let notify = options.notify && !std::mem::replace(announced, true);
    service.supervisor_continuing_queue_with_launch(notify.then_some(task))?;
    if notify {
        // The durable receipt always precedes confirmation to the launcher.
        // The launcher may have closed its end of this pipe already: a detached
        // runner never depends on it, so a failed notification is no failure.
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "ready").and_then(|()| stdout.flush());
        // The launcher is done with this pipe. Nothing later writes to it, and
        // the descriptor is not kept open on the launching command's behalf.
        detach_stdout();
    }
    Ok(())
}

fn changed(service: &mut Service, task: &Task) -> Result<bool> {
    Ok(service
        .task(task.id)?
        .is_some_and(|now| now.version != task.version))
}

/// The planner acts on every reply, one it failed on before included. True when a task
/// became ready.
fn act_on_replies(service: &mut Service, paths: &Paths, stop: &AtomicBool) -> bool {
    escalation::answer_replies(service, paths, escalation::Replies::All, || {
        !stop.load(Ordering::Relaxed)
    })
}

fn retains_task_work(service: &Service, task: &Task) -> Result<bool> {
    Ok(holds_own_work(task)
        || service.replan_pending(task.id)?
        || service.inherits_delivery_handoff(task.id)?)
}

fn check_fresh_git(service: &Service, root: &Path, task: &Task) -> Result<()> {
    if !service.pending_delivery_handoff(task.id)? {
        workspace::require_no_git_operation(root)?;
    }
    Ok(())
}

pub(crate) fn check_startup_git(service: &Service, root: &Path, task: &Task) -> Result<()> {
    if task.state() == State::Pending && !retains_task_work(service, task)? {
        check_fresh_git(service, root, task)?;
    }
    Ok(())
}

pub(super) fn restore_owner_work(service: &mut Service, workspace: &Workspace) -> Result<()> {
    if let Some(task) = service.current_task()?
        && (retains_task_work(service, &task)? || service.pending_delivery_handoff(task.id)?)
    {
        return Ok(());
    }
    workspace.restore_owner_changes()
}

/// A continuation joins the running queue session; any other run starts its own.
fn open_session(service: &mut Service, options: &Options) -> Result<()> {
    if let Some(request) = &options.storage_resume {
        return service.resume_with_storage_budget(&request.pause, request.value);
    }
    if options.observed_launch.is_none() && !options.continue_session {
        // The owner's Run asks again for the reviews that failed.
        service.retry_planner_reviews()?;
    }
    if options.observed_launch.is_some() {
        // The observer reservation was adopted under the leases before preflight.
        return service.clear_launch_storage_pause();
    }
    if options.continue_session {
        require(
            service
                .execution_session()?
                .is_some_and(|s| s.state == "running" && !s.completion_stop_applied()),
            "Queue session is no longer active; use Run to start again",
        )?;
        return service.clear_launch_storage_pause();
    }
    service.start_execution_session()
}

const PAUSED: &str = "Paused; no later task started";
/// The queue stopped because the next task would only ask the owner the same setup question.
const SETUP_ASKED: &str = "Waiting for your reply about the project setup";
const STOPPED: &str = "Runner stopped; no next task started";

fn session_paused(service: &Service) -> Result<bool> {
    Ok(service.execution_session()?.is_some_and(|s| {
        s.state == "paused" || s.reason == crate::application::session::STOPPED_DURING_STARTUP
    }))
}

fn completion_stop(service: &mut Service) -> Result<Option<String>> {
    Ok(service
        .session_before_admission()?
        .filter(|session| session.state == "stopped" && session.completion_stop_applied())
        .map(|session| session.reason))
}

/// Why no next task starts, checked before preparing each attempt.
fn halted(service: &mut Service, stop: &AtomicBool) -> Result<Option<String>> {
    let session = service.session_before_admission()?;
    Ok(if session.as_ref().is_some_and(|s| s.state == "paused") {
        Some(PAUSED.into())
    } else if session
        .as_ref()
        .is_some_and(|s| s.reason == crate::application::session::STOPPED_DURING_STARTUP)
    {
        Some(crate::application::session::STOPPED_DURING_STARTUP.into())
    } else if stop.load(Ordering::Relaxed) {
        Some(STOPPED.into())
    } else {
        session
            .filter(ExecutionSession::completion_stop_applied)
            .map(|s| s.reason)
    })
}

fn require_expected_task(expected: Option<i64>, task: Option<&Task>) -> Result<()> {
    require(
        expected.is_none() || task.map(|task| task.id) == expected,
        "The task waiting on storage changed before execution",
    )
}

fn current_for_launch(service: &mut Service, expected: Option<i64>) -> Result<Option<Task>> {
    let task = service.current_task()?;
    require_expected_task(expected, task.as_ref())?;
    Ok(task)
}

/// Why an eligible task still cannot launch after housekeeping.
fn check_launch_capacity(
    service: &mut Service,
    stop: &AtomicBool,
    task: i64,
) -> Result<Option<String>> {
    service.probe_launch_allocation()?;
    let mut contentions = 0;
    loop {
        if let Some(halt) = halted(service, stop)? {
            return Ok(Some(halt));
        }
        match service.scan_launch_allocation()? {
            ScanProgress::Settled => break,
            ScanProgress::Contended => contention_backoff(&mut contentions),
            ScanProgress::Visited => contentions = 0,
        }
    }
    if !service.launch_capacity_reached()? {
        return Ok(None);
    }
    // Safe point: no worker of this runner is live. The conversion also requires that no
    // other attempt, pin or reservation exists in the instance.
    if let Some(freed) = service.enable_incremental_vacuum()? {
        note!("storage: enabled incremental vacuum; the SQLite file shrank by {freed} bytes");
    }
    let (storage, cleanup_progress) = service.reconcile_storage()?;
    let storage = match reclaim(service, stop, session_paused, storage, cleanup_progress)? {
        ControlFlow::Continue(storage) => storage,
        ControlFlow::Break(halt) => return Ok(Some(halt)),
    };
    if storage.launch_capacity_reached {
        require(
            service.current_can_launch(task)?,
            "The current task changed during storage reconciliation",
        )?;
        service.record_launch_storage_pause(task, &storage)?;
        return Ok(Some(capacity_reached(&storage)));
    }
    Ok(None)
}

/// A single checkpoint is bounded, but a queued run must keep scheduling checkpoints while
/// eligible history is actually being reclaimed. Pause and stop remain responsive between
/// batches; a protected or exhausted instance settles to waiting instead of spinning.
fn reclaim(
    service: &mut Service,
    stop: &AtomicBool,
    paused: fn(&Service) -> Result<bool>,
    mut storage: Preview,
    mut cleanup_progress: HousekeepingProgress,
) -> Result<ControlFlow<String, Preview>> {
    let mut contentions = 0_u32;
    while cleanup_progress.scan != ScanProgress::Settled {
        if stop.load(Ordering::Relaxed) {
            return Ok(ControlFlow::Break(STOPPED.into()));
        }
        if paused(service)? {
            return Ok(ControlFlow::Break(PAUSED.into()));
        }
        if cleanup_progress.scan == ScanProgress::Contended {
            // Other projects can publish output throughout a scan. A fixed
            // retry count would abandon this queue even though those writers
            // will eventually finish and leave a stable accounting window.
            // Keep the wait interruptible and cap its polling rate.
            contention_backoff(&mut contentions);
        } else {
            contentions = 0;
            std::thread::yield_now();
        }
        (storage, cleanup_progress) = service.reconcile_storage()?;
    }
    if storage.launch_capacity_reached {
        if let Err(error) = service.reclaim_projects(true, |service, progress| {
            Ok(!stop.load(Ordering::Relaxed)
                && !paused(service)?
                && (progress.scan != ScanProgress::Settled || service.launch_capacity_reached()?))
        }) {
            note!("storage: capacity cleanup deferred ({error})");
        } else {
            storage = service.projected_storage()?;
        }
        if stop.load(Ordering::Relaxed) {
            return Ok(ControlFlow::Break(STOPPED.into()));
        }
        if paused(service)? {
            return Ok(ControlFlow::Break(PAUSED.into()));
        }
    }
    Ok(ControlFlow::Continue(storage))
}

pub(super) const STORAGE_RESERVE: &str = "Storage capacity reserve reached:";

fn capacity_reached(storage: &Preview) -> String {
    format!(
        "{STORAGE_RESERVE} {} of {} bytes and {} of {} files/directories projected; next eligible page has {} bytes in {} attempts; {} bytes are protected or outside this page, of which evidence of {} bytes is younger than the {}-day minimum age, {} bytes is referenced by reused checks and {} bytes belongs to open work (last reconciled SQLite {}, WAL {}, runner logs {}, evidence {}; reusable SQLite {}){}. Additional work is paused until capacity is raised, the minimum age passes or retained data is reclaimed; evidence younger than the minimum is never deleted",
        storage.allocated_bytes,
        storage.effective_max_bytes,
        storage.allocated_files,
        storage.effective_max_files,
        storage.reclaimable_bytes,
        storage.candidates.len(),
        storage.protected_bytes,
        storage.protected_by_age_bytes,
        storage.policy.days,
        storage.protected_by_reference_bytes,
        storage.protected_open_bytes,
        storage.database_bytes,
        storage.wal_bytes,
        storage.runner_log_bytes,
        storage.evidence_bytes,
        storage.reusable_database_bytes,
        storage
            .vacuum_note
            .as_ref()
            .map(|n| format!("; {n}"))
            .unwrap_or_default(),
    )
}

/// Why the queue stops before `task`, or None when it can run: Human work and approvals
/// wait for the owner, and only a state that moves forward by running is run, or this
/// runner's own provider-limit wait once the limit lifts.
fn admit(service: &Service, task: &Task, notified: bool) -> Result<Option<String>> {
    let human = task.definition().definition.kind == Kind::Human;
    // Human work and approvals hold the queue for the owner.
    service.await_owner(task.id)?;
    if notified && human {
        return Ok(Some(format!("Human task #{} needs Mark done", task.id)));
    }
    require(
        !human,
        "A Human task is done when you mark it done; there is nothing to run",
    )?;
    let state = task.state();
    // Current is a task that asks only once every unfinished task does.
    if let Some(question) = &task.escalation {
        return Ok(Some(format!(
            "Stopped: every task left asks you a question; #{} asks: {question}",
            task.id
        )));
    }
    if state == State::NeedsApproval || notified && task.definition().lifecycle != "ready" {
        return Ok(Some(format!("Stopped: task #{} needs approval", task.id)));
    }
    require_revision_adoption(task)?;
    require(
        service.current_can_launch(task.id)?,
        &format!(
            "Task #{} is {}; nothing to run",
            task.id,
            state.label().to_lowercase()
        ),
    )?;
    Ok(None)
}

fn require_revision_adoption(task: &Task) -> Result<()> {
    match task.revision_adoption_blocker() {
        Some(blocker) => Err(Error::Conflict(format!(
            "{blocker}. Stop to decide it first."
        ))),
        None => Ok(()),
    }
}

/// A task edited while paused or waiting for an answer continues in a new attempt that uses
/// the new revision, as Retry does. True when that happened.
fn adopt_revision(service: &mut Service, task: Task) -> Result<(Task, bool)> {
    if task.attempt_to_replace().is_none() {
        return Ok((task, false));
    }
    service.end_for_new_revision(VersionedTask {
        id: task.id,
        version: task.version,
    })?;
    let task = service
        .current_task()?
        .ok_or_else(|| Error::Conflict("Current task disappeared".into()))?;
    Ok((task, true))
}

fn continuing_failed_revision(task: &Task) -> bool {
    task.state() == State::Failed
        && task
            .attempts
            .last()
            .is_some_and(|attempt| attempt.revision == task.definition().number)
}

/// How the task's next attempt begins.
fn opening(
    service: &Service,
    clean: bool,
    task: &Task,
    revised: bool,
    repairing: bool,
) -> Result<cycle::Opening> {
    Ok(if repairing || service.replan_pending(task.id)? {
        cycle::Opening::Repair
    } else if revised || (task.status == "failed" && !red_start(task)) {
        cycle::Opening::Retry
    } else {
        // A task's own run, or a retry after a red start, begins from a verified green
        // state. Inserted prerequisite tasks exist to repair, so they start at once.
        cycle::Opening::Fresh {
            verify: task.origin_task_id.is_none()
                && task.definition().runs_checks()
                && service.check_before_task()?
                && clean,
        }
    })
}

/// Work whose category skips the project checks never runs them, so only a queue headed by
/// other work needs them.
pub(super) fn checks_required(service: &mut Service) -> Result<bool> {
    Ok(service
        .current_task()?
        .is_none_or(|task| task.definition().runs_checks()))
}

/// Whether the task can have uncommitted work of its own: it is paused, waiting for an
/// answer or failed after its worker started. A Pending task that was never run or was
/// Stopped (its changes stashed) and a red start have none, so edits found there belong to
/// someone else. (An inserted prerequisite inherits the repaired task's work through a
/// delivery handoff instead: `Service::inherits_delivery_handoff`.)
pub fn holds_own_work(task: &Task) -> bool {
    matches!(task.status.as_str(), "paused" | "waiting" | "running")
        || task.status == "failed" && !red_start(task)
}

/// Whether the task's last attempt failed because the checks were red before it started.
fn red_start(task: &Task) -> bool {
    task.attempts.last().is_some_and(|a| {
        a.outcome
            .as_deref()
            .is_some_and(|o| o.starts_with(crate::application::stop::BASELINE_RED))
    })
}

fn missing_model(role: &str) -> Error {
    let supported = provider::SUPPORTED;
    Error::Conflict(if role == ROLES[0] {
        format!("Configure the {role} model in Models ({supported})")
    } else {
        format!("Configure the default {role} model in Configuration ({supported})")
    })
}

fn configured_models(definition: &Definition) -> Result<()> {
    definition.models[0]
        .as_ref()
        .map(drop)
        .ok_or_else(|| missing_model(ROLES[0]))
}

/// Everything a task's definition needs before a supervisor can run it: every role names
/// a supported provider whose CLI is installed. Review, validation and remediation are the
/// project's current defaults, never the task's own.
pub(super) fn preflight(service: &Service, definition: &Definition) -> Result<()> {
    let definition = service.inheriting_oversight(definition)?;
    service.validate_definition_models(&definition)?;
    for (index, (role, model)) in ROLES.iter().zip(&definition.models).enumerate() {
        let model = model.as_ref().ok_or_else(|| missing_model(role))?;
        model.validate_for_role(role)?;
        let provider = Provider::of(model)?;
        provider.executable()?;
        if index == 0 {
            provider.writable_network(service.agent_network()?)?;
        }
    }
    sandbox::available()
}

/// Point stdout at /dev/null so a detached runner holds nothing of its launcher.
fn detach_stdout() {
    use std::os::fd::AsFd as _;
    if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
        let _ = nix::unistd::dup2_stdout(null.as_fd());
    }
}
