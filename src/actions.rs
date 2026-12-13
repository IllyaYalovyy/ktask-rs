//! Actions: what the state machine allows, view-only actions, and routing workspace
//! actions to the backend. Task details keep their evidence position per attempt.
use crate::{
    app::{
        Action, App, EvidenceAttemptKey, EvidenceAttemptState, EvidencePosition, EvidenceSection,
        EvidenceSourceKey, View,
    },
    application::EvidenceSearch,
    backend::EvidenceAt,
    dialog::{Dialog, DialogKind, Field},
    presentation::{Kind, Status, Task, TaskAction},
};

impl App {
    /// Reads the figures of the scope Stats shows; a failed read keeps what it had.
    pub(crate) fn reload_stats(&mut self) {
        match self.backend.stats(&self.screen, self.stats.all) {
            Ok(report) => {
                self.stats.report = Some(report);
                self.stats.error = None;
            }
            Err(error) => self.stats.error = Some(error),
        }
        let last = self.stats.entries().len().saturating_sub(1);
        let at = self.stats.selected();
        self.stats.select(at.min(last));
    }

    pub(crate) fn history_pr_offered(&self, dialog: &Dialog) -> bool {
        self.view == View::History
            && matches!(
                dialog.kind,
                DialogKind::Inspect { section, .. } if section == EvidenceSection::Overview.index()
            )
            && dialog.has_recorded_pr
            && self.backend.history_pr_checking().is_none()
    }

    /// What ops summarized about a task, newest first: where each text came from, its
    /// sentence and the text itself. A queue's refusal to start belongs to the current task.
    pub(crate) fn summarized(&self, id: usize) -> Vec<(String, &str, &str)> {
        let Some(task) = self.backend.stored_task(id) else {
            return Vec::new();
        };
        let refusal = self
            .execution_session
            .as_ref()
            .filter(|_| self.current().is_some_and(|current| current.id == id))
            .filter(|session| task.summarized().all(|(.., raw)| raw != session.reason))
            .and_then(|session| {
                let sentence = task.sentence(&session.reason)?;
                Some(("Queue".to_owned(), sentence, session.reason.as_str()))
            });
        let attempts = task
            .summarized()
            .map(|(number, sentence, raw)| (format!("Attempt {number}"), sentence, raw));
        refusal.into_iter().chain(attempts).collect()
    }

    fn open_full_text(&mut self) {
        let Some(id) = self.selected_task().map(|task| task.id) else {
            return;
        };
        let text = self
            .summarized(id)
            .iter()
            .map(|(source, sentence, raw)| format!("{source} · ops summary: {sentence}\n\n{raw}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        self.dialog = Some(Dialog::new(
            DialogKind::FullText,
            &format!("Full text · #{id}"),
            &text,
            vec![],
        ));
    }

