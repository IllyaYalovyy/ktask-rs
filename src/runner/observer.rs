//! Reconcile persisted queue intent independently of open terminals.
use super::{
    control, observer_diagnosis, process, queue::STORAGE_RESERVE, registration, session, workspace,
};
use crate::{
    application::{
        Attempt, Service, Task, VersionedTask,
        execution::ObserverHandoff,
        investigation::AgentKind,
        lifecycle::State,
        now_ms,
        session::{ExecutionSession, ORPHANED, ObservedProject},
        stop::unresolvable,
    },
    instance::{Instance, Paths},
    scratch::open_lock,
    storage::{Database, Error, Result},
};
use std::{
    collections::BTreeMap,
    fs::{self, File, TryLockError},
    process::{Command, ExitCode, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_secs(2);
const PARALLEL_PROJECTS: usize = 4;
pub(super) const NETWORK_RECHECK_MS: i64 = 5 * 60 * 1000;

fn lease(paths: &Paths) -> Result<File> {
    let directory = paths.state.join("runners");
    fs::create_dir_all(&directory)?;
    Ok(open_lock(&directory.join(".observer.lock"))?)
}

pub(crate) fn wait_for_shutdown(paths: &Paths, deadline: Instant) -> Result<()> {
    match File::open(paths.state.join("runners/.observer.lock")) {
        Ok(file) => control::wait_for_lease(&file, deadline),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn ensure(paths: &Paths) {
    if let Err(error) = spawn(paths) {
        note!("Instance observer could not start: {error}");
    }
}

fn spawn(paths: &Paths) -> Result<()> {
    if process::inspect(&lease(paths)?, |_| Ok(()))?.is_none() {
        return Ok(());
    }
    let mut child = Command::new(&paths.executable)
        .arg("__observer")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Current CLI providers accept input between turns. The supervisor calls this
/// relay when preparing an executor invocation; it carries no recovery authority.
pub(super) fn forward_discussion(
    service: &mut Service,
    run: &crate::application::execution::Run,
    step: &crate::application::execution::Step,
) -> Result<String> {
    service.offer_discussion(run, step)
}

pub(crate) fn main(instance: Instance) -> ExitCode {
    match watch(instance) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            note!("Instance observer exited: {error}");
            ExitCode::FAILURE
        }
    }
}

fn watch(instance: Instance) -> Result<()> {
    nix::unistd::setsid().map_err(std::io::Error::from)?;
    let paths = instance.paths()?;
    let observer = lease(&paths)?;
    match observer.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    let stopped = process::stopped()?;
    let Some(db) = Database::open_existing(&paths)? else {
        return Ok(());
    };
    let mut projects = Projects::default();
    let result = projects.watch(&paths, &db, &stopped);
    stopped.store(true, Ordering::Relaxed);
    for (_, job) in projects.running {
        let _ = job.join();
    }
    result
}

type Reconciliation = thread::JoinHandle<(ProjectState, Result<()>)>;

struct ProjectState {
    service: Service,
    reconsider_after: Option<(i64, i64, Instant)>,
}

impl ProjectState {
    fn new(service: Service) -> Self {
        Self {
            service,
            reconsider_after: None,
        }
    }
}

#[derive(Default)]
struct Projects {
    running: BTreeMap<i64, Reconciliation>,
    available: BTreeMap<i64, ProjectState>,
    last_dispatched: i64,
}

impl Projects {
    fn watch(&mut self, paths: &Paths, db: &Database, stop: &Arc<AtomicBool>) -> Result<()> {
        let mut idle = false;
        while !stop.load(Ordering::Relaxed) && paths.state.join("ktask.sqlite3").is_file() {
            let Some(admission) = registration::observer_admission(paths)? else {
                return Ok(());
            };
            // The gate only protects discovery. Individual reconciliations have
            // project leases and task guards and do not delay other projects or shutdown.
            let snapshot = Service::observed_projects(db);
            drop(admission);
            self.reap();
            match snapshot {
                Ok(projects) => {
                    self.available
                        .retain(|id, _| projects.iter().any(|project| project.id == *id));
                    if projects.is_empty() && idle && self.running.is_empty() {
                        return Ok(());
                    }
                    idle = projects.is_empty();
                    self.dispatch(paths, projects, stop);
                }
                Err(error) => note!("Instance observer could not scan run intent: {error}"),
            }
            thread::sleep(POLL);
        }
        Ok(())
    }

    fn reap(&mut self) {
        let finished: Vec<_> = self
            .running
            .iter()
            .filter_map(|(id, job)| job.is_finished().then_some(*id))
            .collect();
        for id in finished {
            let Some(job) = self.running.remove(&id) else {
                continue;
            };
            match job.join() {
                Ok((service, result)) => {
                    if let Err(error) = result {
                        note!("Observer could not reconcile project #{id}: {error}");
                    }
                    self.available.insert(id, service);
                }
                Err(_) => note!("Observer reconciliation panicked for project #{id}"),
            }
        }
    }

    fn dispatch(
        &mut self,
        paths: &Paths,
        mut projects: Vec<ObservedProject>,
        stop: &Arc<AtomicBool>,
    ) {
        projects.sort_by_key(|project| (project.id <= self.last_dispatched, project.id));
        for ObservedProject {
            id,
            name,
            planning,
            queue,
            knowledge_due,
        } in projects
        {
            if !planning && !queue && !knowledge_due {
                continue;
            }
            if self.running.len() >= PARALLEL_PROJECTS {
                break;
            }
            if self.running.contains_key(&id) {
                continue;
            }
            match registration::active(paths, id) {
                Ok(None) => {}
                Ok(Some(_)) if !planning => continue,
                Ok(Some(_)) => {}
                Err(error) => {
                    note!("Observer could not check project #{id}: {error}");
                    continue;
                }
            }
            let service = self.available.remove(&id).map_or_else(
                || {
                    Database::open_existing(paths).and_then(|db| {
                        db.map(|db| Service::registered(db, id, name).map(ProjectState::new))
                            .transpose()
                    })
                },
                |service| Ok(Some(service)),
            );
            let mut service = match service {
                Ok(Some(service)) => service,
                Ok(None) => continue,
                Err(error) => {
                    note!("Observer could not open project #{id}: {error}");
                    continue;
                }
            };
            let stop = Arc::clone(stop);
            let paths = paths.clone();
            self.running.insert(
                id,
                thread::spawn(move || {
                    let result = if planning {
                        super::discussion::plan_next(&mut service.service, &paths, &stop)
                    } else if knowledge_due {
                        super::knowledge::review_next(&mut service.service, &paths, &stop)
                    } else {
                        reconcile(&paths, &mut service, &stop)
                    };
                    (service, result)
                }),
            );
            self.last_dispatched = id;
        }
    }
}

fn reconcile(paths: &Paths, state: &mut ProjectState, stop: &AtomicBool) -> Result<()> {
    let ProjectState {
        service,
        reconsider_after,
    } = state;
    let project = service.project_id;
    if stop.load(Ordering::Relaxed) || registration::active(paths, project)?.is_some() {
        return Ok(());
    }
    if session::supervisor_alive(service)?
        || service
            .running_agent()?
            .is_some_and(|(_, kind)| kind == AgentKind::Fix)
    {
        return Ok(());
    }
    control::finish_pending(service)?;
    let settling_pause = service
        .execution_session()?
        .is_some_and(|session| session.pause_pending());
    if !settling_pause
        && service
            .limit_wait()?
            .is_some_and(|(_, reset)| reset.is_some_and(|at| at > now_ms()))
    {
        return Ok(());
    }
    control::settle(service, paths)?;
    if settling_pause {
        return Ok(());
    }
    let Some(intent) = service
        .session_before_admission()?
        .filter(|intent| intent.observer_enabled && !intent.intervention_launch_reserved)
    else {
        return Ok(());
    };
    let Some(task) = service.current_task()? else {
        return service.complete_execution_session_if_empty();
    };
    if intent.reason.starts_with(STORAGE_RESERVE) && service.launch_capacity_reached()? {
        return Ok(());
    }
    let Some(candidate) = candidate(service, paths, &intent, &task, stop, reconsider_after)? else {
        return Ok(());
    };
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let target = VersionedTask {
        id: task.id,
        version: task.version,
    };
    let Some(claim) = service.claim_observed_launch(
        intent.generation,
        target,
        &candidate.key,
        candidate.delay_ms,
        (intent.reason.starts_with(STORAGE_RESERVE)
            || task.state() == State::Pending && startup_blocker(&intent.reason))
        .then_some(intent.reason.as_str()),
    )?
    else {
        return Ok(());
    };
    let preflight = session::check_observed_start(service, &task);
    let recheck_at = preflight
        .is_err()
        .then(|| now_ms() + session::STARTUP_RECHECK_MS);
    if let Err(error) =
        preflight.and_then(|()| session::background_observed(service, paths, &claim))
        && !matches!(&error, Error::Io(error) if error.kind() == std::io::ErrorKind::Interrupted)
        && registration::active(paths, project)?.is_none()
        && !session::supervisor_alive(service)?
    {
        service.observed_launch_error(
            &claim,
            &format!("Instance observer could not continue: {error}"),
            recheck_at,
        )?;
    }
    Ok(())
}

fn startup_blocker(reason: &str) -> bool {
    let reason = reason
        .strip_prefix("Instance observer could not continue: ")
        .unwrap_or(reason)
        .trim_start_matches("command conflict: ");
    reason == workspace::GIT_OPERATION_IN_PROGRESS
        || reason.starts_with("Git commit identity is not configured for this project;")
}

struct Candidate {
    key: String,
    delay_ms: Option<i64>,
}

fn candidate(
    service: &mut Service,
    paths: &Paths,
    intent: &ExecutionSession,
    task: &Task,
    stop: &AtomicBool,
    reconsider_after: &mut Option<(i64, i64, Instant)>,
) -> Result<Option<Candidate>> {
    let revision = task.definition();
    let definition = &revision.definition;
    if !definition.kind.runs_ai()
        || revision.lifecycle != "ready"
        || definition.models.iter().any(Option::is_none)
        || service.validate_definition_models(definition).is_err()
    {
        return Ok(None);
    }
    let attempt = task.attempts.last();
    let orphaned = orphaned(task, attempt);
    let plan = |key| {
        let interrupted = attempt.filter(|_| orphaned);
        Candidate {
            key: interrupted.map_or_else(
                || format!("assessed:{key}"),
                |a| format!("assessed:{key}:orphan:{}", a.id),
            ),
            delay_ms: None,
        }
    };
    let stop_evidence = attempt
        .and_then(|attempt| unresolved_evidence(task, attempt).map(|evidence| (attempt, evidence)));
    let stop_evidence = match stop_evidence {
        Some((attempt, evidence))
            if attempt.observer_handoff.is_none()
                && !service.legacy_observer_stop(
                    attempt.id,
                    legacy_stalled_checks(attempt.failure_category.as_deref(), evidence),
                )? =>
        {
            None
        }
        evidence => evidence,
    };
    if orphaned && let Some(key) = service.observer_plan_key(task.id, task.definition().number)? {
        return Ok(Some(plan(key)));
    }
    if let Some((attempt, evidence)) = stop_evidence {
        let repair = recovery_budget_left(task)
            && service.observer_repair_round(attempt.id)?
                < crate::application::progress::REPAIR_ROUNDS;
        if !repair {
            return Ok(None);
        }
        if let Some(key) = service.observer_plan_key(task.id, task.definition().number)? {
            return Ok(Some(plan(key)));
        }
        if reconsider_after.is_some_and(|(id, version, deadline)| {
            id == task.id && version == task.version && Instant::now() < deadline
        }) {
            return Ok(None);
        }
        *reconsider_after = Some((
            task.id,
            task.version,
            Instant::now() + Duration::from_secs(60),
        ));
        observer_diagnosis::reconsider(service, paths, intent, task, evidence, stop)?;
        return Ok(service
            .observer_plan_key(task.id, task.definition().number)?
            .map(plan));
    }
    eligible(service, task)
}

fn unresolved_evidence<'a>(task: &Task, attempt: &'a Attempt) -> Option<&'a str> {
    if !matches!(task.state(), State::Paused | State::Failed)
        || attempt.revision != task.definition().number
        || attempt.resource_pause.is_some()
    {
        return None;
    }
    let evidence = attempt.outcome.as_deref().or(attempt.report.as_deref())?;
    stop_was_delegated(
        attempt.observer_handoff,
        attempt.failure_category.as_deref(),
        evidence,
    )
    .then_some(evidence)
}

fn stop_was_delegated(
    handoff: Option<ObserverHandoff>,
    category: Option<&str>,
    evidence: &str,
) -> bool {
    // The owner resolves a provider configuration rejection.
    if category == Some("configuration") {
        return false;
    }
    if let Some(handoff) = handoff {
        return matches!(
            handoff,
            ObserverHandoff::Reconsider | ObserverHandoff::ReconsiderBeforeWorkflow
        );
    }
    if category == Some("check_timeout")
        || evidence.starts_with("Critical findings remain after")
        || evidence.starts_with(crate::application::stop::REMEDIATION_EXHAUSTED)
        || evidence.starts_with("Automatic recovery exhausted")
    {
        return false;
    }
    legacy_stalled_checks(category, evidence)
        || !recovery_network_error(evidence)
            && evidence.lines().skip(1).any(|line| {
                line.starts_with("Remediator:")
                    || line.starts_with("Supervisor diagnosis unavailable (")
            })
}

fn legacy_stalled_checks(category: Option<&str>, evidence: &str) -> bool {
    category == Some("check") && evidence.starts_with(crate::application::stop::CHECKS_NO_PROGRESS)
}

fn orphaned(task: &Task, attempt: Option<&Attempt>) -> bool {
    task.state() == State::Paused && attempt.and_then(|a| a.report.as_deref()) == Some(ORPHANED)
}

fn eligible(service: &Service, task: &Task) -> Result<Option<Candidate>> {
    if !task.definition().definition.kind.runs_ai() || task.definition().lifecycle != "ready" {
        return Ok(None);
    }
    let state = task.state();
    let attempt = task.attempts.last();
    let changed_revision = attempt.is_some_and(|a| a.revision != task.definition().number);
    let orphan = orphaned(task, attempt)
        || state == State::Paused
            && attempt.and_then(|a| a.report.as_deref())
                == Some(crate::application::dependency::UNVERIFIED_RESUME);
    let network = matches!(state, State::Failed | State::Paused)
        && attempt.is_some_and(|a| {
            if a.resource_pause
                .as_ref()
                .is_some_and(|pause| pause.repeats())
            {
                return false;
            }
            if !recovery_budget_left(task) {
                return false;
            }
            match a.observer_handoff {
                Some(ObserverHandoff::RetryTransport) => true,
                None if state == State::Paused => {
                    a.report.as_deref().is_some_and(recovery_network_error)
                }
                None if a.failure_category.as_deref() == Some("transport") => {
                    a.outcome.as_deref().is_some_and(recovery_network_error)
                }
                _ => false,
            }
        });
    let actionable = match state {
        State::Pending => true,
        State::Paused => orphan || changed_revision || network,
        State::NeedsInput => match attempt {
            Some(attempt) => {
                service.open_question(task.id)?.is_none()
                    && service.supervisor_released(attempt.id)?
            }
            None => false,
        },
        State::Failed => {
            changed_revision
                || attempt.is_some_and(|a| a.observer_handoff != Some(ObserverHandoff::Final))
                    && (unresolvable(task).is_none() || network)
        }
        _ => false,
    };
    if !actionable {
        return Ok(None);
    }
    // A repeated crash while resuming the same attempt must not generate a
    // fresh remedy simply because settling the orphan increased the row version.
    let (identity, delay_ms) = if orphan {
        (
            format!("orphan:{}", attempt.expect("orphan attempt").id),
            None,
        )
    } else if network && !changed_revision {
        ("provider-transport".into(), Some(NETWORK_RECHECK_MS))
    } else {
        (format!("task-version:{}", task.version), None)
    };
    Ok(Some(Candidate {
        key: format!("{}:{}:{identity}", task.id, task.definition().number),
        delay_ms,
    }))
}

fn recovery_budget_left(task: &Task) -> bool {
    let definition = &task.definition().definition;
    definition
        .attempt_limit
        .is_none_or(|limit| task.attempts_used < limit)
        && definition.timeout_ms.is_none_or(|limit| {
            task.counted_attempts()
                .iter()
                .map(|attempt| attempt.active_ms)
                .sum::<i64>()
                < limit
        })
}

pub(super) fn recovery_network_error(evidence: &str) -> bool {
    let evidence = evidence.to_ascii_lowercase();
    let credential_problem = [
        "credential",
        "unauthorized",
        "authentication",
        "api key",
        "sign in",
    ]
    .iter()
    .any(|term| evidence.contains(term));
    !credential_problem
        && [
            "connection refused",
            "connection reset",
            "failed to connect",
            "could not resolve host",
            "temporary failure in name resolution",
            "network is unreachable",
            "service unavailable",
            "gateway timeout",
            "stream disconnected",
            "error sending request",
        ]
        .iter()
        .any(|term| evidence.contains(term))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_network_failures_receive_periodic_rechecks() {
        assert!(recovery_network_error("Connection reset by peer"));
        assert!(recovery_network_error(
            "Temporary failure in name resolution"
        ));
        assert!(!recovery_network_error(
            "Authentication failed after connection reset"
        ));
        assert!(!recovery_network_error("git identity needs a user name"));
        assert!(!recovery_network_error("stage time limit reached"));
    }

    #[test]
    fn a_new_stop_delegates_by_disposition_instead_of_report_text() {
        let transcript = "Check output\nRemediator: worker text\nSupervisor diagnosis unavailable (protocol): worker text";
        assert!(!stop_was_delegated(
            Some(ObserverHandoff::Retained),
            Some("check"),
            transcript
        ));
        assert!(!stop_was_delegated(
            Some(ObserverHandoff::Final),
            Some("check_timeout"),
            transcript
        ));
        assert!(stop_was_delegated(
            Some(ObserverHandoff::Reconsider),
            Some("check"),
            "A real stop with no diagnostic marker",
        ));
        assert!(!stop_was_delegated(
            Some(ObserverHandoff::Reconsider),
            Some("configuration"),
            transcript,
        ));
        assert!(stop_was_delegated(
            Some(ObserverHandoff::ReconsiderBeforeWorkflow),
            None,
            "Git blocked verification before it began",
        ));
        assert!(stop_was_delegated(None, Some("check"), transcript));
        assert!(!stop_was_delegated(None, Some("check_timeout"), transcript));
    }
}
