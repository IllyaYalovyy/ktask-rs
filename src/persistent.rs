//! The SQLite workspace: forms become application commands, then read projections reload.
//! No SQL, demo execution, or write-back of UI task objects lives here.
mod queue_review;

use crate::{
    app::{Action, EvidenceSection, Screen, View},
    application::{
        self as domain, Definition, EvidenceCursor, EvidenceSearch, ModelConfig, Service,
        VersionedTask,
        session::ExecutionSession,
        situation::{Next, Readiness, Runtime, Situation, TaskFacts},
        stats::{Scope as StatsScope, Stats},
        transfer,
    },
    backend::{Backend, EvidenceAt},
    dialog::{Dialog, DialogKind, Field, InspectBody},
    forms, lens_ui,
    presentation::{self as model, Status, Task},
    project_view::{
        self, APPROVAL, EvidencePageAt, FormChoices, before_id, control_notice, versioned,
    },
    runner::{TerminalLaunch, TerminalStartup},
};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
    time::Instant,
};

/// How often the terminal looks for changes other processes stored.
pub const REFRESH_INTERVAL: Duration = Duration::from_millis(500);

const PROJECT_DEFAULTS: &str = "Project defaults";
const APPLY_DEFAULTS: &str = "Apply current project defaults";
const CHECK_RUNS: &str = "Full-suite check runs";
const RUN_STARTED: &str = "Run started";
const QUEUE_CONTINUATION_PENDING: &str = "Queue continuation pending";
pub(crate) struct StoredWorkspace {
    pub(crate) service: Service,
    /// The stored tasks the screen's projection came from, by id.
    pub(crate) stored: BTreeMap<usize, domain::Task>,
    proposal_job:
        Option<Job<VersionedTask, Result<crate::runner::agent::BreakdownProposal, String>>>,
    queue_review: Option<queue_review::Job>,
    pending_control: Option<PendingControl>,
    startup: Option<StartingRun>,
    pending_queue_launch: Option<ExecutionSession>,
    pr_check: Option<Job<(usize, String), crate::storage::Result<domain::delivery::PrObservation>>>,
    ops_job: Option<Job<(), (crate::runner::ops::Request, crate::runner::ops::Understood)>>,
    background_jobs: Vec<Job<(), ()>>,
    /// Test synchronisation: each brief job says when its ops call has stored its result.
    briefed: Vec<std::sync::mpsc::Receiver<()>>,
    /// Shown instead of "Saved" once the saved form's change is committed.
    saved_notice: Option<String>,
    launch_issue: Option<String>,
    pub(crate) review_required: bool,
    /// Whether the last read found this project's runner registered: the current task's
    /// situation depends on it.
    runner_registered: bool,
    /// Whether the last read found the instance observer alive.
    observer_alive: bool,
}

struct Job<T, R> {
    target: T,
    cancelled: Arc<AtomicBool>,
    handle: Option<JoinHandle<R>>,
}

impl<T, R: Send + 'static> Job<T, R> {
    fn spawn(target: T, run: impl FnOnce(&AtomicBool) -> R + Send + 'static) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        Self {
            target,
            cancelled,
            handle: Some(std::thread::spawn(move || run(&stop))),
        }
    }

    fn is_finished(&self) -> bool {
        self.handle.as_ref().is_some_and(JoinHandle::is_finished)
    }

    fn join(&mut self) -> std::thread::Result<R> {
        self.handle.take().expect("job handle").join()
    }
}

impl<T, R> Drop for Job<T, R> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Stop or Mark done on a running task: the worker was asked to pause, and the control
/// completes once its runner has exited, without blocking the screen.
struct PendingControl {
    action: Action,
    id: usize,
}

struct StartingRun {
    task: i64,
    previous: Option<ExecutionSession>,
    startup: TerminalStartup,
    result: std::sync::mpsc::Receiver<Result<TerminalLaunch, String>>,
    control_requested: bool,
    ops: Option<crate::runner::ops::Order>,
}

impl StoredWorkspace {
    pub fn open(
        screen: &mut Screen,
        service: Service,
        progress: Option<&crate::startup::Progress>,
    ) -> Result<Self, String> {
        let mut workspace = Self {
            service,
            stored: BTreeMap::new(),
            proposal_job: None,
            queue_review: None,
            pending_control: None,
            startup: None,
            pending_queue_launch: None,
            pr_check: None,
            ops_job: None,
            background_jobs: Vec::new(),
            briefed: Vec::new(),
            saved_notice: None,
            launch_issue: None,
            review_required: false,
            runner_registered: false,
            observer_alive: false,
        };
        if let Some(progress) = progress {
            progress.step("Loading preferences");
        }
        workspace.load_preferences(screen)?;
        workspace.reload_with_progress(screen, progress)?;
        Ok(workspace)
    }

    fn open_readiness(&mut self, screen: &mut Screen) {
        if let Err(error) = self.reload(screen) {
            screen.readiness = Some(crate::readiness::Readiness::refresh_error(&format!(
                "Refresh failed: {error}"
            )));
            if matches!(
                screen.current_situation,
                Some(domain::situation::Situation::Ready)
            ) {
                screen.current_situation = Some(domain::situation::Situation::Queued);
            }
        }
        screen.dialog = Some(project_view::readiness_dialog(
            screen,
            self.launch_issue.as_deref(),
        ));
    }

    pub(crate) fn reload(&mut self, screen: &mut Screen) -> Result<(), String> {
        self.reload_with_progress(screen, None)
    }

    fn reload_with_progress(
        &mut self,
        screen: &mut Screen,
        progress: Option<&crate::startup::Progress>,
    ) -> Result<(), String> {
        if let Some(progress) = progress {
            progress.step("Loading queue and history");
        }
        let paths = screen.instance.paths().map_err(|error| error.to_string())?;
        let data = project_view::read(&mut self.service, &paths)?;
        let runtime = Runtime::new(
            data.runner_registered,
            data.observer_alive,
            data.session.as_ref(),
            data.launch_storage_pause.as_ref().is_some_and(|pause| {
                data.queue
                    .iter()
                    .find(|task| task.escalation.is_none())
                    .is_some_and(|task| task.id == pause.task)
            }),
        );
        self.runner_registered = data.runner_registered;
        self.observer_alive = data.observer_alive;
        self.stored = project_view::show(screen, data)?;
        let current = screen.current().map(|task| task.id);
        self.launch_issue = project_view::launch_issue(&self.service, current.map(|id| id as i64))?;
        let task = current.and_then(|id| self.stored.get(&id));
        let facts = task.map(TaskFacts::of);
        let initial = facts.map(|facts| facts.situation(runtime, &Readiness::Unknown));
        let active = initial.as_ref().filter(|s| s.next() == Next::Automatic);
        if let Some(progress) = progress {
            progress.step("Checking readiness");
        }
        let readiness = crate::readiness::inspect(&self.service, task, active);
        screen.current_situation =
            facts.map(|facts| facts.situation(runtime, &readiness.summary()));
        match (task, &screen.current_situation) {
            (Some(task), Some(situation)) => domain::explanation::Explanation::refresh(
                &mut screen.current_explanation,
                task,
                situation,
            ),
            _ => screen.current_explanation = None,
        }
        screen.readiness = Some(readiness);
        Ok(())
    }

    fn target(&self, id: usize) -> Result<VersionedTask, String> {
        self.stored
            .get(&id)
            .map(versioned)
            .ok_or_else(|| "Task no longer exists in this view".into())
    }

    fn reject_revision(&self, id: usize) -> Result<Dialog, String> {
        let task = self
            .stored
            .get(&id)
            .ok_or("Task no longer exists in this view")?;
        let mut drafts = task.pending_revisions();
        let draft = drafts.next().ok_or("No pending revision")?;
        let ready = task.ready_revision();
        let preview = model::task_text::revision_decision(draft, ready);
        let mut dialog = forms::reject_revision(
            id,
            draft.number as usize,
            ready.is_some(),
            drafts.next().map(|draft| draft.number as usize),
            &preview,
        );
        dialog.expected = Some(versioned(task));
        Ok(dialog)
    }

    fn approve_revision(&mut self, screen: &mut Screen) -> Result<(), String> {
        let task = screen.target(Action::Approve).ok_or("No selected task")?;
        let revision = task.draft().ok_or("No pending revision")?.number;
        let id = task.id;
        let current = screen.current().is_some_and(|task| task.id == id);
        // Use the version from the rendered snapshot. The transaction checks it
        // and the pending revision before making any changes.
        self.service
            .decide_revision(self.target(id)?, revision as i64, true, "Approved by owner")
            .map_err(crate::storage::Error::into_message)?;
        self.committed(screen, &format!("#{id} revision {revision} approved"));
        if current {
            self.continue_execution(screen, crate::runner::continue_after_intervention);
        }
        Ok(())
    }