    pub fn enabled(&self, action: Action) -> bool {
        if action == Action::Run
            && self
                .readiness
                .as_ref()
                .is_some_and(|report| report.refresh_failed)
        {
            return false;
        }
        let current = self.current();
        let selected = self.selected_task();
        let allows =
            |task: Option<&Task>, step: TaskAction| task.is_some_and(|t| t.status().allows(step));
        let queue_or_current = self.view != View::History;
        match action {
            Action::RaiseResume => {
                matches!(self.view, View::Current | View::Queue)
                    && self.terminal_startup.is_none()
                    && self.supervisor_alive != Some(true)
                    && current.is_some_and(|t| {
                        match self
                            .launch_storage_pause
                            .as_ref()
                            .filter(|pause| pause.task == t.id as i64)
                        {
                            Some(pause) => pause.can_raise(),
                            None => {
                                t.status() == Status::Paused
                                    && t.attempts.last().is_some_and(|a| a.resource.is_some())
                            }
                        }
                    })
            }
            Action::Run => {
                matches!(self.view, View::Current | View::Queue)
                    && self
                        .forward_action()
                        .is_some_and(|step| step != TaskAction::Approve)
            }
            Action::Reply => match self.view {
                View::Current => self.asking().is_some(),
                View::Queue => self.run_shortcut() == Action::Reply,
                _ => false,
            },
            Action::FullText => {
                matches!(self.view, View::Current | View::Queue | View::History)
                    && selected.is_some_and(|task| !self.summarized(task.id).is_empty())
            }
            Action::AskOps => {
                self.view == View::Current
                    && self.backend.discussion_available()
                    && [TaskAction::Stop, TaskAction::Resume, TaskAction::Retry]
                        .into_iter()
                        .any(|step| allows(current, step))
            }
            // A live run can be paused from every screen, not only Current.
            Action::Pause => {
                self.terminal_startup.is_some()
                    || allows(current, TaskAction::Pause)
                    || self.execution_session.as_ref().is_some_and(|session| {
                        // A dormant queue can still start after an intervention.
                        session.observer_enabled
                            || matches!(session.state.as_str(), "running" | "resume_requested")
                    })
            }
            Action::Stop => {
                queue_or_current
                    && (self.view == View::Current && self.terminal_startup.is_some()
                        || allows(self.stop_target(), TaskAction::Stop))
            }
            Action::Restart => {
                queue_or_current
                    && self.terminal_startup.is_none()
                    && self.stop_target().is_some_and(|task| {
                        self.current().is_some_and(|current| current.id == task.id)
                            && task.status().allows(TaskAction::Restart)
                    })
            }
            Action::SetStopAfter => {
                matches!(self.view, View::Current | View::Queue)
                    && allows(selected, TaskAction::SetStopAfter)
            }
            Action::MarkDone => queue_or_current && allows(selected, TaskAction::MarkDone),
            Action::CancelTask => queue_or_current && allows(selected, TaskAction::Cancel),
            Action::Supersede | Action::Breakdown => {
                queue_or_current && allows(selected, TaskAction::Supersede)
            }
            Action::CopyToQueue => {
                self.view == View::History && allows(selected, TaskAction::CopyToQueue)
            }
            // The reply is all a question asks of the owner: Current offers no approval of it.
            Action::Approve | Action::Reject => {
                queue_or_current
                    && selected.is_some_and(|t| {
                        t.approvable_draft().is_some()
                            && (self.view != View::Current || t.escalation.is_none())
                    })
            }
            Action::Models | Action::Edit => queue_or_current && allows(selected, TaskAction::Edit),
            Action::Move => self.view == View::Queue && allows(selected, TaskAction::Move),
            Action::Output => {
                self.view == View::Current && current.is_some_and(|t| !t.attempts.is_empty())
            }
            Action::Workflow => {
                matches!(self.view, View::Current | View::History)
                    && selected.is_some_and(|t| !t.attempts.is_empty())
            }
            Action::Insert | Action::Import => self.view == View::Queue,
            Action::QueueReview => {
                self.view == View::Queue
                    && self.backend.discussion_available()
                    && !self.queue.is_empty()
            }
            Action::Inspect => selected.is_some(),
            Action::Discussion => {
                self.backend.discussion_available()
                    && matches!(self.view, View::Current | View::Queue | View::History)
                    && selected.is_some()
            }
            Action::InspectSection(section) => selected.is_some_and(|task| {
                self.history_evidence_attempt(task, EvidenceSection::from_index(section))
                    .is_some()
            }),
            Action::Clear if self.view == View::Current => {
                self.output != crate::app::Output::Hidden
            }
            Action::Filter | Action::Search | Action::Clear | Action::Export => {
                matches!(self.view, View::Queue | View::History)
            }
            Action::StatsPage(_)
            | Action::StatsScope(_)
            | Action::StatsRefresh
            | Action::StatsRow(_) => self.view == View::Stats,
            Action::OpenProject
            | Action::ProjectKnowledge
            | Action::MoveProject
            | Action::DeleteProject => self.view == View::Projects && self.hub.selected.is_some(),
            Action::OpenProjectRow(id) => {
                self.view == View::Projects && self.hub.rows.iter().any(|row| row.project.id == id)
            }
            Action::RegisterProject => {
                self.view == View::Projects && self.hub.unregistered.is_some()
            }
            _ => true,
        }
    }

