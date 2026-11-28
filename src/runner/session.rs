//! Continuing an execution session in a detached supervisor: after an owner's intervention,
//! when the exiting supervisor finds a recorded request, and for Run from a terminal.
use super::{
    Options, Workspace, log,
    queue::{checks_required, preflight},
    workspace,
};
use crate::resource::Limit;
use crate::{
    application::{Service, VersionedTask, lifecycle::State, provision::ProvisionTarget, require},
    instance::Paths,
    storage::{Error, Result},
};
use std::{
    io::BufRead,
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
    time::Duration,
};

pub fn supervisor_alive(service: &Service) -> Result<bool> {
    Workspace::supervisor_alive(&service.project_root()?)
}

/// Called after a committed answer, approval or Human acknowledgment. The
/// conditional state change elects one window to launch the next supervisor.
pub fn continue_after_intervention(service: &mut Service, paths: &Paths) -> Result<bool> {
    continue_session(service, paths, true)
}

/// After an explicit tool install, recheck only the task that originally waited.
/// A saved run-one session resumes that attempt; a queue session uses its existing
/// continuation guard. An install without a saved session never starts new work.
pub fn continue_after_provision(
    service: &mut Service,
    paths: &Paths,
    target: Option<ProvisionTarget>,
) -> Result<(bool, bool)> {
    let Some(target) = target else {
        return Ok((false, false));
    };
    if !service.provision_target_is_current(&target)? {
        return Ok((false, false));
    }
    let Some(task) = service.current_task()? else {
        return Ok((false, false));
    };
    let rechecked = service.recheck_dependencies(
        VersionedTask {
            id: task.id,
            version: task.version,
        },
        &paths.cache.join("workers"),
        &paths.executable,
        paths,
    )?;
    if !rechecked {
        return Ok((false, false));
    }
    let Some(session) = service.execution_session()? else {
        return Ok((true, false));
    };
    if Some(session.generation) != target.session_generation
        || Some(session.mode.clone()) != target.mode
    {
        return Ok((true, false));
    }
    if !matches!(session.state.as_str(), "waiting" | "resume_requested") {
        return Ok((true, false));
    }
    let resumed = match session.mode.as_str() {
        "queue" => continue_after_intervention(service, paths)?,
        "one" if !supervisor_alive(service)? => {
            background(service, paths, false, false)?;
            true
        }
        _ => false,
    };
    Ok((true, resumed))
}

/// The exiting supervisor may claim an intervention already recorded by
/// another process, but must never create a new intervention itself.
pub(super) fn continue_pending_session(service: &mut Service, paths: &Paths) -> Result<bool> {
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
    let Some(session) = service.execution_session()? else {
        return Ok(false);
    };
    if session.mode == "one" {
        if !intervention {
            return Ok(false);
        }
        service.single_intervention_resolved()?;
        return resume_answered(service, paths);
    }
    if session.mode != "queue"
        || if intervention {
            !matches!(
                session.state.as_str(),
                "running" | "waiting" | "resume_requested"
            )
        } else {
            session.state != "resume_requested"
        }
    {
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
        || service.open_question(task.id)?.is_some()
    {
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
        // an answer arrives from another window.
        return Ok(false);
    }
    if !service.resume_execution_session()? {
        return Ok(false);
    }
    if let Err(error) = background(service, paths, true, true) {
        if !supervisor_alive(service)? {
            service
                .continuation_launch_failed(&format!("Continuation could not start: {error}"))?;
        }
        return Err(error);
    }
    Ok(true)
}

/// Run one: an answer is the owner's go-ahead for the same task, so its attempt continues
/// at once. Run one still never moves on to another task.
fn resume_answered(service: &mut Service, paths: &Paths) -> Result<bool> {
    let Some(task) = service.current_task()? else {
        return Ok(false);
    };
    if task.state() != State::NeedsInput
        || service.open_question(task.id)?.is_some()
        || supervisor_alive(service)?
        || match task.attempts.last() {
            Some(attempt) => !service.supervisor_released(attempt.id)?,
            None => true,
        }
    {
        return Ok(false);
    }
    background(service, paths, false, false)?;
    Ok(true)
}

/// Launch the exact supervisor executable, never a PATH-selected ktask or a rebuild target.
pub fn background(
    service: &mut Service,
    paths: &Paths,
    queue: bool,
    continue_session: bool,
) -> Result<()> {
    background_run(
        service,
        paths,
        &Options {
            queue,
            continue_session,
            ..Options::default()
        },
    )
}

pub(super) fn background_observed(
    service: &mut Service,
    paths: &Paths,
    generation: i64,
) -> Result<()> {
    background_run(
        service,
        paths,
        &Options {
            queue: true,
            continue_session: true,
            observed_generation: Some(generation),
            ..Options::default()
        },
    )
}

pub fn background_run(service: &mut Service, paths: &Paths, options: &Options) -> Result<()> {
    let workspace = Workspace::acquire(&service.project_root()?)?;
    if let Some(request) = &options.storage_resume {
        service.require_storage_resume(&request.pause)?;
    }
    workspace::git_identity(&workspace.root)?;
    drop(workspace);
    require(
        !checks_required(service)? || !service.checks()?.is_empty(),
        "Configure an enabled check in Configuration > Checks (or CLI check-set)",
    )?;
    if let Some(task) = service.current_task()? {
        preflight(service, &task.definition().definition)?;
    }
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
    command
        .arg("--project")
        .arg(service.project_root()?)
        .args(["run", "--notify"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log_pipe));
    command.arg(if options.queue { "--queue" } else { "--one" });
    if options.continue_session {
        command.arg("--continue-session");
    }
    let observed_generation = options.observed_generation;
    if let Some(generation) = observed_generation {
        command
            .arg("--observed-generation")
            .arg(generation.to_string());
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
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(output);
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let ready = line.trim() == "ready";
        if ready {
            let _ = tx.send(Ok(()));
        }
        let _ = std::io::copy(&mut reader, &mut std::io::sink());
        let status = child.wait();
        let _ = logger.wait();
        if !ready {
            // A declared prerequisite can stop a run before its first attempt and
            // before the usual startup notification. That is a completed handoff.
            if let Ok(status) = status {
                if status.success() {
                    let _ = tx.send(Ok(()));
                    return;
                }
                if observed_generation.is_some()
                    && let Some(signal) = status.signal()
                {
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
    rx.recv_timeout(Duration::from_secs(10)).map_err(|_| {
        Error::Conflict(
            "Runner startup still pending; inspect runner log before starting again".into(),
        )
    })?
}
