//! The SQLite workspace: forms become application commands, then read projections reload.
//! No SQL, demo execution, or write-back of UI task objects lives here.
mod queue_review;

use crate::{
    app::{Action, EvidenceSection, Screen, View},
    application::{
        self as domain, Definition, EvidenceCursor, EvidenceSearch, ModelConfig, Service,
        VersionedTask,
        session::ExecutionSession,
        situation::{Next, Readiness, Runtime, TaskFacts},
        transfer,
    },
    backend::{Backend, EvidenceAt},
    dialog::{Dialog, DialogKind, Field},
    forms, lens_ui,
    presentation::{self as model, ROLES, Status, Task},
    project_view::{
        self, APPROVAL, EvidencePageAt, FormChoices, before_id, chosen_category, control_notice,
        versioned,
    },
    runner::TerminalLaunch,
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
const SUPERVISOR_STARTED: &str = "Supervisor started · close TUI safely · Pause stops execution";
const QUEUE_CONTINUATION_PENDING: &str = "Queue continuation pending";
const DEPENDENCY: &str = "Dependency";
const DECLINE_REASON: &str = "Reason";

pub(crate) struct StoredWorkspace {
    pub(crate) service: Service,
    /// The stored tasks the screen's projection came from, by id.
    pub(crate) stored: BTreeMap<usize, domain::Task>,
    proposal_job: Option<ProposalJob>,
    queue_review: Option<queue_review::Job>,
    pending_control: Option<PendingControl>,
    pending_queue_launch: Option<ExecutionSession>,
    pr_check: Option<PrCheck>,
    /// Shown instead of "Saved" once the saved form's change is committed.
    saved_notice: Option<String>,
    launch_issue: Option<String>,
    pub(crate) review_required: bool,
}

struct PrCheck {
    task: usize,
    url: String,
    cancelled: Arc<AtomicBool>,
    handle: Option<JoinHandle<crate::storage::Result<domain::delivery::PrObservation>>>,
}

impl Drop for PrCheck {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct ProposalJob {
    target: VersionedTask,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle:
        Option<std::thread::JoinHandle<Result<crate::runner::agent::BreakdownProposal, String>>>,
}

/// Stop or Mark done on a running task: the worker was asked to pause, and the control
/// completes once its runner has exited, without blocking the screen.
struct PendingControl {
    action: Action,
    id: usize,
}
impl Drop for ProposalJob {
    fn drop(&mut self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl StoredWorkspace {
    pub fn open(screen: &mut Screen, service: Service) -> Result<Self, String> {
        let mut workspace = Self {
            service,
            stored: BTreeMap::new(),
            proposal_job: None,
            queue_review: None,
            pending_control: None,
            pending_queue_launch: None,
            pr_check: None,
            saved_notice: None,
            launch_issue: None,
            review_required: false,
        };
        workspace.load_preferences(screen)?;
        workspace.reload(screen)?;
        screen.message(
            "Runs happen in a background supervisor; quitting this screen does not stop them",
        );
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
        let paths = screen.instance.paths().map_err(|error| error.to_string())?;
        let data = project_view::read(&mut self.service, &paths)?;
        let runtime = Runtime::new(
            data.runner_registered,
            data.observer_alive,
            data.session.as_ref(),
            data.launch_storage_pause
                .as_ref()
                .is_some_and(|pause| data.queue.first().is_some_and(|task| task.id == pause.task)),
        );
        self.stored = project_view::show(screen, data)?;
        let current = screen.current().map(|task| task.id);
        self.launch_issue = project_view::launch_issue(&self.service, current.map(|id| id as i64))?;
        let task = current.and_then(|id| self.stored.get(&id));
        let facts = task.map(TaskFacts::of);
        let initial = facts.map(|facts| facts.situation(runtime, &Readiness::Unknown));
        let active = initial.as_ref().filter(|s| s.next() == Next::Automatic);
        let mut readiness = crate::readiness::inspect(&self.service, task, active);
        screen.current_situation =
            facts.map(|facts| facts.situation(runtime, &readiness.summary()));
        if let (Some(task), Some(situation)) = (task, &screen.current_situation) {
            let dependencies = if *situation == domain::situation::Situation::Dependency {
                self.service.dependencies(task.id).unwrap_or_default()
            } else {
                Vec::new()
            };
            domain::explanation::Explanation::refresh(
                &mut screen.current_explanation,
                task,
                situation,
                &dependencies,
                || domain::explanation::setup_source(&self.service, task),
            );
        } else {
            screen.current_explanation = None;
        }
        if let Some(setup) = screen
            .current_explanation
            .as_ref()
            .and_then(|message| message.setup.as_ref())
        {
            readiness.lines.insert(0, setup.clone());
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

    fn revision_decision(&self, id: usize, approve: bool) -> Result<Dialog, String> {
        let task = self
            .stored
            .get(&id)
            .ok_or("Task no longer exists in this view")?;
        let draft = task.pending_revision().ok_or("No pending revision")?;
        let ready = task.ready_revision();
        let preview = model::task_text::revision_decision(draft, ready);
        let mut dialog = forms::revision_decision(
            id,
            draft.number as usize,
            approve,
            ready.is_some(),
            &preview,
        );
        dialog.expected = Some(versioned(task));
        Ok(dialog)
    }

    pub(crate) fn committed(&mut self, screen: &mut Screen, message: &str) {
        match self.reload(screen) {
            Ok(()) => screen.message(message),
            Err(error) => screen.message(format!("Saved, but refresh failed: {error}")),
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
                    self.run(screen);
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
                    screen.message(format!("Saved, but refresh failed: {error}"));
                }
            }
            Err(error) => self.committed(screen, &format!("Saved · queue waiting: {error}")),
        }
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
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = cancelled.clone();
        self.proposal_job = Some(ProposalJob {
            target,
            cancelled,
            handle: Some(std::thread::spawn(move || {
                crate::runner::agent::propose_breakdown(
                    &stop,
                    &model,
                    &definition.title,
                    &definition.goal,
                    &definition.criteria,
                    &paths,
                    &cwd,
                )
                .map_err(|e| e.to_string())
            })),
        });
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
        if !job.handle.as_ref().unwrap().is_finished() {
            return false;
        }
        let mut job = self.proposal_job.take().unwrap();
        let result = job
            .handle
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err("Breakdown worker panicked".into()));
        screen.dialog = None;
        match result {
            Ok(proposal) => screen.dialog = Some(breakdown_review(job.target, proposal)),
            Err(error) => screen.message(error),
        }
        true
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
                let pause_pending = screen
                    .execution_session
                    .as_ref()
                    .is_some_and(ExecutionSession::pause_pending);
                if pause_pending
                    || screen.current().is_some_and(|t| {
                        matches!(
                            t.status(),
                            Status::Running | Status::Paused | Status::NeedsInput
                        )
                    })
                {
                    // Nothing stored changed, so only the supervisor can have started or
                    // stopped; redraw anyway so timers and countdowns advance.
                    // The guardian can still hold the worker lease when the supervisor
                    // first disappears. Retry orphan settlement after it releases the
                    // lease even though liveness itself stays unchanged.
                    let running = screen
                        .current()
                        .is_some_and(|task| task.status() == Status::Running);
                    let unchanged =
                        crate::runner::supervisor_alive(&self.service).is_ok_and(|alive| {
                            Some(alive) == screen.supervisor_alive
                                && (alive || !(running || pause_pending))
                        });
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
        if self.pending_queue_launch.is_some() {
            return;
        }
        if screen
            .current()
            .is_some_and(|task| task.status() == Status::NeedsDependency)
        {
            let result = screen
                .instance
                .paths()
                .map_err(|e| e.to_string())
                .and_then(|paths| {
                    let id = screen.current().expect("current dependency").id;
                    let target = self.target(id)?;
                    self.service
                        .recheck_dependencies(
                            target,
                            &paths.cache.join("workers"),
                            &paths.executable,
                        )
                        .map_err(|e| e.to_string())
                });
            match result {
                Ok(true) => {
                    self.committed(screen, "Dependency wait cleared · r continues the task")
                }
                Ok(false) => self.committed(
                    screen,
                    "Dependency not verified · u Readiness shows the observed result",
                ),
                Err(error) => screen.message(error),
            }
            return;
        }
        if screen.current().is_some_and(Task::awaits_answer) {
            match self.open(screen, Action::Answer) {
                Ok(dialog) => screen.dialog = dialog,
                Err(error) => screen.message(error),
            }
            return;
        }
        let result = screen
            .instance
            .paths()
            .map_err(|e| e.to_string())
            .and_then(|paths| {
                crate::runner::background_from_terminal(
                    &mut self.service,
                    &paths,
                    screen.execution_session.as_ref(),
                )
                .map_err(|e| e.to_string())
            });
        let current = screen.current().map(|task| task.id as i64);
        match result {
            Ok(TerminalLaunch::Admitted) => {
                if self
                    .service
                    .current_task()
                    .ok()
                    .flatten()
                    .is_some_and(|task| {
                        task.state() == crate::application::lifecycle::State::NeedsDependency
                    })
                {
                    self.committed(
                        screen,
                        "Dependency not verified · u Readiness shows the observed result",
                    );
                    return;
                }
                self.committed(screen, SUPERVISOR_STARTED);
            }
            Ok(TerminalLaunch::Pending) => {
                self.pending_queue_launch = screen.execution_session.clone();
                self.committed(screen, QUEUE_CONTINUATION_PENDING);
            }
            Err(error) => {
                if let Some(id) = current {
                    let _ = self.service.record_launch_result(id, &error);
                    let _ = self.reload(screen);
                    // A refused repeat of a resource pause explains itself and offers the raise.
                    if let Some(at) = error.find("Resume refused")
                        && let Ok(dialog) = self.raise_dialog(id as usize, Some(&error[at..]))
                    {
                        screen.dialog = Some(dialog);
                    }
                }
                screen.message(error);
            }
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
            Ok(Some(TerminalLaunch::Admitted)) => SUPERVISOR_STARTED.to_owned(),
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
        let mut fields = Vec::new();
        for (role, model) in ROLES.iter().zip(&revision.definition.models) {
            fields.push(Field::text(
                &format!("{role} provider/model"),
                &model
                    .as_ref()
                    .map_or(String::new(), ModelConfig::identifier),
            ));
            fields.push(Field::text(
                &format!("{role} effort (blank = none)"),
                model
                    .as_ref()
                    .and_then(|m| m.effort.as_deref())
                    .unwrap_or(""),
            ));
        }
        fields.extend(forms::limit_fields(
            &task.draft().unwrap_or_else(|| task.definition()).settings,
        ));
        fields.push(Field::choice(
            PROJECT_DEFAULTS,
            &["Keep task settings", APPLY_DEFAULTS],
            "Keep task settings",
        ));
        let defaults = self
            .service
            .defaults()
            .unwrap_or(std::array::from_fn(|_| None));
        let mut dialog = Dialog::new(
            DialogKind::Models(task.id),
            "Task models and limits",
            &format!(
                "Use provider/model: codex/…, claude/sonnet, opencode/vendor/model; blank means unconfigured.\nApply current project defaults replaces all four role settings on Save. Effective defaults preview:\n{}\nSave approves a new revision.",
                defaults_preview(&defaults)
            ),
            fields,
        );
        dialog.expected = Some(versioned(stored));
        dialog.field_limit = Some(7);
        Ok(dialog)
    }

    fn answer_form(&self, screen: &Screen) -> Result<Option<Dialog>, String> {
        let Some(id) = screen.current().map(|t| t.id) else {
            return Ok(None);
        };
        match self
            .service
            .open_question(id as i64)
            .map_err(|e| e.to_string())?
        {
            Some((_, question)) => Ok(Some(project_view::with_version(
                forms::answer(id, &question),
                &self.stored,
                id,
            ))),
            None => Err("No open question; refresh the task".into()),
        }
    }

    fn decline_form(&self, screen: &Screen) -> Result<Option<Dialog>, String> {
        let Some(task) = screen.current().and_then(|t| self.stored.get(&t.id)) else {
            return Ok(None);
        };
        let attempt = task.attempts.last().map(|attempt| attempt.id);
        let choices = self
            .service
            .dependencies(task.id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|d| d.awaits_resolution(attempt))
            .map(|d| {
                let req = d.requirement;
                (
                    d.id,
                    format!(
                        "#{} {} {}{}",
                        d.id,
                        req.kind,
                        req.item,
                        req.version.map_or_else(String::new, |v| format!(" {v}"))
                    ),
                )
            })
            .collect::<Vec<_>>();
        let instruction =
            "The worker will receive your reason and continue without this prerequisite.";
        let mut fields = Vec::new();
        let (requirement, body) = match choices.as_slice() {
            [] => return Err("No unmet dependency; refresh the task".into()),
            [(id, label)] => (Some(*id), format!("{label}\n\n{instruction}")),
            many => {
                let labels = many
                    .iter()
                    .map(|(_, label)| label.as_str())
                    .collect::<Vec<_>>();
                fields.push(Field::choice(DEPENDENCY, &labels, labels[0]));
                (None, instruction.into())
            }
        };
        fields.push(Field::text(DECLINE_REASON, ""));
        let mut dialog = Dialog::new(
            DialogKind::DeclineDependency(requirement),
            "Decline dependency",
            &body,
            fields,
        );
        dialog.expected = Some(versioned(task));
        Ok(Some(dialog))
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
        let defaults = self.service.defaults().map_err(|e| e.to_string())?;
        let parent = &self
            .stored
            .get(&(target.id as usize))
            .ok_or("Task no longer available")?
            .definition()
            .definition;
        let definitions = crate::runner::agent::breakdown_definitions(proposal, defaults, parent);
        let ids = self
            .service
            .apply_breakdown(target, &definitions, &proposal.reason, ready)
            .map_err(|e| e.to_string())?;
        self.committed(screen, "Saved");
        screen.reveal(ids[0] as usize);
        Ok(true)
    }

    fn control(
        &mut self,
        screen: &mut Screen,
        dialog: &Dialog,
        action: Action,
        id: usize,
        target: VersionedTask,
    ) -> Result<(), String> {
        let reason = dialog.get(forms::REASON).to_owned();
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
                    if matches!(action, Action::Stop | Action::Restart) {
                        "stop"
                    } else {
                        "done"
                    },
                    &reason,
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
                crate::runner::control::restart(&mut self.service, target, &reason)
            } else if action == Action::Stop {
                crate::runner::control::stop(&mut self.service, target, &reason)
            } else {
                crate::runner::control::mark_done(&mut self.service, target, &reason)
            }
            .map_err(|e| e.to_string())?;
            self.saved_notice = Some(control_notice(target.id, action, saved.stash));
            if action == Action::Restart {
                self.committed(screen, "Restart prepared · starting from current HEAD");
                self.run(screen);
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
                models: self.service.defaults().map_err(|e| e.to_string())?,
                attempt_limit: Some(3),
                timeout_ms: None,
                stage_timeout_ms: None,
            }
        };
        definition.title = dialog.get(forms::TITLE).into();
        definition.goal = dialog.field(forms::GOAL).value.clone();
        definition.criteria = dialog.field(forms::CHECK).criterion_lines();
        let previous = (definition.kind, definition.category.clone());
        definition.kind = project_view::kind(dialog.get(forms::KIND));
        definition.category =
            chosen_category(dialog.get(forms::CATEGORY), &previous, definition.kind)?;
        definition.lenses = lens_ui::selection(dialog)?;
        let ready = dialog.get(APPROVAL) == "Ready";
        let model = dialog.get(forms::MODEL);
        let effort = dialog.get(forms::EFFORT);
        if id.is_some() && model.is_empty() {
            let [execution, ..] = self.service.defaults().map_err(|e| e.to_string())?;
            definition.models[0] = execution;
        }
        set_task_execution_model(&mut definition, model, effort)?;
        let selected = if let Some(id) = id {
            self.service
                .revise(target()?, &definition, ready)
                .map_err(|e| e.to_string())?;
            id
        } else {
            let before = if insert {
                before_id(dialog.get(forms::BEFORE))?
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
            for (role, model) in ROLES.iter().zip(definition.models.iter_mut()) {
                *model = ModelConfig::from_fields(
                    dialog.get(&format!("{role} provider/model")),
                    dialog.get(&format!("{role} effort (blank = none)")),
                )?;
            }
        }
        definition.attempt_limit = limit(dialog.get(forms::ATTEMPT_LIMIT))?;
        definition.timeout_ms = domain::limits::parse(dialog.get(forms::TASK_TIME))?;
        definition.stage_timeout_ms = domain::limits::parse(dialog.get(forms::STAGE_TIME))?;
        if apply_defaults {
            let defaults = self.service.defaults().map_err(|e| e.to_string())?;
            if !dialog.body.contains(&defaults_preview(&defaults)) {
                return Err("Project defaults changed; reopen Models to preview them again".into());
            }
            definition.models = defaults;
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
            DialogKind::BreakdownPending | DialogKind::QueueReviewPending => return Ok(false),
            DialogKind::Stop(id) | DialogKind::Restart(id) | DialogKind::MarkDone(id) => {
                let action = match dialog.kind {
                    DialogKind::Stop(_) => Action::Stop,
                    DialogKind::Restart(_) => Action::Restart,
                    _ => Action::MarkDone,
                };
                self.control(screen, dialog, action, id, target()?)?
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
            DialogKind::Answer(_) => self
                .service
                .answer(target()?, dialog.get(forms::ANSWER))
                .map_err(|e| e.to_string())?,
            DialogKind::DeclineDependency(requirement) => {
                let id = requirement.or_else(|| dialog.get(DEPENDENCY).split_whitespace().next()
                    .and_then(|label| label.strip_prefix('#'))
                    .and_then(|id| id.parse().ok()))
                    .ok_or("Choose a dependency to decline")?;
                self.service.decline_dependency(target()?, id, dialog.get(DECLINE_REASON))
                    .map_err(|e| e.to_string())?;
                self.saved_notice = Some("Dependency declined".into());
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
            DialogKind::RevisionDecision { revision, approve, .. } => {
                let reason = if approve {
                    "Approved by owner"
                } else {
                    dialog.get(forms::REJECT_REASON)
                };
                self.service
                    .decide_revision(target()?, revision as i64, approve, reason)
                    .map_err(|e| e.to_string())?;
            }
            DialogKind::Import
            | DialogKind::StoredImport(_)
            | DialogKind::Export
            | DialogKind::FileOverwrite { .. } => return self.transfer(screen, dialog),
            DialogKind::Help
            | DialogKind::Stats
            | DialogKind::Events
            // The application applies these: they act on projects, not on this one's tasks.
            | DialogKind::RegisterProject
            | DialogKind::MoveProject
            | DialogKind::DeleteProject
            | DialogKind::Reports
            | DialogKind::Report { .. }
            | DialogKind::ReportLimits(_)
            | DialogKind::Fixes
            | DialogKind::FixConfirm(_)
            | DialogKind::FixView { .. }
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
            | DialogKind::DiscussionEdit { .. }
            | DialogKind::Knowledge(_)
            | DialogKind::ProjectModels(_)
            | DialogKind::UserDefaults(_)
            | DialogKind::ApplyDefaults(_)
            | DialogKind::Profiles(_)
            | DialogKind::Profile { .. }
            | DialogKind::Categories(_)
            | DialogKind::Category { .. }
            | DialogKind::Lenses { .. }
            | DialogKind::Lens { .. }
            | DialogKind::LensDefaults(_)
            | DialogKind::ProjectChecks(_)
            | DialogKind::ProjectCheck { .. }
            | DialogKind::Preferences(_)
            | DialogKind::Delivery(_)
            | DialogKind::Limits(_)
            | DialogKind::Limit(_)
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

    fn check_history_pr(&mut self, screen: &mut Screen) {
        let Some(dialog) = screen.dialog.as_mut() else {
            return;
        };
        let DialogKind::Inspect { id, .. } = dialog.kind else {
            return;
        };
        let Some(receipt) = self.service.history_delivery(id as i64).ok().flatten() else {
            return;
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
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let recorded_url = url.clone();
        self.pr_check = Some(PrCheck {
            task: id,
            url,
            cancelled,
            handle: Some(std::thread::spawn(move || {
                crate::runner::delivery::observe_pr(&paths, &destination, &recorded_url, &stop)
            })),
        });
        dialog.error = "Checking PR status…".into();
    }

    fn poll_history_pr(&mut self, screen: &mut Screen) -> bool {
        if !self
            .pr_check
            .as_ref()
            .and_then(|check| check.handle.as_ref())
            .is_some_and(JoinHandle::is_finished)
        {
            return false;
        }
        let mut check = self.pr_check.take().expect("finished PR check");
        let result = check
            .handle
            .take()
            .expect("PR check handle")
            .join()
            .ok()
            .and_then(Result::ok)
            .is_some_and(|observation| {
                self.service
                    .observe_history_pr(&check.url, observation)
                    .is_ok()
            });
        let Some(dialog) = screen.dialog.as_ref().filter(|dialog| {
            matches!(
                dialog.kind, DialogKind::Inspect { id, section: 6, .. } if id == check.task
            )
        }) else {
            return true;
        };
        let body = self.inspect_body(screen, dialog);
        if let Some(dialog) = &mut screen.dialog {
            dialog.body = body;
            dialog.error = if result {
                String::new()
            } else {
                "PR status unavailable from the remote".into()
            };
        }
        true
    }
}

impl Backend for StoredWorkspace {
    fn act(&mut self, screen: &mut Screen, action: Action) {
        match action {
            Action::CheckHistoryPr => self.check_history_pr(screen),
            Action::Readiness => {
                self.open_readiness(screen);
            }
            Action::Run => {
                self.run(screen);
            }
            Action::Pause => {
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
            Action::Configure
            | Action::ProjectModels
            | Action::UserDefaults
            | Action::Profiles
            | Action::Categories
            | Action::Lenses
            | Action::ProjectChecks
            | Action::Delivery
            | Action::Storage
            | Action::BuildCache => Some(self.open_project_config(screen, action)?),
            Action::ResourceLimits => Some(self.limits_dialog()?),
            Action::EditResourceLimit(limit, scope) => Some(self.limit_editor(limit, scope)?),
            Action::ProjectLensDefaults => Some(self.project_lens_defaults()?),
            Action::SharedCategories => Some(self.open_categories(true)?),
            Action::SharedLenses => Some(self.open_lenses(true)?),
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
            Action::Discussion => target
                .map(|task| crate::discussion_ui::open(&self.service, task.id as i64, None))
                .transpose()?,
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
            Action::Approve | Action::Reject => target
                .map(|task| self.revision_decision(task.id, action == Action::Approve))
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
            Action::Answer => self.answer_form(screen)?,
            Action::DeclineDependency => self.decline_form(screen)?,
            Action::Help => Some(forms::help(&format!(
                "Changes save immediately. {}",
                project_view::HELP
            ))),
            Action::Import => Some(Dialog::new(
                DialogKind::Import,
                "Import task definitions · disk",
                "Read a ktask-tasks-v4 (or v3, v2, v1) TSV export. Preview before committing.\nImports create new tasks, not copied attempt/history records.",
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
        if matches!(dialog.kind, DialogKind::Knowledge(_)) {
            let paths = screen.instance.paths().map_err(|error| error.to_string())?;
            crate::knowledge_ui::apply(&mut self.service, &paths, dialog)?;
            return Ok(false);
        }
        if matches!(
            dialog.kind,
            DialogKind::Discussion { .. } | DialogKind::DiscussionEdit { .. }
        ) {
            let paths = screen.instance.paths().map_err(|error| error.to_string())?;
            crate::discussion_ui::apply(&mut self.service, &paths, dialog)?;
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
                | DialogKind::Categories(_)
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
            return self.save_project_config(screen, dialog);
        }
        if matches!(dialog.kind, DialogKind::Limits(_) | DialogKind::Limit(_)) {
            return self.save_limits_form(screen, dialog);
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
                        queue_override: Some(true),
                    }),
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string())?;
            self.committed(
                screen,
                "Supervisor started · close TUI safely · Pause stops execution",
            );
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
        let approval_continues_queue = matches!(
            dialog.kind,
            DialogKind::RevisionDecision { task, approve: true, .. }
                if screen.current().is_some_and(|current| current.id == task)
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
            if matches!(dialog.kind, DialogKind::DeclineDependency(_)) {
                self.continue_execution(screen, crate::runner::continue_pending_session);
            } else if approval_continues_queue
                || matches!(dialog.kind, DialogKind::Answer(_))
                || (matches!(dialog.kind, DialogKind::MarkDone(_))
                    && self.pending_control.is_none())
            {
                self.continue_execution(screen, crate::runner::continue_after_intervention);
            }
        }
        Ok(result)
    }

    fn stats(&self, screen: &Screen) -> Result<Dialog, String> {
        Ok(Dialog::new(
            DialogKind::Stats,
            "Project statistics",
            &project_view::stats(&self.service, screen.queue.len(), screen.history.len())?,
            vec![],
        ))
    }

    fn tick(&mut self, screen: &mut Screen) -> bool {
        if self.poll_history_pr(screen)
            || self.poll_proposal(screen)
            || self.poll_queue_review(screen)
            || self.poll_control(screen)
        {
            return true;
        }
        if screen.last_tick.elapsed() < REFRESH_INTERVAL {
            return false;
        }
        if let Some(dialog) = &mut screen.dialog {
            if matches!(dialog.kind, DialogKind::QueueReview { .. }) {
                screen.last_tick = Instant::now();
                return queue_review::refresh(&self.service, dialog);
            }
            if !matches!(dialog.kind, DialogKind::Discussion { .. }) {
                return false;
            }
            screen.last_tick = Instant::now();
            return match crate::discussion_ui::refresh(&self.service, dialog) {
                Ok(changed) => changed,
                Err(error) => {
                    dialog.error = error;
                    true
                }
            };
        }
        let changed = self.poll_queue_launch(screen) || self.refresh(screen);
        // A slow snapshot must not make every queued input trigger another
        // snapshot. Leave an input-processing interval after refresh finishes.
        screen.last_tick = Instant::now();
        changed
    }

    fn discussion_available(&self) -> bool {
        true
    }

    fn refresh_readiness(&mut self, screen: &mut Screen) {
        if let Err(error) = self.reload(screen) {
            screen.message(error);
        }
    }

    fn busy(&self) -> bool {
        self.pending_control.is_some() || self.pr_check.is_some()
    }

    fn inspect_body(&self, screen: &Screen, dialog: &Dialog) -> String {
        let DialogKind::Inspect {
            id,
            attempt,
            section,
            ..
        } = dialog.kind
        else {
            return String::new();
        };
        let Some(task) = self.stored.get(&id) else {
            return String::new();
        };
        if section == EvidenceSection::Overview.index() {
            return project_view::history_details(
                task,
                attempt,
                self.service.history_delivery(id as i64),
            );
        }
        match task.attempts.get(attempt) {
            Some(record) => self.inspect_attempt(screen, dialog, task, record),
            None => project_view::inspect_overview(task),
        }
    }

    fn history_pr_available(&self, task: usize) -> bool {
        self.pr_check.is_none()
            && self
                .service
                .history_delivery(task as i64)
                .ok()
                .flatten()
                .is_some_and(|r| r.pr_url.is_some())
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
            EvidenceSection::Reviews => record.steps.iter().any(|step| step.role == "review"),
            EvidenceSection::Failures => record.steps.iter().any(|step| {
                matches!(
                    step.state.as_str(),
                    "failed" | "interrupted" | "changes_requested"
                ) || step.counts.is_some_and(|counts| counts.failed > 0)
            }),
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

    fn information(&self, _screen: &Screen) -> String {
        format!(
            "{}\nA visual workspace for supervising AI coding tasks.\n\nCodex, Claude Code or OpenCode can execute, review and validate tasks.\n\nProduction and development use separate data roots.\n--demo uses simulated tasks. --paths shows data locations.",
            crate::PRODUCT
        )
    }

    fn settings(
        &self,
        screen: &Screen,
        scope: usize,
    ) -> Option<Vec<crate::config_browser::Setting>> {
        Some(StoredWorkspace::settings(self, screen, scope))
    }

    fn config_controls(&self) -> Vec<(&'static str, Action)> {
        vec![
            ("r Recheck", Action::Run),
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
            ("i Report limits", Action::ReportLimits),
            ("E Export settings", Action::ExportSettings),
            ("o Import settings", Action::ImportSettings),
            ("Esc Back", Action::Back),
        ]
    }
}

/// The revision a Models form edits: a draft newer than the selected one, else the selected.
fn models_revision(task: &domain::Task) -> &domain::Revision {
    task.revisions
        .iter()
        .rev()
        .find(|r| r.lifecycle == "draft" && r.number > task.definition().number)
        .unwrap_or_else(|| task.definition())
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
            .map(|t| format!(
                "• {}\n  {}\n  Criteria: {}",
                t.title,
                t.goal,
                t.criteria.join("; ")
            ))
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

fn defaults_preview(defaults: &[Option<ModelConfig>; 4]) -> String {
    ROLES
        .iter()
        .zip(defaults.iter())
        .map(|(role, value)| model::role_setting(role, value.as_ref()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn set_task_execution_model(
    definition: &mut Definition,
    identifier: &str,
    effort: &str,
) -> Result<(), String> {
    let identifier = identifier.trim();
    let effort = effort.trim();
    if !identifier.is_empty() {
        let unchanged = definition.models[0].as_ref().is_some_and(|model| {
            model.identifier().trim() == identifier
                && model.effort.as_deref().unwrap_or_default() == effort
        });
        if !unchanged {
            definition.models[0] = ModelConfig::from_fields(identifier, effort)?;
        }
    } else if !effort.is_empty() {
        let model = definition.models[0]
            .as_mut()
            .ok_or("Set an execution provider/model before setting effort")?;
        model.effort = Some(effort.to_owned());
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_form_names_the_category_or_returns_to_the_kinds_default() {
        use domain::Kind::{Ai, Docs, Human};
        let named = |name: &str| Some(name.to_owned());
        // A new task: Default follows the kind, a choice is kept.
        assert_eq!(chosen_category("Default", &(Ai, None), Docs), Ok(None));
        assert_eq!(chosen_category("art", &(Ai, None), Ai), Ok(named("art")));
        // Editing: the kind changes while the category is left alone, so the new kind's
        // default applies; changing the category too keeps the choice.
        assert_eq!(
            chosen_category("code", &(Ai, named("code")), Docs),
            Ok(None)
        );
        assert_eq!(
            chosen_category("art", &(Ai, named("code")), Docs),
            Ok(named("art"))
        );
        assert_eq!(
            chosen_category("code", &(Ai, named("code")), Ai),
            Ok(named("code"))
        );
        // Human work has no category; choosing one is refused.
        assert_eq!(
            chosen_category("code", &(Ai, named("code")), Human),
            Ok(None)
        );
        assert_eq!(
            chosen_category("Default", &(Ai, named("code")), Human),
            Ok(None)
        );
        assert!(chosen_category("art", &(Ai, named("code")), Human).is_err());
    }

    #[test]
    fn new_task_execution_override_keeps_other_role_defaults() {
        let default = Some(ModelConfig {
            provider: "codex".into(),
            model: "default".into(),
            effort: Some("medium".into()),
        });
        let mut definition = Definition {
            title: "Dummy task".into(),
            goal: "Exercise model selection".into(),
            kind: domain::Kind::Ai,
            category: None,
            lenses: None,
            criteria: vec!["Saved".into()],
            models: std::array::from_fn(|_| default.clone()),
            attempt_limit: Some(3),
            timeout_ms: None,
            stage_timeout_ms: None,
        };
        set_task_execution_model(&mut definition, "dummy/worker", "high").unwrap();
        assert_eq!(
            definition.models[0],
            Some(ModelConfig {
                provider: "dummy".into(),
                model: "worker".into(),
                effort: Some("high".into()),
            })
        );
        assert_eq!(
            definition.models[1..],
            [default.clone(), default.clone(), default]
        );
        assert!(set_task_execution_model(&mut definition, "worker", "high").is_err());
    }

    #[test]
    fn whitespace_execution_fields_keep_configured_default_and_trim_effort() {
        let default = Some(ModelConfig {
            provider: "dummy".into(),
            model: "default".into(),
            effort: Some("medium".into()),
        });
        let mut definition = Definition {
            title: "Dummy task".into(),
            goal: "Use configured model".into(),
            kind: domain::Kind::Ai,
            category: None,
            lenses: None,
            criteria: vec!["Saved".into()],
            models: std::array::from_fn(|_| default.clone()),
            attempt_limit: Some(3),
            timeout_ms: None,
            stage_timeout_ms: None,
        };
        set_task_execution_model(&mut definition, "  \t ", " \t ").unwrap();
        assert_eq!(definition.models[0], default);
        set_task_execution_model(&mut definition, " \t ", "  high \t").unwrap();
        assert_eq!(
            definition.models[0].as_ref().unwrap().effort.as_deref(),
            Some("high")
        );
    }
}
