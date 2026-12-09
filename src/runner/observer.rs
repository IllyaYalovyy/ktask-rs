//! Reconcile persisted queue intent independently of open terminals.
use super::{
    control,
    escalation::{self, Replies},
    observer_diagnosis, process,
    queue::STORAGE_RESERVE,
    queue_review, registration, report, session, workspace,
};
use crate::{
    application::{
        Attempt, Service, Task, VersionedTask,
        dependency::UNVERIFIED_RESUME,
        execution::ObserverHandoff,
        lifecycle::State,
        now_ms,
        session::{ExecutionSession, ORPHANED, ObservedProject, RETIRED_WAIT},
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
/// How long a waiting observer goes without looking whether it was told to stop.
const STOP_CHECK: Duration = Duration::from_millis(25);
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
    let mut projects = Projects {
        fixture_startup_clock: super::Options::fixture_startup_clock(instance),
        ..Projects::default()
    };
    let result = projects.watch(&paths, &db, &stopped);
    stopped.store(true, Ordering::Relaxed);
    for (_, job) in projects.running {
        let _ = job.join();
    }
    for (_, job) in projects.reviewing {
        let _ = job.join();
    }
    if let Some(job) = projects.writing {
        let _ = job.join();
    }
    result
}

/// Waits until the next poll is due, or less once the observer is told to stop: whoever
/// ends an instance, `ktask shutdown` included, waits for it to leave.
fn wait_for_poll(stop: &AtomicBool, mut sleep: impl FnMut(Duration)) {
    let mut left = POLL;
    while !left.is_zero() && !stop.load(Ordering::Relaxed) {
        let step = left.min(STOP_CHECK);
        sleep(step);
        left -= step;
    }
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
    /// Planner reviews, which run whether or not the project has a runner.
    reviewing: BTreeMap<i64, thread::JoinHandle<()>>,
    /// The factory report, which belongs to no project and never holds one up.
    writing: Option<thread::JoinHandle<()>>,
    available: BTreeMap<i64, ProjectState>,
    last_dispatched: i64,
    /// Whether launches run on a fixture's startup clock (`Options::fixture_startup_clock`).
    fixture_startup_clock: bool,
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
                    let reporting = self.report(paths, db, stop);
                    if projects.is_empty()
                        && idle
                        && self.running.is_empty()
                        && self.reviewing.is_empty()
                        && !reporting
                    {
                        return Ok(());
                    }
                    idle = projects.is_empty();
                    self.review(paths, &projects, stop);
                    self.dispatch(paths, projects, stop);
                }
                Err(error) => note!("Instance observer could not scan run intent: {error}"),
            }
            wait_for_poll(stop, thread::sleep);
        }
        Ok(())
    }

    /// Starts the factory report when one is due. True while one is due or being written.
    fn report(&mut self, paths: &Paths, db: &Database, stop: &Arc<AtomicBool>) -> bool {
        if self.writing.as_ref().is_some_and(|job| job.is_finished())
            && let Some(job) = self.writing.take()
        {
            let _ = job.join();
        }
        if self.writing.is_some() {
            return true;
        }
        match crate::application::factory::due(db.connection()) {
            Ok(Some(_)) => {}
            Ok(None) => return false,
            Err(error) => {
                note!("Observer could not check for a factory report: {error}");
                return false;
            }
        }
        let (paths, stop) = (paths.clone(), Arc::clone(stop));
        self.writing = Some(thread::spawn(move || {
            if let Err(error) = report::run_due(&paths, &stop) {
                note!("Observer could not write the factory report: {error}");
            }
        }));
        true
    }

    fn review(&mut self, paths: &Paths, projects: &[ObservedProject], stop: &Arc<AtomicBool>) {
        for project in projects.iter().filter(|project| project.review_due) {
            if self.reviewing.len() >= PARALLEL_PROJECTS {
                break;
            }
            let (id, name) = (project.id, project.name.clone());
            if self.reviewing.contains_key(&id) {
                continue;
            }
            let (paths, stop) = (paths.clone(), Arc::clone(stop));
            self.reviewing.insert(
                id,
                thread::spawn(move || {
                    let result = Database::open_existing(&paths).and_then(|db| {
                        let Some(db) = db else { return Ok(()) };
                        let mut service = Service::registered(db, id, name)?;
                        queue_review::review_due(&mut service, &paths, &stop)
                    });
                    if let Err(error) = result {
                        note!("Observer could not review project #{id}: {error}");
                    }
                }),
            );
        }
    }

    fn reap(&mut self) {
        self.reviewing.retain(|_, job| !job.is_finished());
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
            queue,
            knowledge_due,
            ..
        } in projects
        {
            if !queue && !knowledge_due {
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
                Ok(Some(_)) => continue,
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
            let fixture_startup_clock = self.fixture_startup_clock;
            self.running.insert(
                id,
                thread::spawn(move || {
                    let result = if knowledge_due {
                        super::knowledge::review_next(&mut service.service, &paths, &stop)
                    } else {
                        reconcile(&paths, &mut service, &stop, fixture_startup_clock)
                    };
                    (service, result)
                }),
            );
            self.last_dispatched = id;
        }
    }
}

fn reconcile(
    paths: &Paths,
    state: &mut ProjectState,
    stop: &AtomicBool,
    fixture_startup_clock: bool,
) -> Result<()> {
    let ProjectState {
        service,
        reconsider_after,
    } = state;
    let project = service.project_id;
    if stop.load(Ordering::Relaxed) || registration::active(paths, project)?.is_some() {
        return Ok(());
    }
    if session::supervisor_alive(service)? {
        return Ok(());
    }
    // A reply no other process could act on, such as one whose poster has already exited.
    if escalation::answer_replies(service, paths, Replies::Untried, || {
        !stop.load(Ordering::Relaxed)
    }) {
        session::continue_after_intervention(service, paths)?;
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
        .then(|| session::startup_recheck_at(fixture_startup_clock));
    if let Err(error) = preflight
        .and_then(|()| session::background_observed(service, paths, &claim, fixture_startup_clock))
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
    let inherited = service.inheriting_oversight(definition)?;
    if !definition.kind.runs_ai()
        || revision.lifecycle != "ready"
        || inherited.models.iter().any(Option::is_none)
        || service.validate_definition_models(&inherited).is_err()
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
    eligible(task)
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

fn eligible(task: &Task) -> Result<Option<Candidate>> {
    if !task.definition().definition.kind.runs_ai()
        || task.definition().lifecycle != "ready"
        || task.escalation.is_some()
    {
        return Ok(None);
    }
    let state = task.state();
    let attempt = task.attempts.last();
    let changed_revision = attempt.is_some_and(|a| a.revision != task.definition().number);
    let orphan = orphaned(task, attempt)
        || state == State::Paused
            && attempt
                .and_then(|a| a.report.as_deref())
                .is_some_and(|report| report == UNVERIFIED_RESUME || report == RETIRED_WAIT);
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
    fn a_waiting_observer_leaves_once_it_is_told_to_stop() {
        let stop = AtomicBool::new(false);
        let mut slept = Vec::new();
        wait_for_poll(&stop, |step| slept.push(step));
        assert_eq!(slept.iter().sum::<Duration>(), POLL);
        assert!(slept.iter().all(|step| *step <= STOP_CHECK));

        let mut steps = 0;
        wait_for_poll(&stop, |_| {
            steps += 1;
            stop.store(steps == 3, Ordering::Relaxed);
        });
        assert_eq!(steps, 3);
        wait_for_poll(&stop, |_| {
            unreachable!("a stopped observer waits no longer")
        });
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
