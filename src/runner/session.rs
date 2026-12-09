//! Continuing an execution session in a detached supervisor: after an owner's intervention,
//! when the exiting supervisor finds a recorded request, and for Run from a terminal.
use super::{
    Options, Workspace, log,
    process::WORKSPACE_BUSY,
    queue::{check_startup_git, checks_required, preflight},
    registration, workspace,
};
use crate::resource::Limit;
use crate::{
    application::{
        Service, Task, now_ms, require,
        session::{ExecutionSession, ObservedLaunch, ObservedQueueStart},
    },
    instance::Paths,
    storage::{Error, Result},
};

const STARTUP_RECHECK_MS: i64 = 60_000;
/// How long a launcher waits for its detached runner to answer.
const STARTUP_PATIENCE: Duration = Duration::from_secs(10);

/// When a startup check that failed is tried again. A fixture's startup clock stands still.
pub(super) fn startup_recheck_at(fixture_clock: bool) -> i64 {
    if fixture_clock {
        i64::MAX
    } else {
        now_ms() + STARTUP_RECHECK_MS
    }
}
use std::{
    io::{BufRead, Write},
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
    time::Duration,
};

const STARTUP_BUSY: &str = "busy";

pub fn supervisor_alive(service: &Service) -> Result<bool> {
    Ok(Workspace::supervisor_alive(&service.project_root()?)?
        || Workspace::live_lease(&service.setup_workspace()?)?.is_some())
}

/// Called after a committed reply revision, approval or Human acknowledgment. The
/// conditional state change elects one window to launch the next supervisor.
pub fn continue_after_intervention(service: &mut Service, paths: &Paths) -> Result<bool> {
    continue_session(service, paths, true)
}

/// The exiting supervisor may claim an intervention already recorded by
/// another process, but must never create a new intervention itself.
pub(crate) fn continue_pending_session(service: &mut Service, paths: &Paths) -> Result<bool> {
    continue_session(service, paths, false)
}

fn continue_session(service: &mut Service, paths: &Paths, intervention: bool) -> Result<bool> {
    let result = continue_session_inner(service, paths, intervention);
    if let Err(error) = &result {
        service.continuation_error(&format!("Continuation could not be confirmed: {error}"))?;
    }
    result
}

fn continue_session_inner(
    service: &mut Service,
    paths: &Paths,
    intervention: bool,
) -> Result<bool> {
    let Some(session) = service.session_before_admission()? else {
        return Ok(false);
    };
    if session.completion_stop_applied() {
        return Ok(false);
    }
    let can_continue = if intervention {
        matches!(
            session.state.as_str(),
            "running" | "waiting" | "resume_requested"
        )
    } else {
        session.state == "resume_requested"
    };
    if !can_continue {
        return Ok(false);
    }
    let Some(task) = service.current_task()? else {
        if intervention {
            service.complete_execution_session_if_empty()?;
        }
        return Ok(false);
    };
    if !task.definition().definition.kind.runs_ai()
        || task.definition().lifecycle != "ready"
        || !matches!(
            task.status.as_str(),
            "ready" | "failed" | "waiting" | "paused"
        )
        || task.escalation.is_some()
    {
        service.await_owner(task.id)?;
        return Ok(false);
    }
    if intervention {
        service.request_execution_continuation()?;
    }
    if supervisor_alive(service)? {
        return Ok(false);
    }
    if matches!(task.status.as_str(), "waiting" | "paused")
        && let Some(attempt) = task.attempts.last()
        && !service.supervisor_released(attempt.id)?
    {
        // A missing release event still requires explicit recovery, even after
        // an intervention from another window.
        return Ok(false);
    }
    if !service.resume_execution_session()? {
        return Ok(false);
    }
    if let Err(error) = background(service, paths, true) {
        if !supervisor_alive(service)? {
            service
                .continuation_launch_failed(&format!("Continuation could not start: {error}"))?;
        }
        return Err(error);
    }
    Ok(true)
}

/// Launch the exact supervisor executable, never a PATH-selected ktask or a rebuild target.
pub fn background(service: &mut Service, paths: &Paths, continue_session: bool) -> Result<()> {
    background_run(
        service,
        paths,
        &Options {
            continue_session,
            ..Options::default()
        },
    )
}