    pub(crate) fn committed(&mut self, screen: &mut Screen, message: &str) {
        // The change may have added or edited a task for the planner to review.
        let requested = screen
            .instance
            .paths()
            .map_err(Into::into)
            .and_then(|paths| crate::runner::queue_review::request(&self.service, &paths));
        if let Err(error) = requested {
            screen.message(format!("{message} · planner review not requested: {error}"));
            return;
        }
        match self.reload(screen) {
            Ok(()) => screen.message(message),
            Err(error) => screen.message(format!("{message} · refresh failed: {error}")),
        }
    }

    /// Finish a Stop or Mark done that waited for the runner to stop its worker.
    fn poll_control(&mut self, screen: &mut Screen) -> bool {
        if self.pending_control.is_none() {
            return false;
        }
        if crate::runner::supervisor_alive(&self.service).unwrap_or(true) {
            return false;
        }
        if let Err(error) = crate::runner::control::finish_pending(&mut self.service) {
            self.pending_control.take();
            let _ = self.reload(screen);
            screen.message(error.to_string());
            return true;
        }
        let PendingControl { action, id } = self.pending_control.take().expect("pending");
        let result = self
            .service
            .pending_control()
            .map_err(|e| e.to_string())
            .and_then(|pending| {
                let pending = pending.ok_or_else(|| "Control receipt disappeared".to_owned())?;
                if !pending.completed || pending.task != id as i64 {
                    return Err("Control has not completed".into());
                }
                Ok(control_notice(id as i64, action, pending.stash))
            });
        match result {
            Ok(notice) => {
                self.committed(screen, &notice);
                if action == Action::Restart {
                    self.start(screen, true);
                } else if action == Action::MarkDone {
                    self.continue_execution(screen, crate::runner::continue_after_intervention);
                }
            }
            Err(error) => {
                let _ = self.reload(screen);
                screen.message(error);
            }
        }
        true
    }

    /// A committed intervention must not be presented as a failed form if starting fails.
    fn continue_execution(
        &mut self,
        screen: &mut Screen,
        continue_session: fn(&mut Service, &crate::instance::Paths) -> crate::storage::Result<bool>,
    ) {
        let result = screen
            .instance
            .paths()
            .map_err(|e| e.to_string())
            .and_then(|paths| {
                continue_session(&mut self.service, &paths).map_err(|e| e.to_string())
            });
        match result {
            // The action notice confirms the edit. The refreshed session shows
            // its progress whichever supervisor claimed the continuation.
            Ok(_) => {
                if let Err(error) = self.reload(screen) {
                    screen.message(format!("{} · refresh failed: {error}", screen.notice));
                }
            }
            Err(error) => {
                self.committed(
                    screen,
                    &format!("{} · queue waiting: {error}", screen.notice),
                );
            }
        }
    }

    /// Ops briefs a new message and the planner acts on a reply to a question while the
    /// screen stays usable; both show when they arrive. What closing the terminal cuts
    /// short, the runner or the observer completes.
    fn brief_in_background(&mut self, screen: &Screen, task: i64) -> Result<(), String> {
        let (briefed, brief_stored) = std::sync::mpsc::channel();
        if crate::sync::enabled() {
            self.briefed.push(brief_stored);
        }
        self.in_background(screen, move |service, paths, stop| {
            // The screen has no place for a storage failure; the brief stays behind and the
            // next caller tries again.
            let _ = crate::runner::brief::update(service, paths, task, |_| {
                Ok(!stop.load(Ordering::Relaxed))
            });
            let _ = briefed.send(());
            if crate::runner::escalation::answer_replies(
                service,
                paths,
                crate::runner::escalation::Replies::Untried,
                || !stop.load(Ordering::Relaxed),
            ) {
                // A refused continuation is recorded for Current to show.
                let _ = crate::runner::continue_after_intervention(service, paths);
            }
        })
    }

    /// What was just added or edited is checked against earlier decisions while the screen
    /// stays usable. What closing the terminal cuts short, the runner completes.
    fn check_reversals_in_background(&mut self, screen: &Screen) -> Result<(), String> {
        if self
            .service
            .reversal_checks_due()
            .map_err(|e| e.to_string())?
            .is_empty()
        {
            return Ok(());
        }
        self.in_background(screen, |service, paths, stop| {
            // One that cannot be checked here stays due for the runner.
            let _ = crate::runner::reversal::check_due(service, paths, |_| {
                !stop.load(Ordering::Relaxed)
            });
        })
    }

    /// A job with its own connection, stopped when the terminal closes.
    fn in_background(
        &mut self,
        screen: &Screen,
        job: impl FnOnce(&mut Service, &crate::instance::Paths, &std::sync::atomic::AtomicBool)
        + Send
        + 'static,
    ) -> Result<(), String> {
        let paths = screen.instance.paths().map_err(|e| e.to_string())?;
        let project = self.service.project_id;
        let name = self.service.project_name.clone();
        self.background_jobs.retain(|job| !job.is_finished());
        self.background_jobs.push(Job::spawn((), move |stop| {
            let Ok(Some(db)) = crate::storage::Database::open_existing(&paths) else {
                return;
            };
            let mut service = Service::for_inspection(db, project, name);
            job(&mut service, &paths, stop);
        }));
        Ok(())
    }

    fn propose_breakdown(&mut self, screen: &Screen) -> Result<Dialog, String> {
        let id = screen.selected_task().ok_or("No selected task")?.id;
        let task = self
            .service
            .task(id as i64)
            .map_err(|e| e.to_string())?
            .ok_or("Task disappeared")?;
        let definition = task.definition().definition.clone();
        let model = self.service.project_defaults().map_err(|e| e.to_string())?[0]
            .clone()
            .ok_or("Configure a planning model first")?;
        self.service
            .validate_model("planning", &model)
            .map_err(|error| error.to_string())?;
        let paths = screen.instance.paths().map_err(|e| e.to_string())?;
        let cwd = self.service.project_root().map_err(|e| e.to_string())?;
        let target = self.target(id)?;
        let version = self
            .service
            .brief_version(id as i64)
            .map_err(|e| e.to_string())?;
        let brief = self
            .service
            .brief_prompt(id as i64, version)
            .map_err(|e| e.to_string())?;
        self.proposal_job = Some(Job::spawn(target, move |stop| {
            crate::runner::agent::propose_breakdown(
                stop,
                &model,
                &definition,
                (version, &brief),
                &paths,
                &cwd,
            )
            .map_err(crate::storage::Error::into_message)
        }));
        Ok(Dialog::new(
            DialogKind::BreakdownPending,
            "Requesting breakdown proposal",
            "Planning subtasks in execution order.\nCancel stops the request and changes nothing. Timeout: 120 seconds.",
            vec![],
        ))
    }

    fn poll_proposal(&mut self, screen: &mut Screen) -> bool {
        let Some(job) = &self.proposal_job else {
            return false;
        };
        if !matches!(
            screen.dialog.as_ref().map(|d| &d.kind),
            Some(DialogKind::BreakdownPending)
        ) {
            self.proposal_job.take();
            return true;
        }
        if !job.is_finished() {
            return false;
        }
        let mut job = self.proposal_job.take().unwrap();
        let result = job
            .join()
            .unwrap_or_else(|_| Err("Breakdown worker panicked".into()));
        screen.dialog = None;
        match result {
            Ok(proposal) => screen.dialog = Some(breakdown_review(job.target, proposal)),
            Err(error) => {
                screen.message(error);
                screen.wrap_notice = true;
            }
        }
        true
    }

    /// What the jobs this workspace started have finished since the last look.
    fn poll(&mut self, screen: &mut Screen) -> bool {
        self.poll_start(screen)
            || self.poll_history_pr(screen)
            || self.poll_proposal(screen)
            || self.poll_queue_review(screen)
            || self.poll_control(screen)
            || self.poll_ops(screen)
    }

