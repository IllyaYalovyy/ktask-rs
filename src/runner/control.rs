//! Owner controls that must reach a live runner: Pause, Stop and Mark done. Each stops the
//! worker and waits for its supervisor to exit before changing the task, so no worker is
//! ever left running against a task that moved on.
use super::{Workspace, queue_review, registration, supervisor_alive, workspace};
use crate::{
    application::{
        Service, Task, VersionedTask,
        lifecycle::{Action, State},
        require,
    },
    instance::Paths,
    storage::{Error, Result},
};
use std::{
    fs::File,
    path::Path,
    time::{Duration, Instant},
};

/// How long a control waits for the runner to stop its worker and exit.
pub const PATIENCE: Duration = Duration::from_secs(120);

/// Pause whatever the project's runner is doing and wait until it has exited. None when no
/// runner was running; otherwise the task it paused, if it was working on one.
pub fn pause(service: &mut Service, paths: &Paths) -> Result<Option<Option<i64>>> {
    let was_running =
        supervisor_alive(service)? || queue_review::active(paths, service.project_id)?.is_some();
    let session = service.execution_session()?;
    let deadline = Instant::now() + PATIENCE;
    if let Some(session) = session.as_ref().filter(|session| session.pause_pending()) {
        wait_for_pause_generation(service, paths, session.generation, deadline)?;
        return Ok(was_running.then_some(None));
    }
    let has_intent = session
        .as_ref()
        .is_some_and(|session| session.observer_enabled);
    if !was_running && !has_intent {
        return Ok(None);
    }
    let paused = match service.request_current_pause() {
        Ok(request) => {
            if let Some(generation) = request.generation {
                wait_for_pause_generation(service, paths, generation, deadline)?;
            } else if was_running {
                wait_for_supervisor_generation(service, None, deadline)?;
            }
            request.task
        }
        Err(Error::Conflict(_)) if was_running => {
            wait_for_supervisor_generation(
                service,
                session.map(|session| session.generation),
                deadline,
            )?;
            None
        }
        Err(error) => return Err(error),
    };
    Ok(was_running.then_some(paused))
}

/// A legacy attempt can lack a session, or finish before the owner commits Pause.
/// A replacement session now owns the workspace and is outside this request.
fn wait_for_supervisor_generation(
    service: &Service,
    generation: Option<i64>,
    deadline: Instant,
) -> Result<()> {
    wait_for_release(
        || {
            Ok(supervisor_alive(service)?
                && service
                    .execution_session()?
                    .map(|session| session.generation)
                    == generation)
        },
        deadline,
    )
}

/// Recover a pending Pause or an attempt whose runner died, preserving its work.
pub fn settle(service: &mut Service, paths: &Paths) -> Result<bool> {
    let session = service.execution_session()?;
    if let Some(session) = session.as_ref().filter(|session| session.pause_pending()) {
        return settle_pause(service, paths, session.generation);
    }
    // Only a running attempt can be orphaned.
    let current = service.current_task()?;
    if !current
        .as_ref()
        .is_some_and(|task| task.state() == State::Running)
    {
        return Ok(false);
    }
    if session.is_some_and(|session| session.observer_enabled)
        && service
            .limit_wait()?
            .is_some_and(|(_, reset)| reset.is_some_and(|at| at > crate::application::now_ms()))
    {
        return Ok(false);
    }
    if super::registration::active(paths, service.project_id)?.is_some() {
        return Ok(false);
    }
    let setup_only = match current.as_ref().and_then(|task| task.attempts.last()) {
        Some(attempt) => service.setup_only_attempt(attempt.id)?,
        None => false,
    };
    let workspace = if setup_only {
        Workspace::for_run(service)
    } else {
        Workspace::acquire(&service.project_root()?)
    };
    let Ok(_workspace) = workspace else {
        return Ok(false);
    };
    service.settle_orphan()
}