    /// Why `action` is unavailable: the task's state names what it offers instead.
    fn unavailable_message(&self, action: Action) -> String {
        const ELSEWHERE: &str =
            "Unavailable here · only the current task can execute; History offers Copy to queue";
        let step = match action {
            Action::Run => self
                .current()
                .and_then(|t| t.status().forward())
                .unwrap_or(TaskAction::Run),
            Action::RaiseResume => {
                return "Raise and resume applies to a current task waiting on a resource limit or storage budget"
                    .into();
            }
            Action::FullText => {
                return "No ops summary here · Enter Details shows the stored text".into();
            }
            Action::AskOps => {
                return "Ops acts on a current task that can stop, resume or retry".into();
            }
            Action::Reply => return "No task asks you a question · d opens Discussion".into(),
            Action::Pause => TaskAction::Pause,
            Action::Stop => TaskAction::Stop,
            Action::Restart => TaskAction::Restart,
            Action::MarkDone => TaskAction::MarkDone,
            Action::SetStopAfter => TaskAction::SetStopAfter,
            Action::CancelTask => TaskAction::Cancel,
            Action::Supersede | Action::Breakdown => TaskAction::Supersede,
            Action::CopyToQueue => TaskAction::CopyToQueue,
            Action::Approve | Action::Reject => TaskAction::Approve,
            Action::Models | Action::Edit => TaskAction::Edit,
            Action::Move => TaskAction::Move,
            Action::InspectSection(section) => {
                let label = EvidenceSection::from_index(section).label().to_lowercase();
                return match self.selected_task() {
                    Some(task) => format!("#{} has no recorded {label} · Enter Details", task.id),
                    None => "Select a History task to inspect its evidence".into(),
                };
            }
            Action::RegisterProject if self.view == View::Projects => {
                return "This folder is already a project".into();
            }
            _ => return ELSEWHERE.into(),
        };
        if matches!(action, Action::Approve | Action::Reject | Action::Run)
            && self.view == View::Current
            && self.current().is_some_and(|task| task.escalation.is_some())
        {
            return "This task asks you a question · w replies".into();
        }
        let target = match action {
            Action::Run | Action::Pause => self.current(),
            Action::Stop | Action::Restart => self.stop_target(),
            _ => self.selected_task(),
        };
        match target {
            Some(task) if !task.status().allows(step) => {
                format!("#{}: {}", task.id, task.status().refusal(step))
            }
            Some(task) if action == Action::Run && task.definition().kind == Kind::Human => {
                format!("#{} is a Human task · D marks it done", task.id)
            }
            Some(_) if action == Action::Run && step == TaskAction::Approve => {
                "Approve a revision first · v approves, n rejects".into()
            }
            Some(_)
                if action == Action::Run
                    && (self.terminal_startup.is_some() || self.supervisor_alive == Some(true)) =>
            {
                "The runner is already working · p pauses, s stops".into()
            }
            Some(task) if matches!(action, Action::Approve | Action::Reject) => {
                format!("#{} has no revision waiting for approval", task.id)
            }
            _ => ELSEWHERE.into(),
        }
    }

    fn clear_view(&mut self) {
        if self.view == View::Current {
            self.output = crate::app::Output::Hidden;
        } else {
            self.catalog_mut().query.clear();
            self.catalog_mut().filter = 0;
            self.reconcile();
        }
    }

    fn open_workflow(&mut self) {
        if let Some(task) = self.selected_task() {
            self.dialog = Some(Dialog::new(
                DialogKind::Events,
                "Attempt workflow",
                &crate::ui::workflow::details(task),
                vec![],
            ));
        }
    }