    /// The read `tick` makes every [`REFRESH_INTERVAL`]: what other processes stored, and
    /// whether the runner still lives.
    fn read_again(&mut self, screen: &mut Screen) -> bool {
        if self.startup.is_some() && screen.dialog.is_none() {
            // A planner can return a task to draft before the first attempt.
            // Refresh that handoff without reloading the project on every startup tick.
            let refreshed = self.refresh_startup_current(screen);
            screen.last_tick = Instant::now();
            return refreshed;
        }
        if let Some(dialog) = &mut screen.dialog {
            if matches!(dialog.kind, DialogKind::QueueReview { .. }) {
                screen.last_tick = Instant::now();
                return queue_review::refresh(&self.service, dialog);
            }
            if !matches!(dialog.kind, DialogKind::Discussion { .. }) {
                return false;
            }
            let refreshed = crate::discussion_ui::refresh(&self.service, dialog);
            let changed = match refreshed {
                Ok(true) => {
                    if let Err(error) = self.reload(screen)
                        && let Some(dialog) = &mut screen.dialog
                    {
                        dialog.error = error;
                    }
                    true
                }
                Ok(false) => false,
                Err(error) => {
                    dialog.error = error;
                    true
                }
            };
            screen.last_tick = Instant::now();
            return changed;
        }
        let changed = self.poll_queue_launch(screen) || self.refresh(screen);
        // A slow snapshot must not make every queued input trigger another
        // snapshot. Leave an input-processing interval after refresh finishes.
        screen.last_tick = Instant::now();
        changed
    }