pub(crate) enum TerminalLaunch {
    Admitted,
    Pending,
}

pub(crate) fn background_from_terminal(
    service: &mut Service,
    paths: &Paths,
    previous: Option<&ExecutionSession>,
    restarted: bool,
) -> Result<TerminalLaunch> {
    if let Some(previous) = previous
        && let Some(launch) = terminal_queue_start(service, paths, previous)?
    {
        return Ok(launch);
    }
    let options = Options {
        restarted,
        ..Options::default()
    };
    match background_run(service, paths, &options) {
        Ok(()) => Ok(TerminalLaunch::Admitted),
        Err(error) => {
            if matches!(&error, Error::Conflict(message) if message == WORKSPACE_BUSY)
                && let Some(previous) = previous
                && let Some(launch) = terminal_queue_start(service, paths, previous)?
            {
                return Ok(launch);
            }
            Err(error)
        }
    }
}

pub(crate) fn terminal_queue_start(
    service: &Service,
    paths: &Paths,
    previous: &ExecutionSession,
) -> Result<Option<TerminalLaunch>> {
    match service.observed_queue_start(previous)? {
        Some(ObservedQueueStart::Admitted) => Ok(Some(TerminalLaunch::Admitted)),
        Some(ObservedQueueStart::Reserved)
            if registration::active(paths, service.project_id)?.is_some() =>
        {
            Ok(Some(TerminalLaunch::Pending))
        }
        Some(ObservedQueueStart::Reserved) => {
            // The child commits readiness before releasing its registration.
            Ok(matches!(
                service.observed_queue_start(previous)?,
                Some(ObservedQueueStart::Admitted)
            )
            .then_some(TerminalLaunch::Admitted))
        }
        _ => Ok(None),
    }
}

pub(super) fn background_observed(
    service: &mut Service,
    paths: &Paths,
    claim: &ObservedLaunch,
    fixture_startup_clock: bool,
) -> Result<()> {
    launch_background(
        service,
        paths,
        &Options {
            continue_session: true,
            observed_launch: Some(claim.clone()),
            fixture_startup_clock,
            ..Options::default()
        },
    )
}

pub fn background_run(service: &mut Service, paths: &Paths, options: &Options) -> Result<()> {
    if service.launch_storage_pause()?.is_some() {
        // Match the observer's preflight before attempting to join a storage continuation.
        let workspace = Workspace::acquire(&service.project_root()?)?;
        if let Some(request) = &options.storage_resume {
            service.require_storage_resume(&request.pause)?;
        }
        workspace::git_identity(&workspace.root)?;
        drop(workspace);
        check_run_environment(service)?;
    }
    launch_background(service, paths, options)
}

pub(super) fn check_observed_start(service: &mut Service, task: &Task) -> Result<()> {
    let root = service.project_root()?;
    if Workspace::common_dir(&root)?.is_some() {
        check_startup_git(service, &root, task)?;
    }
    if service.launch_storage_pause()?.is_some() {
        workspace::git_identity(&root)?;
        check_run_environment(service)?;
    }
    Ok(())
}

fn check_run_environment(service: &mut Service) -> Result<()> {
    require(
        !checks_required(service)? || !service.checks()?.is_empty(),
        "Configure an enabled check in Configuration > Checks (or CLI check-set)",
    )?;
    if let Some(task) = service.current_task()? {
        preflight(service, &task.definition().definition)?;
    }
    Ok(())
}

pub(super) fn retry_startup_check<T>(
    service: &Service,
    claim: Option<&ObservedLaunch>,
    fixture_clock: bool,
    check: Result<T>,
) -> Result<T> {
    if check.is_err()
        && let Some(claim) = claim
    {
        service.defer_observed_launch(claim, startup_recheck_at(fixture_clock))?;
    }
    check
}

/// The detached child's stderr shares the project's log. Report lease contention
/// on its private startup pipe so another runner's output cannot obscure it.
pub(super) fn notify_startup_busy<T>(check: Result<T>, notify: bool) -> Result<T> {
    if notify && matches!(&check, Err(Error::Conflict(message)) if message == WORKSPACE_BUSY) {
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "{STARTUP_BUSY}").and_then(|()| stdout.flush());
    }
    check
}