    pub fn act(&mut self, action: Action) {
        let menu_was_open = self.action_menu.take().is_some();
        if action == Action::MoreActions {
            if !menu_was_open {
                self.action_menu = crate::ui::actions::ActionMenu::open(self);
            }
            return;
        }
        if matches!(action, Action::Copy) {
            self.copy_selection();
            return;
        }
        self.selection.clear();
        let readiness_open = self
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, DialogKind::Readiness));
        if action == Action::Run && readiness_open && !self.enabled(action) {
            return;
        }
        if readiness_open
            && matches!(
                action,
                Action::ProjectChecks
                    | Action::Models
                    | Action::Approve
                    | Action::Reject
                    | Action::Reply
                    | Action::Pause
                    | Action::Stop
                    | Action::Restart
                    | Action::MarkDone
                    | Action::Run
                    | Action::Readiness
            )
        {
            self.dialog = None;
        }
        if self.search_before.is_some() {
            match action {
                Action::Submit => {
                    self.search_before = None;
                }
                Action::Cancel => {
                    if let Some(catalog) = self.search_before.take() {
                        *self.catalog_mut() = catalog;
                    }
                }
                _ => return,
            }
            self.reconcile();
            return;
        }
        if !self.enabled(action) {
            let message = self.unavailable_message(action);
            self.message(message);
            return;
        }
        match action {
            Action::View(view) => self.switch(view),
            Action::About => {
                self.dialog = Some(Dialog::new(
                    DialogKind::About,
                    "About",
                    &self.backend.about(),
                    vec![],
                ));
            }
            Action::ConfigScope(scope) => self.configuration.scope = scope,
            Action::ConfigSelect(index) => self.configuration.select(index),
            Action::ConfigOpen => {
                if let Some(row) = self.configuration.selected() {
                    let (action, field) = (row.action, row.field.clone());
                    self.act(action);
                    if let (Some(label), Some(dialog)) = (field, &mut self.dialog)
                        && let Some(index) =
                            dialog.fields.iter().position(|field| field.label == label)
                    {
                        dialog.focus = index;
                    }
                }
            }
            Action::Back => {
                let previous = self.previous;
                self.switch(previous)
            }
            Action::Quit => self.request_quit(),
            Action::Cancel => {
                self.save_evidence_position();
                self.dialog = None;
            }
            Action::Submit => self.submit_dialog(),
            Action::DiscussionTopic(_) | Action::DiscussionBrief => {
                self.backend.act(&mut self.screen, action)
            }
            Action::EditorRow(_, _) => {} // Mouse coordinates are handled in App::mouse.
            Action::EditorPage(down) => {
                if let Some(dialog) = &mut self.dialog {
                    dialog.page_editor(dialog.focus, down);
                }
            }
            Action::TaskSettings => {
                if let Some(dialog) = &mut self.dialog {
                    dialog.toggle_task_settings();
                }
            }
            Action::Fields(delta) => {
                if let Some(dialog) = &mut self.dialog {
                    dialog.page_fields(delta);
                }
            }
            Action::Field(index) => {
                if let Some(dialog) = &mut self.dialog {
                    dialog.click_field(index);
                }
            }
            Action::Position(delta) => self.adjust_position(delta),
            Action::Scroll(delta) => {
                if let Some(dialog) = &mut self.dialog {
                    dialog.scroll_by(delta);
                }
            }
            Action::MoveDestination(position) => {
                if let Some(dialog) = &mut self.dialog
                    && let DialogKind::Move(proposal) = &mut dialog.kind
                    && proposal.select(position)
                {
                    dialog.error.clear();
                }
            }
            Action::Select(id) => {
                self.catalog_mut().selected = Some(id);
            }
            Action::OpenProjectRow(id) => {
                self.hub.selected = Some(id);
                self.open_project();
            }
            Action::BrowseProjects(key) => self.navigate_projects(key),
            Action::OpenProject => self.open_project(),
            Action::ProjectKnowledge => self.show_project_knowledge(),
            Action::RegisterProject => self.register_form(),
            Action::MoveProject => self.move_form(),
            Action::DeleteProject => self.delete_form(),
            Action::PreviousAttempt | Action::NextAttempt => {
                self.change_attempt(matches!(action, Action::NextAttempt))
            }
            Action::EvidenceSection(delta) => self.change_section(delta),
            Action::EvidencePage(delta) => self.change_page(delta),
            Action::EvidenceChunk(delta) => self.change_evidence_chunk(delta),
            Action::EvidenceArtifact(delta) => self.change_artifact(delta),
            Action::EvidenceStep(delta) => self.change_evidence_step(delta),
            Action::EvidenceOpen(section) => self.open_evidence_section(section),
            Action::FindEvidence => self.find_evidence(),
            Action::RefreshEvidence => self.refresh_evidence(),
            Action::CheckHistoryPr => {
                if self
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| self.history_pr_offered(dialog))
                {
                    self.backend.act(&mut self.screen, action);
                }
            }
            Action::Search => self.search_before = Some(self.catalog().clone()),
            Action::Clear => self.clear_view(),
            Action::Filter => {
                self.catalog_mut().filter = (self.catalog().filter + 1) % 4;
                self.reconcile();
            }
            Action::Follow => self.follow = true,
            Action::Output => {
                self.output = crate::ui::current::next_output(self);
                self.follow = true;
            }
            Action::Workflow => self.open_workflow(),
            Action::Events => {
                self.dialog = Some(Dialog::new(
                    DialogKind::Events,
                    "Project events",
                    &self.events.join("\n"),
                    vec![],
                ))
            }
            Action::Inspect | Action::InspectSection(_) => {
                if let Some(task) = self.selected_task() {
                    let remembered =
                        self.inspected_attempts
                            .get(&(self.view, task.id))
                            .and_then(|remembered| {
                                task.attempts.iter().enumerate().position(|(index, a)| {
                                    a.id.unwrap_or(index as i64) == *remembered
                                })
                            });
                    let (index, section) = match action {
                        Action::InspectSection(section) => {
                            let section = EvidenceSection::from_index(section);
                            let Some(index) = self.history_evidence_attempt(task, section) else {
                                return;
                            };
                            (index, Some(section))
                        }
                        _ => (
                            remembered.unwrap_or_else(|| task.attempts.len().saturating_sub(1)),
                            (self.view == View::History).then_some(EvidenceSection::Overview),
                        ),
                    };
                    let id = task.id;
                    self.open_inspect(id, index, section);
                }
            }
            Action::FullText => self.open_full_text(),
            Action::Copy | Action::MoreActions => unreachable!("handled before dispatch"),
            Action::Readiness => {
                // Readiness describes current, so its task actions use Current's targeting.
                if self.view == View::Queue {
                    self.switch(View::Current);
                }
                self.backend.act(&mut self.screen, action);
            }
            Action::Run | Action::Pause | Action::SetStopAfter | Action::Approve => {
                self.backend.act(&mut self.screen, action);
            }
            Action::Stats => {
                if self.view != View::Stats {
                    // Projects spans the instance; the scope chosen since stays until changed.
                    self.stats.all |= self.view == View::Projects;
                    self.switch(View::Stats);
                }
                self.reload_stats();
            }
            Action::StatsPage(page) => self.stats.show(page),
            Action::StatsScope(all) => {
                self.stats.all = all;
                self.reload_stats();
            }
            Action::StatsRefresh => self.reload_stats(),
            Action::StatsRow(row) => self.stats.select(row),
            Action::Add
            | Action::Insert
            | Action::Edit
            | Action::Move
            | Action::Breakdown
            | Action::QueueReview
            | Action::Discussion
            | Action::Reply
            | Action::AskOps
            | Action::Models
            | Action::Reject
            | Action::Stop
            | Action::Restart
            | Action::MarkDone
            | Action::CancelTask
            | Action::Supersede
            | Action::CopyToQueue
            | Action::Help
            | Action::Configure
            | Action::ProjectModels
            | Action::UserDefaults
            | Action::Profiles
            | Action::Categories
            | Action::Lenses
            | Action::ProjectChecks
            | Action::Delivery
            | Action::Storage
            | Action::ResourceLimits
            | Action::EditResourceLimit(..)
            | Action::ProjectLensDefaults
            | Action::SharedCategories
            | Action::SharedLenses
            | Action::ProjectCategories
            | Action::ProjectLenses
            | Action::ProjectProfile
            | Action::RaiseResume
            | Action::BuildCache
            | Action::Import
            | Action::Export
            | Action::ExportSettings
            | Action::ImportSettings => match self.backend.open(&mut self.screen, action) {
                Ok(Some(dialog)) => self.dialog = Some(dialog),
                Ok(None) => {}
                Err(error) => self.message(error),
            },
        }
    }

    fn adjust_position(&mut self, delta: i32) {
        let Some(dialog) = &self.dialog else {
            return;
        };
        let Some(field) = dialog.position_field() else {
            return;
        };
        let tasks = &self.queue;
        let current = self
            .insertion_position(dialog.fields[field].value.trim(), None)
            .unwrap_or(tasks.len());
        let min = usize::from(tasks.first().is_some_and(|t| t.status() == Status::Running));
        let next = current
            .saturating_add_signed(delta as isize)
            .clamp(min, tasks.len());
        let value = tasks.get(next).map_or(String::new(), |t| t.id.to_string());
        if let Some(dialog) = &mut self.dialog {
            dialog.fields[field].value = value;
            dialog.fields[field].cursor = dialog.fields[field].value.len();
            dialog.scroll = 0;
            dialog.error.clear();
        }
    }

    fn open_inspect(&mut self, id: usize, attempt: usize, section: Option<EvidenceSection>) {
        if self.task(id).is_none() {
            return;
        }
        let key = self.evidence_attempt_key(id, attempt);
        if !self.evidence_attempts.contains_key(&key) {
            // A task without attempts has no output to ask about.
            let recorded = self
                .task(id)
                .is_some_and(|task| task.attempts.get(attempt).is_some());
            let found = if recorded {
                self.backend.watermark(key.attempt)
            } else {
                Ok(0)
            };
            let watermark = match found {
                Ok(watermark) => watermark,
                Err(error) => {
                    self.message(error);
                    return;
                }
            };
            self.evidence_attempts.insert(
                key,
                EvidenceAttemptState {
                    watermark,
                    section: EvidenceSection::Output,
                    ..Default::default()
                },
            );
        }
        let mut state = self.evidence_attempts[&key].clone();
        if let Some(section) = section {
            state.select_section(section);
        }
        if self.view == View::History && !self.history_section_available(id, attempt, state.section)
        {
            state.select_section(EvidenceSection::Overview);
        }
        let source = self.evidence_source_key(key, state.section, state.artifact, state.step);
        let position = self
            .evidence_positions
            .get(&source)
            .cloned()
            .unwrap_or_default();
        let mut dialog = Dialog::new(
            DialogKind::Inspect {
                id,
                attempt,
                section: state.section.index(),
                page: position.page,
                chunk: position.chunk,
                artifact: state.artifact,
                step: state.step,
                match_sequence: position.match_sequence,
                search_active: false,
                jump_to_match: false,
                watermark: state.watermark,
                search: position.search,
                excerpt: position.excerpt,
            },
            "Task details / attempts",
            "",
            self.backend
                .find_label(state.section)
                .map_or_else(Vec::new, |label| vec![Field::text(label, &position.query)]),
        );
        dialog.set_inspect_body(self.backend.inspect_body(&self.screen, &dialog));
        dialog.scroll = position.scroll;
        self.dialog = Some(dialog);
    }

    /// Rebuild the open details dialog's body after its position or search changed.
    pub(crate) fn refresh_inspect_body(&mut self) {
        let body = match &self.dialog {
            Some(
                dialog @ Dialog {
                    kind: DialogKind::Inspect { .. },
                    ..
                },
            ) => self.backend.inspect_body(&self.screen, dialog),
            _ => return,
        };
        if let Some(dialog) = &mut self.dialog {
            dialog.set_inspect_body(body);
        }
    }

    fn evidence_attempt_key(&self, task: usize, attempt: usize) -> EvidenceAttemptKey {
        EvidenceAttemptKey {
            view: self.view,
            task,
            attempt: self
                .task(task)
                .and_then(|t| t.attempts.get(attempt))
                .and_then(|a| a.id)
                .unwrap_or(attempt as i64),
        }
    }

    fn evidence_source_key(
        &self,
        attempt: EvidenceAttemptKey,
        section: EvidenceSection,
        artifact: usize,
        step: usize,
    ) -> EvidenceSourceKey {
        EvidenceSourceKey {
            attempt,
            section,
            artifact: if section == EvidenceSection::Transcripts {
                self.backend.artifact_id(attempt.attempt, artifact)
            } else {
                None
            },
            step: matches!(
                section,
                EvidenceSection::Reviews | EvidenceSection::Failures
            )
            .then_some(step),
        }
    }

    /// The open details dialog's attempt, if one is open.
    fn inspected(&self) -> Option<EvidenceAt> {
        let Some(Dialog {
            kind:
                DialogKind::Inspect {
                    id,
                    attempt,
                    watermark,
                    ..
                },
            ..
        }) = self.dialog
        else {
            return None;
        };
        self.task(id)?.attempts.get(attempt)?;
        Some(EvidenceAt {
            task: id,
            index: attempt,
            attempt: self.evidence_attempt_key(id, attempt).attempt,
            watermark,
        })
    }

    fn save_evidence_position(&mut self) {
        let Some(dialog) = &self.dialog else {
            return;
        };
        let DialogKind::Inspect {
            id,
            attempt,
            section,
            page,
            chunk,
            artifact,
            step,
            match_sequence,
            watermark,
            ref search,
            ref excerpt,
            ..
        } = dialog.kind
        else {
            return;
        };
        let section = EvidenceSection::from_index(section);
        let key = self.evidence_attempt_key(id, attempt);
        let source = self.evidence_source_key(key, section, artifact, step);
        let mut state = self
            .evidence_attempts
            .get(&key)
            .cloned()
            .unwrap_or_default();
        state.select_section(section);
        state.select_step(step);
        state.artifact = artifact;
        state.watermark = watermark;
        let position = EvidencePosition {
            page,
            chunk,
            scroll: dialog.scroll,
            match_sequence,
            query: dialog
                .fields
                .first()
                .map(|field| field.value.clone())
                .unwrap_or_default(),
            search: search.clone(),
            excerpt: excerpt.clone(),
        };
        self.evidence_attempts.insert(key, state);
        let view = self.view;
        self.inspected_attempts.insert((view, id), key.attempt);
        self.evidence_positions.insert(source, position);
    }

    /// Save the position, change the attempt's evidence state, and reopen at it.
    fn reopen_inspect(&mut self, change: impl FnOnce(&mut EvidenceAttemptState)) {
        let Some(at) = self.inspected() else {
            return;
        };
        self.save_evidence_position();
        let key = self.evidence_attempt_key(at.task, at.index);
        if let Some(state) = self.evidence_attempts.get_mut(&key) {
            change(state);
        }
        self.open_inspect(at.task, at.index, None);
    }

    fn change_attempt(&mut self, next: bool) {
        let Some(at) = self.inspected() else {
            return;
        };
        let last = self
            .task(at.task)
            .map_or(0, |t| t.attempts.len().saturating_sub(1));
        let index = if next {
            (at.index + 1).min(last)
        } else {
            at.index.saturating_sub(1)
        };
        if index != at.index {
            let section = self.dialog.as_ref().and_then(|dialog| match dialog.kind {
                DialogKind::Inspect { section, .. }
                    if section == EvidenceSection::Overview.index() =>
                {
                    Some(EvidenceSection::Overview)
                }
                _ => None,
            });
            self.save_evidence_position();
            self.open_inspect(at.task, index, section);
        }
    }

    fn open_evidence_section(&mut self, section: usize) {
        let section = EvidenceSection::from_index(section);
        if self.view != View::History {
            self.reopen_inspect(|state| state.select_section(section));
            return;
        }
        let Some(Dialog {
            kind: DialogKind::Inspect { id, attempt, .. },
            ..
        }) = &self.dialog
        else {
            return;
        };
        let (id, attempt) = (*id, *attempt);
        if self.history_section_available(id, attempt, section) {
            self.save_evidence_position();
            self.open_inspect(id, attempt, Some(section));
        }
    }

    pub(crate) fn history_section_available(
        &self,
        id: usize,
        index: usize,
        section: EvidenceSection,
    ) -> bool {
        if section == EvidenceSection::Overview {
            return true;
        }
        self.task(id)
            .and_then(|task| task.attempts.get(index))
            .is_some_and(|attempt| {
                self.backend.has_history_evidence(
                    &self.screen,
                    EvidenceAt {
                        task: id,
                        index,
                        attempt: attempt.id.unwrap_or(index as i64),
                        watermark: 0,
                    },
                    section,
                )
            })
    }

    fn history_evidence_attempt(&self, task: &Task, section: EvidenceSection) -> Option<usize> {
        (0..task.attempts.len())
            .rev()
            .find(|&index| self.history_section_available(task.id, index, section))
    }

    fn change_section(&mut self, delta: i32) {
        let Some(Dialog {
            kind:
                DialogKind::Inspect {
                    id,
                    attempt,
                    section,
                    ..
                },
            ..
        }) = self.dialog
        else {
            return;
        };
        if self.view == View::History {
            let sections = EvidenceSection::HISTORY
                .into_iter()
                .filter(|&section| self.history_section_available(id, attempt, section))
                .collect::<Vec<_>>();
            if let Some(current) = sections
                .iter()
                .position(|candidate| candidate.index() == section)
                && let Some(next) = current
                    .checked_add_signed(delta as isize)
                    .and_then(|index| sections.get(index))
            {
                self.open_evidence_section(next.index());
            }
        } else {
            let next = section.saturating_add_signed(delta as isize).min(5);
            self.open_evidence_section(next);
        }
    }

    fn change_evidence_step(&mut self, delta: i32) {
        let (
            Some(at),
            Some(Dialog {
                kind: DialogKind::Inspect { section, step, .. },
                ..
            }),
        ) = (self.inspected(), &self.dialog)
        else {
            return;
        };
        if !matches!(section, 4 | 5) {
            return;
        }
        let (section, step) = (*section, *step);
        let count = match self.backend.step_count(&self.screen, at, section == 4) {
            Ok(count) => count,
            Err(error) => {
                self.message(error);
                return;
            }
        };
        let next = step
            .saturating_add_signed(delta as isize)
            .min(count.saturating_sub(1));
        if next != step {
            self.reopen_inspect(|state| state.select_step(next));
        }
    }

    fn refresh_evidence(&mut self) {
        if self.view == View::History {
            return;
        }
        let Some(at) = self.inspected() else {
            return;
        };
        let watermark = match self.backend.watermark(at.attempt) {
            Ok(value) => value,
            Err(error) => {
                self.message(error);
                return;
            }
        };
        self.save_evidence_position();
        let key = self.evidence_attempt_key(at.task, at.index);
        if let Some(state) = self.evidence_attempts.get_mut(&key) {
            state.watermark = watermark;
        }
        let output = self.evidence_source_key(key, EvidenceSection::Output, 0, 0);
        self.evidence_positions.remove(&output);
        self.open_inspect(at.task, at.index, None);
    }

    fn find_evidence(&mut self) {
        let (Some(at), Some(dialog)) = (self.inspected(), &self.dialog) else {
            return;
        };
        let DialogKind::Inspect {
            section,
            artifact,
            ref search,
            ..
        } = dialog.kind
        else {
            return;
        };
        let query = dialog
            .fields
            .first()
            .map(|f| f.value.trim().to_owned())
            .unwrap_or_default();
        if query.is_empty() {
            return;
        }
        if section >= 3 {
            self.message("Find is available in Results, Output and Transcripts");
            return;
        }
        let result = self.backend.search(
            &self.screen,
            at,
            EvidenceSection::from_index(section),
            artifact,
            &query,
            search.clone(),
        );
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let DialogKind::Inspect {
            page,
            chunk,
            match_sequence,
            search_active,
            jump_to_match,
            search,
            excerpt,
            ..
        } = &mut dialog.kind
        else {
            return;
        };
        *search_active = false;
        match result {
            Ok(EvidenceSearch::Found(found, next)) => {
                *page = found.page;
                *chunk = found.chunk;
                *match_sequence = Some(found.sequence);
                *search = next;
                *excerpt = found.excerpt;
                *jump_to_match = true;
                dialog.error.clear();
                dialog.scroll = 0;
            }
            Ok(EvidenceSearch::Continue(next)) => {
                *search = next;
                *match_sequence = None;
                excerpt.clear();
                dialog.error = "Search continues · press Enter or Find".into();
            }
            Ok(EvidenceSearch::Exhausted) => {
                *search = Default::default();
                *match_sequence = None;
                excerpt.clear();
                dialog.error = "No matching evidence recorded · Find restarts".into();
            }
            Err(error) => {
                dialog.error = error;
                return;
            }
        }
        self.refresh_inspect_body();
    }

    fn change_artifact(&mut self, delta: i32) {
        let (
            Some(at),
            Some(Dialog {
                kind:
                    DialogKind::Inspect {
                        section: 2,
                        artifact,
                        ..
                    },
                ..
            }),
        ) = (self.inspected(), &self.dialog)
        else {
            return;
        };
        if delta == 0 {
            return;
        }
        let artifact = *artifact;
        let count = match self.backend.artifact_count(at.attempt) {
            Ok(value) => value,
            Err(error) => {
                self.message(error);
                return;
            }
        };
        let next = artifact
            .saturating_add_signed(delta as isize)
            .min(count.saturating_sub(1));
        self.reopen_inspect(|state| state.artifact = next);
    }

    fn change_page(&mut self, delta: i32) {
        let (
            Some(at),
            Some(Dialog {
                kind:
                    DialogKind::Inspect {
                        section,
                        page,
                        artifact,
                        ..
                    },
                ..
            }),
        ) = (self.inspected(), &self.dialog)
        else {
            return;
        };
        if delta == 0 || !matches!(section, 0 | 2) {
            return;
        }
        let (section, page, artifact) = (*section, *page, *artifact);
        let limit = match self.backend.page_count(
            &self.screen,
            at,
            EvidenceSection::from_index(section),
            artifact,
        ) {
            Ok(value) => value,
            Err(error) => {
                self.message(error);
                return;
            }
        };
        let next = page
            .saturating_add_signed(delta as isize)
            .min(limit.saturating_sub(1));
        if next == page {
            return;
        }
        if let Some(dialog) = &mut self.dialog {
            if let DialogKind::Inspect {
                page,
                chunk,
                excerpt,
                ..
            } = &mut dialog.kind
            {
                *page = next;
                *chunk = 0;
                excerpt.clear();
            }
            dialog.scroll = 0;
        }
        self.refresh_inspect_body();
    }

    fn change_evidence_chunk(&mut self, delta: i32) {
        let (
            Some(at),
            Some(Dialog {
                kind:
                    DialogKind::Inspect {
                        section: 0,
                        page,
                        chunk,
                        ..
                    },
                ..
            }),
        ) = (self.inspected(), &self.dialog)
        else {
            return;
        };
        let (page, chunk) = (*page, *chunk);
        let limit = match self.backend.chunk_count(at, page) {
            Ok(value) => value,
            Err(error) => {
                self.message(error);
                return;
            }
        };
        let next = chunk
            .saturating_add_signed(delta as isize)
            .min(limit.saturating_sub(1));
        if next == chunk {
            return;
        }
        if let Some(dialog) = &mut self.dialog {
            if let DialogKind::Inspect { chunk, excerpt, .. } = &mut dialog.kind {
                *chunk = next;
                excerpt.clear();
            }
            dialog.scroll = 0;
        }
        self.refresh_inspect_body();
    }

    fn request_quit(&mut self) {
        use crate::application::situation::Next;

        if self.supervisor_alive == Some(true)
            && self
                .current_situation
                .as_ref()
                .is_some_and(|state| state.next() == Next::Automatic)
        {
            self.dialog = Some(Dialog::new(
                DialogKind::Quit,
                "Quit ktask?",
                "The background supervisor keeps running after you quit.",
                vec![],
            ));
        } else {
            self.quit = true;
        }
    }

    fn submit_dialog(&mut self) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let applied = match dialog.kind {
            DialogKind::Quit => {
                self.quit = true;
                Ok(true)
            }
            DialogKind::RegisterProject => self.register_project(&dialog).map(|()| true),
            DialogKind::MoveProject => self.move_project(&dialog).map(|()| true),
            DialogKind::DeleteProject => self.delete_project(&dialog).map(|()| true),
            _ => self.backend.apply(&mut self.screen, &mut dialog),
        };
        match applied {
            Ok(true) => {}
            Ok(false) => self.dialog = Some(dialog),
            Err(error) => {
                dialog.error = error;
                self.dialog = Some(dialog);
            }
        }
        self.reconcile();
    }
}