    fn refresh_startup_current(&mut self, screen: &mut Screen) -> bool {
        let shown = screen.current().map(|task| task.id as i64);
        let refreshed = match self.service.current_id() {
            Ok(current) if current == shown => return false,
            Ok(_) => self.reload(screen),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = refreshed {
            screen.message(error);
        }
        true
    }

    /// Whether the screen of work whose runner is gone needs a new read: its pending pause or
    /// orphaned attempt could be settled now, or the observer started or stopped. Until then
    /// nothing shown changes, so the whole project is not read again on every refresh. A
    /// failure counts as a change: the read that follows reports it.
    fn abandoned_work_changed(&mut self, screen: &Screen) -> bool {
        let Ok(paths) = screen.instance.paths() else {
            return true;
        };
        crate::runner::registration::observer_alive(&paths).ok() != Some(self.observer_alive)
            || crate::runner::control::settle(&mut self.service, &paths).unwrap_or(true)
            || crate::runner::control::finish_pending(&mut self.service).unwrap_or(true)
    }

    /// Reload when another process changed the store; redraw while the current task lives.
    fn refresh(&mut self, screen: &mut Screen) -> bool {
        match self.service.externally_changed() {
            Ok(true) => {
                if let Err(error) = self.reload(screen) {
                    screen.message(error);
                }
            }
            Ok(false) => {
                if screen.planner_review.is_some()
                    && screen.instance.paths().is_ok_and(|paths| {
                        crate::runner::queue_review::active(&paths, self.service.project_id)
                            .is_ok_and(|lease| lease.is_none())
                    })
                {
                    screen.planner_review = None;
                    return true;
                }
                let pause_pending = screen
                    .execution_session
                    .as_ref()
                    .is_some_and(ExecutionSession::pause_pending);
                // "Starting" rests on a runner's registration, which can end without a
                // stored change, so it is read again until it settles.
                let starting = screen.current_situation == Some(Situation::Starting);
                // A runner holds its leases through its last store write, so one shown alive
                // can exit without changing anything stored.
                let runner_shown = self.runner_registered || screen.supervisor_alive == Some(true);
                if starting
                    || pause_pending
                    || runner_shown
                    || screen
                        .current()
                        .is_some_and(|t| matches!(t.status(), Status::Running | Status::Paused))
                {
                    // Nothing stored changed, so only the supervisor can have started or
                    // stopped; redraw anyway so timers and countdowns advance.
                    // The guardian can still hold the worker lease when the supervisor
                    // first disappears. Retry orphan settlement after it releases the
                    // lease even though liveness itself stays unchanged.
                    let running = screen
                        .current()
                        .is_some_and(|task| task.status() == Status::Running);
                    let registered = screen.instance.paths().is_ok_and(|paths| {
                        crate::runner::registration::active(&paths, self.service.project_id)
                            .is_ok_and(|lease| lease.is_some())
                    });
                    let alive = crate::runner::supervisor_alive(&self.service).ok();
                    let unchanged = !starting
                        && registered == self.runner_registered
                        && alive.is_some()
                        && alive == screen.supervisor_alive
                        && (alive == Some(true)
                            || !(running || pause_pending)
                            || !self.abandoned_work_changed(screen));
                    if !unchanged && let Err(error) = self.reload(screen) {
                        screen.message(error);
                    }
                    return true;
                }
                return false;
            }
            Err(error) => screen.message(error.to_string()),
        }
        true
    }

    pub(crate) fn run(&mut self, screen: &mut Screen) {
        self.start(screen, false);
    }

    fn ask_ops(&mut self, screen: &Screen, words: &str) -> Result<Dialog, String> {
        let request = crate::runner::ops::request(&mut self.service, words)
            .map_err(|error| error.to_string())?;
        let paths = screen.instance.paths().map_err(|e| e.to_string())?;
        self.ops_job = Some(Job::spawn((), move |stop| {
            let understood = request.understand(&paths, || Ok(!stop.load(Ordering::Relaxed)));
            (request, understood)
        }));
        Ok(Dialog::new(
            DialogKind::OpsPending,
            "Ops is reading the request",
            "Cancel stops it and changes nothing. Timeout: 60 seconds.",
            vec![],
        ))
    }

    fn poll_ops(&mut self, screen: &mut Screen) -> bool {
        let Some(job) = &self.ops_job else {
            return false;
        };
        if !matches!(
            screen.dialog.as_ref().map(|d| &d.kind),
            Some(DialogKind::OpsPending)
        ) {
            self.ops_job.take();
            return true;
        }
        if !job.is_finished() {
            return false;
        }
        let mut job = self.ops_job.take().expect("ops job");
        screen.dialog = None;
        let result = job
            .join()
            .map_err(|_| "Ops worker panicked".to_owned())
            .and_then(|(request, understood)| self.obey(screen, &request, understood));
        if let Err(error) = result {
            let _ = self.reload(screen);
            screen.message(error);
        }
        true
    }

    /// Carry out what ops understood with the command this screen's own control uses.
    fn obey(
        &mut self,
        screen: &mut Screen,
        request: &crate::runner::ops::Request,
        understood: crate::runner::ops::Understood,
    ) -> Result<(), String> {
        let order = crate::runner::ops::decide(&mut self.service, request, understood)
            .map_err(|error| error.to_string())?;
        self.reload(screen)?;
        let id = order.target.id as usize;
        let owner = order
            .begin(&mut self.service)
            .map_err(|error| error.to_string())?;
        if order.action != domain::lifecycle::Action::Stop {
            let error = self.start(screen, false);
            if let Some(starting) = &mut self.startup
                && starting.ops.is_none()
                && error.is_none()
            {
                self.service.set_actor(owner).map_err(|e| e.to_string())?;
                starting.ops = Some(order);
                return Ok(());
            }
            let error = error.unwrap_or_else(|| "A run is already starting".into());
            order
                .finish(&mut self.service, owner, Some(&error))
                .map_err(|e| e.to_string())?;
            return Err(error);
        }
        let done = self.control(screen, Action::Stop, id, order.target, &order.reason);
        order
            .finish(
                &mut self.service,
                owner,
                done.as_ref().err().map(String::as_str),
            )
            .map_err(|error| error.to_string())?;
        done?;
        let outcome = self
            .saved_notice
            .take()
            .unwrap_or_else(|| screen.notice.clone());
        self.committed(screen, &format!("Ops: {outcome}"));
        Ok(())
    }

    /// `restarted` marks the start that completes a Restart. Returns the refusal shown.
    fn start(&mut self, screen: &mut Screen, restarted: bool) -> Option<String> {
        if self.startup.is_some() || self.pending_queue_launch.is_some() {
            return Some("A run is already starting".into());
        }
        let Some(task) = screen.current().map(|task| task.id as i64) else {
            return Some("Queue is empty".into());
        };
        let paths = match screen.instance.paths() {
            Ok(paths) => paths,
            Err(error) => {
                let error = error.to_string();
                screen.message(error.clone());
                return Some(error);
            }
        };
        let previous = screen.execution_session.clone();
        let startup = TerminalStartup::default();
        let (answer, result) = std::sync::mpsc::channel();
        let (progress, prior) = (startup.clone(), previous.clone());
        let (project, name, actor) = (
            self.service.project_id,
            self.service.project_name.clone(),
            self.service.actor().clone(),
        );
        std::thread::spawn(move || {
            let result = (|| {
                let db = crate::storage::Database::open_existing(&paths)?.ok_or_else(|| {
                    crate::storage::Error::Conflict("Workspace disappeared".into())
                })?;
                let mut service = Service::for_inspection(db, project, name);
                service.set_actor(actor)?;
                crate::runner::background_from_terminal(
                    &mut service,
                    &paths,
                    prior.as_ref(),
                    restarted,
                    &progress,
                )
            })();
            let _ = answer.send(result.map_err(|e| e.to_string()));
        });
        self.startup = Some(StartingRun {
            task,
            previous,
            startup,
            result,
            control_requested: false,
            ops: None,
        });
        screen.terminal_startup = Some("Acquiring runner lease".into());
        screen.message("Run requested");
        None
    }

    fn poll_start(&mut self, screen: &mut Screen) -> bool {
        let Some(starting) = &self.startup else {
            return false;
        };
        let step = starting.startup.take_step();
        let result = match starting.result.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if let Some(step) = step
                    && !starting.control_requested
                {
                    screen.terminal_startup = Some(step);
                    return true;
                }
                return false;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("Runner launcher exited before reporting startup".into())
            }
        };
        let starting = self.startup.take().unwrap();
        screen.terminal_startup = None;
        let ops = starting.ops.is_some();
        if let Some(order) = starting.ops {
            let failure = result.as_ref().err().map(String::as_str).or(starting
                .control_requested
                .then_some("An owner control interrupted startup"));
            let owner = self.service.actor().clone();
            if let Err(error) = order.finish(&mut self.service, owner, failure) {
                screen.message(error.to_string());
            }
        }
        if starting.control_requested && result.is_ok() {
            let _ = self.reload(screen);
            return true;
        }
        match result {
            Ok(TerminalLaunch::Admitted) => {
                self.committed(screen, if ops { "Ops: Run started" } else { RUN_STARTED });
            }
            Ok(TerminalLaunch::Pending) => {
                self.pending_queue_launch = starting.previous;
                self.committed(screen, QUEUE_CONTINUATION_PENDING);
            }
            Err(error) => {
                let id = self
                    .service
                    .current_id()
                    .ok()
                    .flatten()
                    .unwrap_or(starting.task);
                let _ = self.service.record_launch_result(id, &error);
                let _ = self.reload(screen);
                if let Some(at) = error.find("Resume refused")
                    && let Ok(dialog) = self.raise_dialog(id as usize, Some(&error[at..]))
                {
                    screen.dialog = Some(dialog);
                }
                screen.message(error);
            }
        }
        true
    }

    fn startup_control(&mut self, screen: &mut Screen, stop: bool) {
        let Some(starting) = &mut self.startup else {
            return;
        };
        if starting.control_requested {
            return;
        }
        match starting.startup.control(&mut self.service, stop) {
            Ok(()) => {
                starting.control_requested = true;
                let requested = if stop {
                    "Stop requested"
                } else {
                    "Pause requested"
                };
                screen.terminal_startup = Some(requested.into());
                screen.message(requested);
            }
            Err(error) => screen.message(error.to_string()),
        }
    }

    fn poll_queue_launch(&mut self, screen: &mut Screen) -> bool {
        let Some(previous) = self.pending_queue_launch.as_ref() else {
            return false;
        };
        let status = screen
            .instance
            .paths()
            .map_err(|error| error.to_string())
            .and_then(|paths| {
                crate::runner::terminal_queue_start(&self.service, &paths, previous)
                    .map_err(|error| error.to_string())
            });
        let message = match status {
            Ok(Some(TerminalLaunch::Pending)) => return false,
            Ok(Some(TerminalLaunch::Admitted)) => RUN_STARTED.to_owned(),
            Ok(None) => "Queue continuation ended before a supervisor started".into(),
            Err(error) => error,
        };
        self.pending_queue_launch = None;
        if screen.notice == QUEUE_CONTINUATION_PENDING {
            self.committed(screen, &message);
        }
        true
    }

    fn pause(&mut self, screen: &Screen) -> Result<(), String> {
        match screen.current() {
            Some(task) => {
                let target = self.target(task.id)?;
                self.service
                    .request_pause(target)
                    .map_err(|error| error.to_string())?;
            }
            None => self
                .service
                .request_current_pause()
                .map_err(|error| error.to_string())
                .map(drop)?,
        }
        let alive =
            crate::runner::supervisor_alive(&self.service).map_err(|error| error.to_string())?;
        if !alive {
            let paths = screen.instance.paths().map_err(|error| error.to_string())?;
            crate::runner::control::settle(&mut self.service, &paths)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn models_form(&self, task: &Task) -> Result<Dialog, String> {
        let stored = self
            .stored
            .get(&task.id)
            .ok_or("Task no longer available")?;
        let revision = models_revision(stored);
        let model = revision.definition.executor.as_ref();
        let mut fields = vec![
            Field::text(
                "Execution provider/model",
                &model.map_or(String::new(), ModelConfig::identifier),
            ),
            Field::text(
                "Execution effort (blank = none)",
                model.and_then(|m| m.effort.as_deref()).unwrap_or(""),
            ),
        ];
        fields.extend(forms::limit_fields(
            &task.draft().unwrap_or_else(|| task.definition()).settings,
        ));
        fields.push(Field::choice(
            PROJECT_DEFAULTS,
            &["Keep task settings", APPLY_DEFAULTS],
            "Keep task settings",
        ));
        if revision.runs_checks() {
            fields.push(Field::text(
                CHECK_RUNS,
                &revision.definition.check_runs.to_string(),
            ));
        }
        let default = self.service.default_executor().unwrap_or(None);
        let mut dialog = Dialog::new(
            DialogKind::Models(task.id),
            "Task models and limits",
            &format!(
                "Use provider/model: codex/…, claude/sonnet, opencode/vendor/model; blank means unconfigured.\nReview, validation and remediation always use the project defaults.\nApply current project defaults replaces the executor setting on Save. Effective default:\n{}\nSave approves a new revision.",
                model::role_setting("Execution", default.as_ref())
            ),
            fields,
        );
        dialog.expected = Some(versioned(stored));
        dialog.field_limit = Some(7);
        Ok(dialog)
    }

    fn apply_breakdown(
        &mut self,
        screen: &mut Screen,
        dialog: &Dialog,
        proposal: &crate::runner::agent::BreakdownProposal,
    ) -> Result<bool, String> {
        let target = dialog
            .expected
            .ok_or("Missing task version; reopen the form")?;
        let paths = screen.instance.paths().map_err(|e| e.to_string())?;
        let ready = self
            .service
            .preferences(&paths.config)
            .map_err(|e| e.to_string())?
            .planner_approval
            == domain::preferences::PlannerApproval::Automatic;
        let default = self.service.default_executor().map_err(|e| e.to_string())?;
        let parent = &self
            .stored
            .get(&(target.id as usize))
            .ok_or("Task no longer available")?
            .definition()
            .definition;
        let definitions = crate::runner::agent::breakdown_definitions(proposal, default, parent);
        let ids = self
            .service
            .apply_breakdown(target, &definitions, &proposal.reason, ready)
            .map_err(|e| e.to_string())?;
        self.committed(screen, "Saved");
        screen.reveal(ids[0] as usize);
        self.check_reversals_in_background(screen)?;
        Ok(true)
    }

    fn control(
        &mut self,
        screen: &mut Screen,
        action: Action,
        id: usize,
        target: VersionedTask,
        reason: &str,
    ) -> Result<(), String> {
        let running = self
            .stored
            .get(&id)
            .is_some_and(|t| t.state() == domain::lifecycle::State::Running)
            && crate::runner::supervisor_alive(&self.service).map_err(|e| e.to_string())?;
        if running {
            if action == Action::Restart {
                self.service
                    .require_restart(target)
                    .map_err(|e| e.to_string())?;
            }
            self.service
                .request_control(
                    target,
                    match action {
                        Action::Restart => domain::lifecycle::Action::Restart,
                        Action::Stop => domain::lifecycle::Action::Stop,
                        _ => domain::lifecycle::Action::MarkDone,
                    },
                    reason,
                )
                .map_err(|e| e.to_string())?;
            self.pending_control = Some(PendingControl { action, id });
            self.saved_notice = Some(format!(
                "#{id}: stopping the worker · {} completes when it exits",
                if matches!(action, Action::Stop | Action::Restart) {
                    "Stop"
                } else {
                    "Mark done"
                }
            ));
        } else {
            let saved = if action == Action::Restart {
                crate::runner::control::restart(&mut self.service, target, reason)
            } else if action == Action::Stop {
                crate::runner::control::stop(&mut self.service, target, reason)
            } else {
                crate::runner::control::mark_done(&mut self.service, target, reason)
            }
            .map_err(|e| e.to_string())?;
            self.saved_notice = Some(control_notice(target.id, action, saved.stash));
            if action == Action::Restart {
                self.committed(screen, "Restart prepared · starting from current HEAD");
                self.start(screen, true);
                self.saved_notice = None;
            }
        }
        Ok(())
    }

    fn save_task(
        &mut self,
        screen: &mut Screen,
        dialog: &Dialog,
        id: Option<usize>,
        insert: bool,
        target: impl Fn() -> Result<VersionedTask, String>,
    ) -> Result<(), String> {
        let mut definition = if let Some(id) = id {
            self.stored
                .get(&id)
                .ok_or("Task no longer available")?
                .definition()
                .definition
                .clone()
        } else {
            Definition {
                title: String::new(),
                goal: String::new(),
                kind: domain::Kind::Ai,
                category: None,
                lenses: None,
                criteria: Vec::new(),
                executor: self.service.default_executor().map_err(|e| e.to_string())?,
                attempt_limit: Some(3),
                timeout_ms: None,
                stage_timeout_ms: None,
                check_runs: 1,
            }
        };
        definition.title = dialog.get(forms::TITLE).into();
        definition.goal = dialog.get(forms::GOAL).into();
        definition.criteria = dialog.field(forms::CHECK).criterion_lines();
        definition
            .validate_text()
            .map_err(|error| format!("Task text · {error}"))?;
        definition.kind = project_view::kind(dialog.get(forms::KIND));
        let category = dialog.get(forms::CATEGORY);
        definition.category = (category != forms::DEFAULT_CATEGORY).then(|| category.to_owned());
        if definition.kind == domain::Kind::Human && definition.category.is_some() {
            return Err("Task settings · Human tasks have no work category".into());
        }
        definition.lenses =
            lens_ui::selection(dialog).map_err(|error| format!("Task settings · {error}"))?;
        let ready = dialog.get(APPROVAL) == "Ready";
        let model = dialog.get(forms::MODEL);
        let effort = dialog.get(forms::EFFORT);
        let execution = definition.executor.take();
        let (default, pinned) = match id {
            None => (execution, None),
            Some(_) if model.is_empty() => {
                let default = self.service.default_executor().map_err(|e| e.to_string())?;
                (default, execution)
            }
            Some(_) => (None, execution),
        };
        definition.executor = forms::set_task_execution_model(default, pinned, model, effort)
            .map_err(|error| format!("Task settings · {error}"))?;
        if let Some(model) = &definition.executor {
            self.service
                .validate_model("execution", model)
                .map_err(|error| format!("Task settings · {error}"))?;
        }
        let selected = if let Some(id) = id {
            self.service
                .revise(target()?, &definition, ready)
                .map_err(|e| e.to_string())?;
            id
        } else {
            let before = if insert {
                before_id(dialog.get(forms::BEFORE))
                    .map_err(|error| format!("Task text · {error}"))?
            } else {
                None
            };
            self.service
                .create(&[definition], before, ready)
                .map_err(|e| e.to_string())?[0] as usize
        };
        screen.queue_catalog.selected = Some(selected);
        if id.is_none() {
            screen.view = View::Queue;
            screen.queue_catalog.query.clear();
        }
        Ok(())
    }

    fn save_models(
        &mut self,
        dialog: &Dialog,
        id: usize,
        target: VersionedTask,
    ) -> Result<(), String> {
        let task = self.stored.get(&id).ok_or("Task no longer available")?;
        let mut definition = models_revision(task).definition.clone();
        let apply_defaults = dialog.get(PROJECT_DEFAULTS) == APPLY_DEFAULTS;
        if !apply_defaults {
            definition.executor = ModelConfig::from_fields(
                dialog.get("Execution provider/model"),
                dialog.get("Execution effort (blank = none)"),
            )?;
        }
        definition.attempt_limit = limit(dialog.get(forms::ATTEMPT_LIMIT))?;
        definition.timeout_ms = domain::limits::parse(dialog.get(forms::TASK_TIME))?;
        definition.stage_timeout_ms = domain::limits::parse(dialog.get(forms::STAGE_TIME))?;
        if models_revision(task).runs_checks() {
            definition.check_runs = dialog
                .get(CHECK_RUNS)
                .trim()
                .parse()
                .map_err(|_| "Check runs must be positive")?;
        }
        if apply_defaults {
            let default = self.service.default_executor().map_err(|e| e.to_string())?;
            if !dialog
                .body
                .contains(&model::role_setting("Execution", default.as_ref()))
            {
                return Err("Project defaults changed; reopen Models to preview them again".into());
            }
            definition.executor = default;
        }
        self.service
            .revise(target, &definition, true)
            .map_err(|e| e.to_string())
    }

    fn export(&self, screen: &Screen, dialog: &mut Dialog) -> Result<bool, String> {
        let tasks: Vec<_> = match dialog.get(forms::SCOPE) {
            "History" => screen.history.iter().collect(),
            "All" => screen.queue.iter().chain(&screen.history).collect(),
            _ => screen.queue.iter().collect(),
        };
        let definitions = tasks
            .iter()
            .map(|t| self.stored[&t.id].definition().definition.clone())
            .collect::<Vec<_>>();
        let data = transfer::encode(&definitions).map_err(|e| e.to_string())?;
        let path = dialog.get(forms::DESTINATION).to_owned();
        if Path::new(&path).symlink_metadata().is_ok() {
            let expected = transfer::read(Path::new(&path)).map_err(|e| e.to_string())?;
            dialog.title = "Overwrite file?".into();
            dialog.body = format!("{path}\nConfirm replaces this file. Cancel keeps its contents.");
            dialog.kind = DialogKind::FileOverwrite {
                path,
                data,
                expected,
            };
            dialog.fields.clear();
            dialog.error.clear();
            return Ok(false);
        }
        transfer::export(Path::new(&path), &data, None).map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Import or export task definitions; Ok(false) shows the preview or overwrite step.
    fn transfer(&mut self, screen: &mut Screen, dialog: &mut Dialog) -> Result<bool, String> {
        match dialog.kind.clone() {
            DialogKind::Import => {
                let definitions = transfer::import(Path::new(dialog.get(forms::SOURCE)))
                    .map_err(|e| e.to_string())?;
                dialog.title = "Import preview".into();
                dialog.body = definitions
                    .iter()
                    .map(|d| format!("{} · {}", d.kind.as_str(), d.title))
                    .collect::<Vec<_>>()
                    .join("\n");
                dialog.kind = DialogKind::StoredImport(definitions);
                dialog.fields = vec![Field::text(forms::BEFORE, "")];
                dialog.focus = 0;
                dialog.error.clear();
                return Ok(false);
            }
            DialogKind::StoredImport(definitions) => {
                let ids = self
                    .service
                    .import(&definitions, before_id(dialog.get(forms::BEFORE))?)
                    .map_err(|e| e.to_string())?;
                screen.queue_catalog.selected = Some(ids[0] as usize);
                screen.queue_catalog.query.clear();
            }
            DialogKind::Export => return self.export(screen, dialog),
            DialogKind::FileOverwrite {
                path,
                data,
                expected,
            } => transfer::export(Path::new(&path), &data, Some(&expected))
                .map_err(|e| e.to_string())?,
            _ => return Err("Not an import or export form".into()),
        }
        Ok(true)
    }

    /// Apply a task form; Ok(false) keeps its next step open.
    fn execute_form(&mut self, screen: &mut Screen, dialog: &mut Dialog) -> Result<bool, String> {
        let expected = dialog.expected;
        let target = || expected.ok_or_else(|| "Missing task version; reopen the form".to_owned());
        match dialog.kind.clone() {
            DialogKind::BreakdownPending
            | DialogKind::QueueReviewPending
            | DialogKind::OpsPending => return Ok(false),
            DialogKind::Stop(id) | DialogKind::Restart(id) | DialogKind::MarkDone(id) => {
                let action = match dialog.kind {
                    DialogKind::Stop(_) => Action::Stop,
                    DialogKind::Restart(_) => Action::Restart,
                    _ => Action::MarkDone,
                };
                self.control(screen, action, id, target()?, dialog.get(forms::REASON))?
            }
            DialogKind::CancelTask(_) => self
                .service
                .cancel(target()?, dialog.get(forms::REASON))
                .map_err(|e| e.to_string())?,
            DialogKind::Supersede(_) => {
                let by = forms::task_ids(dialog.get(forms::REPLACED_BY))?
                    .into_iter()
                    .map(|id| id as i64)
                    .collect::<Vec<_>>();
                self.service
                    .supersede(target()?, &by, dialog.get(forms::REASON))
                    .map_err(|e| e.to_string())?;
            }
            DialogKind::CopyToQueue(_) => {
                let before = before_id(dialog.get(forms::COPY_BEFORE))?;
                let id = self
                    .service
                    .copy_to_queue(target()?, before)
                    .map_err(|e| e.to_string())?;
                screen.view = View::Queue;
                screen.queue_catalog.query.clear();
                screen.queue_catalog.filter = 0;
                screen.queue_catalog.selected = Some(id as usize);
                self.saved_notice = Some(format!("Copied to the queue as #{id}"));
            }
            DialogKind::Task { id, insert } => {
                self.save_task(screen, dialog, id, insert, target)?
            }
            DialogKind::Models(id) => self.save_models(dialog, id, target()?)?,
            DialogKind::Move(proposal) => {
                let (after, before) = proposal.neighbors();
                self.service
                    .move_between(target()?, after.map(|id| id as i64), before.map(|id| id as i64))
                    .map_err(|e| e.to_string())?;
            }
            DialogKind::RejectRevision { revision, .. } => self
                .service
                .decide_revision(target()?, revision as i64, false, dialog.get(forms::REJECT_REASON))
                .map_err(|e| e.to_string())?,
            DialogKind::Import
            | DialogKind::StoredImport(_)
            | DialogKind::Export
            | DialogKind::FileOverwrite { .. } => return self.transfer(screen, dialog),
            DialogKind::About
            | DialogKind::Quit
            | DialogKind::Help
            | DialogKind::Events
            | DialogKind::FullText
            | DialogKind::ProjectKnowledge
            | DialogKind::OpsRequest
            // The application applies these: they act on projects, not on this one's tasks.
            | DialogKind::RegisterProject
            | DialogKind::MoveProject
            | DialogKind::DeleteProject
            | DialogKind::QueueReview { .. }
            | DialogKind::Inspect { .. } => return Ok(true),
            DialogKind::Readiness
            | DialogKind::Config
            | DialogKind::ResetConfig
            | DialogKind::Breakdown(_)
            | DialogKind::ImportPreview(_)
            | DialogKind::Overwrite { .. }
            | DialogKind::BreakdownReview { .. }
            | DialogKind::Discussion { .. }
            | DialogKind::DemoReply(_)
            | DialogKind::ProjectModels(_)
            | DialogKind::UserDefaults(_)
            | DialogKind::ApplyDefaults(_)
            | DialogKind::Profiles(_)
            | DialogKind::Profile { .. }
            | DialogKind::Categories { .. }
            | DialogKind::Category { .. }
            | DialogKind::Lenses { .. }
            | DialogKind::Lens { .. }
            | DialogKind::LensDefaults(_)
            | DialogKind::ProjectChecks(_)
            | DialogKind::ProjectCheck { .. }
            | DialogKind::Preferences(_)
            | DialogKind::Delivery(_)
            | DialogKind::Limits(_)
            | DialogKind::Limit { .. }
            | DialogKind::RaiseLimit(_)
            | DialogKind::RaiseStorage(_)
            | DialogKind::Storage(_)
            | DialogKind::StorageConfirm(_)
            | DialogKind::BuildCache(_)
            | DialogKind::BuildCacheConfirm(_)
            | DialogKind::SettingsExport
            | DialogKind::SettingsOverwrite { .. }
            | DialogKind::SettingsImport
            | DialogKind::SettingsPreview { .. }
            | DialogKind::DemoSettingsPreview(_) => {
                return Err("Simulation is available only with --demo".into());
            }
        }
        Ok(true)
    }

    fn inspect_attempt(
        &self,
        screen: &Screen,
        dialog: &Dialog,
        task: &domain::Task,
        record: &domain::Attempt,
    ) -> String {
        let DialogKind::Inspect {
            section,
            page,
            chunk,
            artifact,
            step,
            match_sequence,
            watermark,
            ..
        } = dialog.kind
        else {
            return String::new();
        };
        let at = EvidencePageAt {
            attempt: record.id,
            section: EvidenceSection::from_index(section),
            page,
            chunk,
            artifact,
            step,
            selected_match: match_sequence.and_then(|sequence| {
                dialog
                    .fields
                    .first()
                    .map(|field| (sequence, field.value.as_str()))
            }),
            watermark,
        };
        let evidence = match screen.instance.paths() {
            Ok(paths) => project_view::evidence(&self.service, &paths.state, &at),
            Err(error) => format!("Evidence unavailable: {error}"),
        };
        project_view::inspect_attempt(dialog, task, record, &evidence)
    }

    fn with_requirements(&self, task: i64, text: String) -> String {
        match self.service.dependencies(task) {
            Ok(dependencies) if dependencies.is_empty() => text,
            Ok(dependencies) => {
                let labels = dependencies
                    .iter()
                    .map(|dependency| dependency.label())
                    .collect::<Vec<_>>();
                format!("Prerequisites\n{}\n\n{text}", labels.join("\n"))
            }
            Err(error) => format!("Prerequisites unavailable: {error}\n\n{text}"),
        }
    }

    fn check_history_pr(&mut self, screen: &mut Screen) {
        let Some(dialog) = screen.dialog.as_mut() else {
            return;
        };
        let DialogKind::Inspect { id, .. } = dialog.kind else {
            return;
        };
        let receipt = match self.service.history_delivery(id as i64) {
            Ok(Some(receipt)) => receipt,
            Ok(None) => return,
            Err(error) => {
                dialog.error = format!("Could not read the local PR receipt: {error}");
                return;
            }
        };
        let (Some(url), Some(destination)) = (receipt.pr_url, receipt.destination) else {
            return;
        };
        let paths = match screen.instance.paths() {
            Ok(paths) => paths,
            Err(error) => {
                dialog.error = error.to_string();
                return;
            }
        };
        let recorded_url = url.clone();
        let instance = screen.instance;
        self.pr_check = Some(Job::spawn((id, url), move |stop| {
            crate::runner::delivery::observe_pr(instance, &paths, &destination, &recorded_url, stop)
        }));
        dialog.error.clear();
    }

    fn poll_history_pr(&mut self, screen: &mut Screen) -> bool {
        if !self.pr_check.as_ref().is_some_and(Job::is_finished) {
            return false;
        }
        let mut check = self.pr_check.take().expect("finished PR check");
        let remote = check.join();
        let (task, url) = &check.target;
        let result = match remote {
            Ok(Ok(observation)) => self
                .service
                .observe_history_pr(url, observation)
                .map_err(|error| format!("Could not save PR status locally: {error}")),
            Ok(Err(error)) => Err(error.into_message()),
            Err(_) => Err("PR check worker panicked".into()),
        };
        let Some(dialog) = screen.dialog.as_ref().filter(|dialog| {
            matches!(
                dialog.kind, DialogKind::Inspect { id, section, .. }
                    if id == *task && section == EvidenceSection::Overview.index()
            )
        }) else {
            screen.message(match result {
                Ok(()) => format!("#{task} PR status checked"),
                Err(error) => format!("#{task} PR check failed: {error}"),
            });
            return true;
        };
        let body = self.inspect_body(screen, dialog);
        if let Some(dialog) = &mut screen.dialog {
            dialog.set_inspect_body(body);
            match result {
                Ok(()) => {
                    dialog.scroll = 0;
                    dialog.error.clear();
                }
                Err(error) => dialog.error = error,
            }
        }
        true
    }
}

impl Backend for StoredWorkspace {
    fn act(&mut self, screen: &mut Screen, action: Action) {
        match action {
            Action::DiscussionTopic(topic) => {
                if let Some(dialog) = &mut screen.dialog {
                    match crate::discussion_ui::select(&self.service, dialog, topic) {
                        Ok(true) => {
                            if let Err(error) = self.reload(screen) {
                                screen.message(error);
                            }
                        }
                        Ok(false) => {}
                        Err(error) => dialog.error = error,
                    }
                }
            }
            Action::DiscussionBrief => {
                if let Some(dialog) = &mut screen.dialog
                    && let Some(state) = &mut dialog.discussion
                {
                    state.expanded_brief = !state.expanded_brief;
                    state.brief_scroll = 0;
                    if !state.expanded_brief {
                        state.data_version = -1;
                    }
                }
            }
            Action::CheckHistoryPr => self.check_history_pr(screen),
            Action::Readiness => {
                self.open_readiness(screen);
            }
            Action::Run => {
                self.run(screen);
            }
            Action::Approve => {
                if let Err(error) = self.approve_revision(screen) {
                    screen.message(format!("Approval refused: {error}"));
                }
            }
            Action::Pause => {
                if self.startup.is_some() {
                    self.startup_control(screen, false);
                    return;
                }
                self.pending_queue_launch = None;
                match self.pause(screen) {
                    Ok(()) => self.committed(screen, "Pause requested"),
                    Err(error) => screen.message(error),
                }
            }
            Action::SetStopAfter => {
                let task = screen.selected_task().expect("enabled task");
                let enabled = !task.stop_after_completion;
                let saved = self.target(task.id).and_then(|target| {
                    self.service
                        .set_stop_after(target, enabled)
                        .map_err(|e| e.to_string())
                });
                match saved {
                    Ok(()) => self.committed(
                        screen,
                        if enabled {
                            "Stop after completion set"
                        } else {
                            "Stop after completion cleared"
                        },
                    ),
                    Err(error) => screen.message(error),
                }
            }
            _ => {}
        }
    }

    fn open(&mut self, screen: &mut Screen, action: Action) -> Result<Option<Dialog>, String> {
        let target = screen.target(action);
        Ok(match action {
            Action::Stop if self.startup.is_some() && screen.view == View::Current => {
                self.startup_control(screen, true);
                None
            }
            Action::Configure
            | Action::ProjectModels
            | Action::UserDefaults
            | Action::Profiles
            | Action::ProjectProfile
            | Action::Categories
            | Action::ProjectCategories
            | Action::Lenses
            | Action::ProjectLenses
            | Action::ProjectChecks
            | Action::Delivery
            | Action::Storage
            | Action::BuildCache => Some(self.open_project_config(screen, action)?),
            Action::ResourceLimits => Some(self.limits_dialog()?),
            Action::EditResourceLimit(limit, scope) => Some(self.limit_editor(limit, scope)?),
            Action::ProjectLensDefaults => Some(self.project_lens_defaults()?),
            Action::SharedCategories => Some(self.open_categories(true, false)?),
            Action::SharedLenses => Some(self.open_lenses(true, false)?),
            Action::RaiseResume => target
                .map(|task| {
                    match screen
                        .launch_storage_pause
                        .as_ref()
                        .filter(|pause| pause.task == task.id as i64)
                    {
                        Some(pause) => Ok(crate::limits_ui::raise_storage_dialog(pause)),
                        None => self.raise_dialog(task.id, None),
                    }
                })
                .transpose()?,
            Action::ExportSettings | Action::ImportSettings => Some(self.open_settings(action)?),
            Action::Breakdown => Some(self.propose_breakdown(screen)?),
            Action::QueueReview => Some(self.start_queue_review(screen)?),
            Action::Discussion | Action::Reply => {
                let (task, selected) = if action == Action::Reply {
                    let Some(task) = screen.asking() else {
                        return Ok(None);
                    };
                    let id = task.id as i64;
                    let topic = self
                        .service
                        .question_topic(id)
                        .map_err(|e| e.to_string())?
                        .ok_or("This task no longer asks a question")?;
                    (id, Some(topic))
                } else {
                    let Some(task) = target else { return Ok(None) };
                    (task.id as i64, None)
                };
                let (dialog, marked) = crate::discussion_ui::show(&self.service, task, selected)?;
                if marked {
                    self.reload(screen)?;
                }
                Some(dialog)
            }
            Action::Add | Action::Insert | Action::Edit => Some(project_view::task_form(
                screen,
                action,
                &self.stored,
                &FormChoices::read(&self.service),
                self.service.defaults().map_err(|e| e.to_string())?[0].as_ref(),
            )),
            Action::Move => target.map(|task| {
                project_view::with_version(
                    forms::move_task(&screen.queue, task),
                    &self.stored,
                    task.id,
                )
            }),
            Action::Reject => target
                .map(|task| self.reject_revision(task.id))
                .transpose()?,
            Action::Models => target.map(|task| self.models_form(task)).transpose()?,
            Action::Stop
            | Action::Restart
            | Action::MarkDone
            | Action::CancelTask
            | Action::Supersede
            | Action::CopyToQueue => target.and_then(|task| {
                forms::control(action, task)
                    .map(|dialog| project_view::with_version(dialog, &self.stored, task.id))
            }),
            Action::AskOps => screen
                .current()
                .map(|task| forms::ask_ops(task.id, &task.definition().title)),
            Action::Help => Some(forms::help(&format!(
                "Changes save immediately. {}",
                project_view::HELP
            ))),
            Action::Import => Some(Dialog::new(
                DialogKind::Import,
                "Import task definitions · disk",
                "Read a ktask-tasks TSV export (v1 through v5). Preview before committing.\nImports create new tasks, not copied attempt/history records.",
                vec![Field::text(forms::SOURCE, "tasks.tsv")],
            )),
            Action::Export => Some(Dialog::new(
                DialogKind::Export,
                "Export task definitions · disk",
                "Versioned TSV includes criteria, provider/model/effort and limits.\nThis is a definition export, not a history backup.",
                vec![
                    Field::text(forms::DESTINATION, "tasks.tsv"),
                    forms::scope(screen.view),
                ],
            )),
            _ => None,
        })
    }

    fn apply(&mut self, screen: &mut Screen, dialog: &mut Dialog) -> Result<bool, String> {
        if let DialogKind::Discussion { task } = dialog.kind {
            crate::discussion_ui::apply(&mut self.service, task, dialog)?;
            self.brief_in_background(screen, task)?;
            self.reload(screen)?;
            return Ok(false);
        }
        if matches!(&dialog.kind, DialogKind::Move(proposal) if proposal.position == proposal.original)
        {
            return Ok(true);
        }
        if let DialogKind::BreakdownReview { proposal } = &dialog.kind {
            let proposal = proposal.clone();
            return self.apply_breakdown(screen, dialog, &proposal);
        }
        if matches!(
            dialog.kind,
            DialogKind::ProjectModels(_)
                | DialogKind::UserDefaults(_)
                | DialogKind::ApplyDefaults(_)
                | DialogKind::Profiles(_)
                | DialogKind::Profile { .. }
                | DialogKind::Categories { .. }
                | DialogKind::Category { .. }
                | DialogKind::Lenses { .. }
                | DialogKind::Lens { .. }
                | DialogKind::LensDefaults(_)
                | DialogKind::ProjectChecks(_)
                | DialogKind::ProjectCheck { .. }
                | DialogKind::Preferences(..)
                | DialogKind::Delivery(_)
                | DialogKind::Storage(_)
                | DialogKind::StorageConfirm(_)
                | DialogKind::BuildCache(_)
                | DialogKind::BuildCacheConfirm(_)
        ) {
            let saved = self.save_project_config(screen, dialog);
            let refreshed = if saved.is_ok()
                && screen.current().is_some()
                && matches!(dialog.kind, DialogKind::ProjectModels(_))
            {
                // Readiness and the brief must both reflect the saved role defaults.
                self.reload(screen)
            } else {
                project_view::oversight_models(&self.service)
                    .map(|models| screen.oversight_models = models)
            };
            if let Err(error) = refreshed {
                screen.message(format!("Model defaults not refreshed: {error}"));
            }
            return saved;
        }
        if matches!(
            dialog.kind,
            DialogKind::Limits(_) | DialogKind::Limit { .. }
        ) {
            return self.save_limits_form(screen, dialog);
        }
        if matches!(dialog.kind, DialogKind::OpsRequest) {
            *dialog = self.ask_ops(screen, dialog.get(forms::REQUEST))?;
            return Ok(false);
        }
        if let DialogKind::RaiseLimit(id) = dialog.kind {
            return self.raise_and_resume(screen, dialog, id);
        }
        if let DialogKind::RaiseStorage(pause) = &dialog.kind {
            let paths = screen.instance.paths().map_err(|e| e.to_string())?;
            crate::runner::background_run(
                &mut self.service,
                &paths,
                &crate::runner::Options {
                    storage_resume: Some(crate::runner::StorageResume {
                        pause: (**pause).clone(),
                        value: None,
                    }),
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string())?;
            self.committed(screen, RUN_STARTED);
            return Ok(true);
        }
        if matches!(
            dialog.kind,
            DialogKind::SettingsExport
                | DialogKind::SettingsOverwrite { .. }
                | DialogKind::SettingsImport
                | DialogKind::SettingsPreview { .. }
        ) {
            return self.save_settings(screen, dialog);
        }
        let readonly = dialog.read_only();
        let exporting = matches!(
            dialog.kind,
            DialogKind::Export | DialogKind::FileOverwrite { .. }
        );
        let result = self.execute_form(screen, dialog)?;
        if result
            && !readonly
            && !(matches!(dialog.kind, DialogKind::Restart(_)) && self.pending_control.is_none())
        {
            self.committed(
                screen,
                if exporting {
                    "Exported to disk"
                } else {
                    "Saved"
                },
            );
            if let Some(notice) = self.saved_notice.take() {
                screen.message(notice);
            }
            if let Err(error) = self.check_reversals_in_background(screen) {
                screen.message(error);
            }
            if matches!(dialog.kind, DialogKind::MarkDone(_)) && self.pending_control.is_none() {
                self.continue_execution(screen, crate::runner::continue_after_intervention);
            }
        }
        Ok(result)
    }

    fn stats(&self, _screen: &Screen, all: bool) -> Result<Stats, String> {
        let scope = if all {
            StatsScope::All
        } else {
            StatsScope::Project(self.service.project_id)
        };
        self.service.stats(scope).map_err(|e| e.to_string())
    }

    fn tick(&mut self, screen: &mut Screen) -> bool {
        if self.poll(screen) {
            return true;
        }
        if screen.last_tick.elapsed() < REFRESH_INTERVAL {
            return false;
        }
        self.read_again(screen)
    }

    fn synchronise(&mut self, screen: &mut Screen) {
        // A request waits for the briefs and replies this screen started, so that the frame
        // shows what they stored.
        if screen.await_background {
            for briefed in self.briefed.drain(..) {
                // The sender is dropped when the job ends, whether or not it briefed.
                let _ = briefed.recv();
            }
        }
        // Each poll takes up what one finished job left; none leaves more than a few.
        for _ in 0..8 {
            if !self.poll(screen) {
                break;
            }
        }
        // An answered launch must not stand in for the read that follows it.
        self.poll_queue_launch(screen);
        self.read_again(screen);
    }

    fn discussion_available(&self) -> bool {
        true
    }

    fn refresh_readiness(&mut self, screen: &mut Screen) {
        // An open report keeps its snapshot until Refresh or Close.
        if matches!(
            screen.dialog.as_ref().map(|dialog| &dialog.kind),
            Some(DialogKind::Readiness)
        ) {
            return;
        }
        if let Err(error) = self.reload(screen) {
            screen.message(error);
        }
    }

    fn busy(&self) -> bool {
        self.startup.is_some() || self.pending_control.is_some() || self.pr_check.is_some()
    }

    fn inspect_body(&self, screen: &Screen, dialog: &Dialog) -> InspectBody {
        let DialogKind::Inspect {
            id,
            attempt,
            section,
            ..
        } = dialog.kind
        else {
            return InspectBody::default();
        };
        let Some(task) = self.stored.get(&id) else {
            return InspectBody::default();
        };
        if section == EvidenceSection::Overview.index() {
            let delivery = self.service.history_delivery(id as i64);
            let has_recorded_pr =
                matches!(&delivery, Ok(Some(receipt)) if receipt.pr_url.is_some());
            return InspectBody {
                text: self.with_requirements(
                    task.id,
                    project_view::history_details(task, attempt, delivery),
                ),
                has_recorded_pr,
            };
        }
        let text = match task.attempts.get(attempt) {
            Some(record) => self.inspect_attempt(screen, dialog, task, record),
            None => project_view::inspect_overview(task),
        };
        self.with_requirements(task.id, text).into()
    }

    fn history_pr_checking(&self) -> Option<usize> {
        self.pr_check.as_ref().map(|check| check.target.0)
    }

    fn has_history_evidence(
        &self,
        _screen: &Screen,
        at: EvidenceAt,
        section: EvidenceSection,
    ) -> bool {
        let Some(record) = self
            .stored
            .get(&at.task)
            .and_then(|task| task.attempts.get(at.index))
        else {
            return false;
        };
        match section {
            EvidenceSection::Overview => true,
            EvidenceSection::Summary | EvidenceSection::Results => !record.steps.is_empty(),
            EvidenceSection::Reviews | EvidenceSection::Failures => self
                .service
                .step_group_count(record.id, section == EvidenceSection::Reviews)
                .is_ok_and(|count| count > 0),
            EvidenceSection::Transcripts => !record.artifacts.is_empty(),
            EvidenceSection::Output => self.service.has_output_evidence(record.id).unwrap_or(false),
        }
    }

    fn find_label(&self, section: EvidenceSection) -> Option<&'static str> {
        project_view::find_label(section)
    }

    fn watermark(&self, attempt: i64) -> Result<i64, String> {
        self.service
            .output_watermark(attempt)
            .map_err(|e| e.to_string())
    }

    fn artifact_id(&self, attempt: i64, index: usize) -> Option<i64> {
        self.service.artifact_id(attempt, index).ok().flatten()
    }

    fn artifact_count(&self, attempt: i64) -> Result<usize, String> {
        self.service
            .artifact_count(attempt)
            .map_err(|e| e.to_string())
    }

    fn page_count(
        &self,
        screen: &Screen,
        at: EvidenceAt,
        section: EvidenceSection,
        artifact: usize,
    ) -> Result<usize, String> {
        if section == EvidenceSection::Output {
            self.service.output_page_count_at(at.attempt, at.watermark)
        } else {
            screen
                .instance
                .paths()
                .map_err(Into::into)
                .and_then(|paths| {
                    self.service
                        .transcript_page_count(at.attempt, artifact, &paths.state)
                })
        }
        .map_err(|e| e.to_string())
    }

    fn chunk_count(&self, at: EvidenceAt, page: usize) -> Result<usize, String> {
        self.service
            .output_chunk_count_at(at.attempt, page, at.watermark)
            .map_err(|e| e.to_string())
    }

    fn step_count(&self, _screen: &Screen, at: EvidenceAt, reviews: bool) -> Result<usize, String> {
        self.service
            .step_group_count(at.attempt, reviews)
            .map_err(|e| e.to_string())
    }

    fn search(
        &self,
        screen: &Screen,
        at: EvidenceAt,
        section: EvidenceSection,
        artifact: usize,
        query: &str,
        cursor: EvidenceCursor,
    ) -> Result<EvidenceSearch, String> {
        match section {
            EvidenceSection::Output => {
                self.service
                    .search_output(at.attempt, at.watermark, query, cursor)
            }
            EvidenceSection::Results => self.service.search_results(at.attempt, query, cursor),
            _ => screen
                .instance
                .paths()
                .map_err(Into::into)
                .and_then(|paths| {
                    self.service.search_transcript(
                        at.attempt,
                        artifact,
                        &paths.state,
                        query,
                        cursor,
                    )
                }),
        }
        .map_err(|e| e.to_string())
    }

    fn stored_task(&self, id: usize) -> Option<&domain::Task> {
        self.stored.get(&id)
    }

    fn about(&self) -> String {
        format!(
            "{}\nA visual workspace for supervising AI coding tasks.\n\nCodex, Claude Code or OpenCode can execute, review and validate tasks.\n\nProduction and development use separate data roots.\n--demo uses simulated tasks. --paths shows data locations.",
            crate::PRODUCT
        )
    }

    fn settings(&self, screen: &Screen, scope: usize) -> Option<crate::config_browser::Settings> {
        Some(StoredWorkspace::settings(self, screen, scope))
    }

    fn config_controls(&self) -> Vec<(&'static str, Action)> {
        vec![
            ("Esc Back", Action::Back),
            ("e Preferences", Action::Configure),
            ("m Defaults", Action::ProjectModels),
            ("u User defaults", Action::UserDefaults),
            ("f Profiles", Action::Profiles),
            ("w Work categories", Action::Categories),
            ("L Review lenses", Action::Lenses),
            ("c Checks", Action::ProjectChecks),
            ("g Git delivery", Action::Delivery),
            ("k Storage", Action::Storage),
            ("R Limits", Action::ResourceLimits),
            ("b Build cache", Action::BuildCache),
            ("E Export settings", Action::ExportSettings),
            ("o Import settings", Action::ImportSettings),
        ]
    }
}

/// The revision a Models form edits: a draft newer than the selected one, else the selected.
fn models_revision(task: &domain::Task) -> &domain::Revision {
    task.pending_revision().unwrap_or_else(|| task.definition())
}

fn breakdown_review(
    target: VersionedTask,
    proposal: crate::runner::agent::BreakdownProposal,
) -> Dialog {
    let body = format!(
        "{} subtask(s) before original:\n{}\nReason: {}\n\nApply supersedes the original; attempts stay in History. Approval follows planner preference. Cancel changes nothing.",
        proposal.tasks.len(),
        proposal
            .tasks
            .iter()
            .map(|t| {
                let mut text = format!(
                    "• {}\n  {}\n  Criteria: {}",
                    t.title,
                    t.goal,
                    t.criteria.join("; ")
                );
                for requirement in &t.requirements {
                    text.push_str(&format!("\n  Requires {}", requirement.label()));
                }
                text
            })
            .collect::<Vec<_>>()
            .join("\n"),
        proposal.reason,
    );
    let mut dialog = Dialog::new(
        DialogKind::BreakdownReview { proposal },
        "Breakdown proposal · replace task",
        &body,
        vec![],
    );
    dialog.expected = Some(target);
    dialog
}

fn limit(text: &str) -> Result<Option<i64>, String> {
    if text.is_empty() {
        Ok(None)
    } else {
        text.parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| "Limits must be positive integers or blank".into())
    }
}