fn launch_background(service: &mut Service, paths: &Paths, options: &Options) -> Result<()> {
    std::fs::create_dir_all(&paths.state)?;
    let log_path = paths
        .state
        .join(format!("runner-{}.log", service.project_id));
    let log_start = log::Mark::of(&log_path)?;
    let log_budget = service
        .runner_log_budget()?
        .min(service.effective_setting(Limit::RunnerLogBytes)?.value);
    let mut logger = Command::new(&paths.executable)
        .arg("__logger")
        .arg(&log_path)
        .env("KTASK_RUNNER_LOG_BYTES", log_budget.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let log_pipe = logger.stdin.take().expect("piped logger stdin");
    let mut command = Command::new(&paths.executable);
    command.arg("--project").arg(service.project_root()?);
    // The child records an explicit start as the intervention of whoever asked for it.
    if !options.continue_session {
        let actor = service.actor();
        command
            .args(["--actor-kind", actor.kind.as_str(), "--actor"])
            .arg(&actor.name);
    }
    command
        .args(["run", "--notify"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log_pipe));
    if options.continue_session {
        command.arg("--continue-session");
    }
    if options.restarted {
        command.arg("--restarted");
    }
    if let Some(claim) = &options.observed_launch {
        command
            .arg("--observed-launch")
            .arg(serde_json::to_string(claim).expect("serializable launch reservation"));
    }
    if let Some(request) = &options.storage_resume {
        let payload = serde_json::to_string(request).map_err(std::io::Error::other)?;
        command.arg("--storage-resume").arg(payload);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            drop(command);
            let _ = logger.wait();
            return Err(error.into());
        }
    };
    // Command retains its Stdio writer after spawn. Close this copy so the logger
    // sees EOF when the detached runner exits, including before startup readiness.
    drop(command);
    let output = child.stdout.take().expect("piped stdout");
    let (tx, rx) = std::sync::mpsc::channel();
    let observed = options.observed_launch.is_some();
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(output);
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let startup = line.trim();
        let ready = startup == "ready";
        if ready {
            let _ = tx.send(Ok(()));
        }
        let _ = std::io::copy(&mut reader, &mut std::io::sink());
        let status = child.wait();
        let _ = logger.wait();
        if !ready {
            if startup == STARTUP_BUSY {
                let _ = tx.send(Err(Error::Conflict(WORKSPACE_BUSY.into())));
                return;
            }
            // A declared prerequisite can stop a run before its first attempt and
            // before the usual startup notification. That is a completed handoff.
            if let Ok(status) = status {
                if status.success() {
                    let _ = tx.send(Ok(()));
                    return;
                }
                if observed && let Some(signal) = status.signal() {
                    let _ = tx.send(Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        format!("Observed runner exited before startup on signal {signal}"),
                    )
                    .into()));
                    return;
                }
            }
            // Stderr stays attached to a file so a detached runner survives its
            // launching CLI. Read bytes appended since startup, never old errors.
            let error = log::tail_since(&log_path, log_start).unwrap_or_default();
            let _ = tx.send(Err(Error::Conflict(if error.trim().is_empty() {
                format!("Runner exited before startup: {}", line.trim())
            } else {
                error
                    .trim()
                    .strip_prefix("conflict: ")
                    .unwrap_or(error.trim())
                    .to_owned()
            })));
        }
    });
    let answer = if options.fixture_startup_clock {
        rx.recv().ok()
    } else {
        rx.recv_timeout(STARTUP_PATIENCE).ok()
    };
    answer.ok_or_else(|| {
        Error::Conflict(
            "Runner startup still pending; inspect runner log before starting again".into(),
        )
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::Instance;

    #[test]
    fn a_fixture_startup_clock_never_brings_a_recheck_due() {
        assert_eq!(startup_recheck_at(true), i64::MAX);
        assert!(startup_recheck_at(false) < i64::MAX);
    }

    #[test]
    fn only_the_development_instance_has_a_fixture_startup_clock() {
        // Whatever the environment says.
        assert!(!Options::fixture_startup_clock(Instance::Production));
    }
}