/// Serialize the receipt with startup and wait for both the supervisor and its guardian.
pub(crate) fn settle_pause(service: &mut Service, paths: &Paths, generation: i64) -> Result<bool> {
    if !pending_pause(service, generation)? {
        return Ok(false);
    }
    if queue_review::active(paths, service.project_id)?.is_some() {
        return Ok(false);
    }
    let Some(_registration) = registration::claim(paths, service.project_id)? else {
        return Ok(false);
    };
    let _workspace = match Workspace::claim_for_pause(service.project_root()?) {
        Ok(Some(workspace)) => workspace,
        Ok(None) if service.setup_workspace()?.is_dir() => match Workspace::for_run(service) {
            Ok(workspace) => workspace,
            Err(Error::Conflict(reason)) if reason == super::process::WORKSPACE_BUSY => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        },
        Ok(None) => return service.pause_settled(generation, true),
        Err(Error::Conflict(reason)) if reason == super::process::WORKSPACE_BUSY => {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    if !pending_pause(service, generation)? {
        return Ok(false);
    }
    let orphan = service.settle_orphan()?;
    Ok(service.pause_settled(generation, false)? || orphan)
}

fn pending_pause(service: &Service, generation: i64) -> Result<bool> {
    Ok(service
        .execution_session()?
        .is_some_and(|session| session.generation == generation && session.pause_pending()))
}

pub(crate) fn wait_for_pause(
    service: &mut Service,
    paths: &Paths,
    deadline: Instant,
) -> Result<()> {
    if let Some(session) = service
        .execution_session()?
        .filter(|session| session.pause_pending())
    {
        wait_for_pause_generation(service, paths, session.generation, deadline)?;
    }
    Ok(())
}

fn wait_for_pause_generation(
    service: &mut Service,
    paths: &Paths,
    generation: i64,
    deadline: Instant,
) -> Result<()> {
    wait_for_release(
        || {
            settle_pause(service, paths, generation)?;
            pending_pause(service, generation)
        },
        deadline,
    )
}

/// Recover a request left by a runner that exited before recording its receipt.
pub fn finish_pending(service: &mut Service) -> Result<bool> {
    if !service
        .pending_control()?
        .is_some_and(|control| !control.completed)
    {
        return Ok(false);
    }
    let workspace = Workspace::for_run(service)?;
    finish_pending_with_workspace(service, &workspace)
}

/// What Stop or Mark done did with the attempt's uncommitted changes.
pub struct Saved {
    /// The stash message holding them (`git stash list`), when there were any.
    pub stash: Option<String>,
}

/// Stop: the task returns to Pending, its open attempt ends and its uncommitted changes are
/// saved as a named stash, so the next Run starts from a clean tree with full limits.
pub fn stop(
    service: &mut Service,
    paths: &Paths,
    target: VersionedTask,
    reason: &str,
) -> Result<Saved> {
    stop_as(service, paths, target, Action::Stop, reason)
}

/// Stop, recorded as the owner's `action`: Stop itself, or the Restart it begins.
fn stop_as(
    service: &mut Service,
    paths: &Paths,
    target: VersionedTask,
    action: Action,
    reason: &str,
) -> Result<Saved> {
    if live_target(service, target)? {
        return defer_and_wait(service, target, action, reason);
    }
    let (target, saved) = halt(service, target)?;
    if action == Action::Restart {
        service.stop_for_restart(target, reason)?;
    } else {
        service.stop_task(target, reason)?;
    }
    if service
        .execution_session()?
        .is_some_and(|s| s.state == "stopped")
        && let Some(lease) = queue_review::active(paths, service.project_id)?
    {
        wait_for_lease(&lease, Instant::now() + PATIENCE)?;
    }
    restore_after_control(service);
    Ok(saved)
}

pub fn restart(
    service: &mut Service,
    paths: &Paths,
    target: VersionedTask,
    reason: &str,
) -> Result<Saved> {
    service.require_restart(target)?;
    stop_as(
        service,
        paths,
        target,
        Action::Restart,
        if reason.trim().is_empty() {
            "Restart requested"
        } else {
            reason
        },
    )
}

/// Mark done: the owner's judgment. A live attempt is stopped and its changes stashed first;
/// commit them before marking done to keep them in the tree.
pub fn mark_done(service: &mut Service, target: VersionedTask, reason: &str) -> Result<Saved> {
    if live_target(service, target)? {
        return defer_and_wait(service, target, Action::MarkDone, reason);
    }
    let (target, saved) = halt(service, target)?;
    service.mark_done(target, reason)?;
    restore_after_control(service);
    Ok(saved)
}

fn restore_after_control(service: &mut Service) {
    if let Ok(root) = service.project_root()
        && let Ok(workspace) = Workspace::acquire(&root)
        && let Err(error) = super::queue::restore_owner_work(service, &workspace)
    {
        note!("Owner work remains recoverable in Git ({error})");
    }
}

fn live_target(service: &mut Service, target: VersionedTask) -> Result<bool> {
    let task = service
        .task(target.id)?
        .ok_or_else(|| Error::Conflict(format!("Task #{} does not exist", target.id)))?;
    require(
        task.version == target.version,
        "Task changed elsewhere; refresh the task",
    )?;
    Ok(task.state() == State::Running && supervisor_alive(service)?)
}

fn defer_and_wait(
    service: &mut Service,
    target: VersionedTask,
    action: Action,
    reason: &str,
) -> Result<Saved> {
    service.request_control(target, action, reason)?;
    let stored = if action == Action::MarkDone {
        "done"
    } else {
        "stop"
    };
    wait_for_exit(service)?;
    // The runner normally completes this while holding the lease. If it died after the
    // request, the caller claims the released lease and completes the recorded intent.
    if service.pending_control()?.is_some_and(|c| !c.completed) {
        finish_pending(service)?;
    }
    let pending = service
        .pending_control()?
        .ok_or_else(|| Error::Conflict("Control receipt disappeared".into()))?;
    require(
        pending.completed && pending.task == target.id && pending.action == stored,
        "Control did not complete",
    )?;
    Ok(Saved {
        stash: pending.stash,
    })
}

/// Finish a durable control while no worker can mutate the checkout.
pub(crate) fn finish_pending_with_workspace(
    service: &mut Service,
    workspace: &Workspace,
) -> Result<bool> {
    let Some(control) = service.pending_control()? else {
        return Ok(false);
    };
    if control.completed {
        return Ok(false);
    }
    let task = service
        .task(control.task)?
        .ok_or_else(|| Error::Conflict("Controlled task disappeared".into()))?;
    if task.state() == State::Running
        && service
            .current_task()?
            .is_some_and(|current| current.id == task.id)
    {
        service.settle_orphan()?;
    }
    if !matches!(task.state(), State::Pending | State::Done)
        && !control.stash_checked
        && !service.setup_only_attempt(control.attempt)?
    {
        let label = format!("ktask: task #{} attempt #{}", task.id, task.attempts.len());
        let stash = if existing_stash(workspace, &label)? {
            Some(label)
        } else if service.workspace_owner_attempt()? == Some(control.attempt) {
            save_changes(&workspace.root, task.id, task.attempts.len())?
        } else {
            None
        };
        service.record_control_stash(control.attempt, stash.as_deref())?;
    }
    service.complete_control(control.attempt)?;
    Ok(true)
}

/// Stop the task's worker if one runs, then save the changes its attempt left. Returns the
/// task's version after the worker stopped: stopping it is this request's own doing.
fn halt(service: &mut Service, target: VersionedTask) -> Result<(VersionedTask, Saved)> {
    let task = examine(service, target)?;
    if !owns_changes(task.state()) {
        return Ok((target, Saved { stash: None }));
    }
    let workspace = Workspace::for_run(service)?;
    save_task_work(service, &workspace.root, task.id)
}

/// The task a control targets, at the version the caller read.
fn examine(service: &mut Service, target: VersionedTask) -> Result<Task> {
    let task = service
        .task(target.id)?
        .ok_or_else(|| Error::Conflict(format!("Task #{} does not exist", target.id)))?;
    require(
        task.version == target.version,
        "Task changed elsewhere; refresh the task",
    )?;
    Ok(task)
}

/// Whether a task in `state` can have an attempt with uncommitted work.
fn owns_changes(state: State) -> bool {
    matches!(state, State::Running | State::Paused | State::Failed)
}

/// Settles an orphaned attempt and stashes the work it owns. The caller keeps any runner
/// out of the project folder.
fn save_task_work(service: &mut Service, root: &Path, id: i64) -> Result<(VersionedTask, Saved)> {
    let task = service
        .task(id)?
        .ok_or_else(|| Error::Conflict(format!("Task #{id} does not exist")))?;
    if task.state() == State::Running
        && service
            .current_task()?
            .is_some_and(|current| current.id == task.id)
    {
        service.settle_orphan()?;
    }
    let stash = stash_attempt(service, root, id)?;
    let task = service
        .task(id)?
        .ok_or_else(|| Error::Conflict("Task disappeared while stopping".into()))?;
    Ok((
        VersionedTask {
            id: task.id,
            version: task.version,
        },
        Saved { stash },
    ))
}

/// Stashes the uncommitted work the task's latest attempt owns, under its name. The caller
/// keeps every worker out of the project folder.
pub(super) fn stash_attempt(service: &mut Service, root: &Path, id: i64) -> Result<Option<String>> {
    let task = service
        .task(id)?
        .ok_or_else(|| Error::Conflict("Task disappeared while stopping".into()))?;
    let Some(last) = task.attempts.last() else {
        return Ok(None);
    };
    // Starting or resuming another attempt transfers checkout ownership; queue edits do not.
    if service.setup_only_attempt(last.id)? || service.workspace_owner_attempt()? != Some(last.id) {
        return Ok(None);
    }
    let stash = save_changes(root, task.id, task.attempts.len())?;
    if let Some(label) = &stash {
        service.record_stash_event(task.id, last.id, label)?;
    }
    Ok(stash)
}

/// Git prefixes a named stash subject with `On <branch>: `. Compare the complete
/// message after that prefix, so a different task or attempt cannot be mistaken for it.
fn existing_stash(workspace: &Workspace, label: &str) -> Result<bool> {
    let subjects = workspace::git(&workspace.root, &["stash", "list", "--format=%gs"])?;
    let matches = subjects
        .lines()
        .filter(|subject| {
            subject
                .strip_prefix("On ")
                .and_then(|subject| subject.split_once(": "))
                .is_some_and(|(branch, message)| !branch.is_empty() && message == label)
        })
        .count();
    require(matches <= 1, "Multiple stashes match this control receipt")?;
    Ok(matches == 1)
}

fn wait_for_exit(service: &Service) -> Result<()> {
    wait_for_release(|| supervisor_alive(service), Instant::now() + PATIENCE)
}

pub(crate) fn wait_for_lease(lease: &File, deadline: Instant) -> Result<()> {
    wait_for_release(
        || Ok(super::process::inspect(lease, |_| Ok(()))?.is_none()),
        deadline,
    )
}

fn wait_for_release(mut alive: impl FnMut() -> Result<bool>, deadline: Instant) -> Result<()> {
    while alive()? {
        require(
            Instant::now() < deadline,
            "The runner has not stopped its worker after two minutes; try again",
        )?;
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Save uncommitted changes, untracked files included, as one stash named for the attempt.
fn save_changes(root: &Path, task: i64, attempt: usize) -> Result<Option<String>> {
    if workspace::is_clean(root)? {
        return Ok(None);
    }
    workspace::git_identity(root)?;
    let label = format!("ktask: task #{task} attempt #{attempt}");
    workspace::git(
        root,
        &["stash", "push", "--include-untracked", "--message", &label],
    )?;
    require(
        workspace::is_clean(root)?,
        "Some changes could not be stashed; the task was left unchanged",
    )?;
    Ok(Some(label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Database;

    #[test]
    fn earlier_pause_wait_leaves_newer_pause_pending() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let paths = Paths {
            state: root.join("state"),
            config: root.join("config"),
            cache: root.join("cache"),
            data: root.join("data"),
            runtime: root.join("runtime"),
            executable: root.join("ktask"),
        };
        let mut service = Service::open(Database::open_in(&paths.state)?, root, None)?;
        service.start_execution_session()?;
        let old = service.request_current_pause()?.generation.unwrap();

        let _registration = registration::claim(&paths, service.project_id)?.unwrap();
        service.start_execution_session()?;
        let new = service.request_current_pause()?.generation.unwrap();
        assert!(new > old);
        let pending = service.execution_session()?.unwrap();
        assert_eq!(pending.generation, new);

        wait_for_pause_generation(&mut service, &paths, old, Instant::now())?;
        let busy =
            wait_for_pause_generation(&mut service, &paths, new, Instant::now()).unwrap_err();
        assert!(matches!(busy, Error::Conflict(reason) if reason.contains("has not stopped")));
        assert!(pending.pause_pending());
        assert_eq!(service.execution_session()?, Some(pending));
        Ok(())
    }
}
