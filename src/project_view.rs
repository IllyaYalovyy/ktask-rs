//! Reads stored projects and prepares their screens, forms and task details.
use crate::{
    app::{Action, EvidenceSection, Screen},
    application::{self as domain, Service, session::ExecutionSession, usage_report::UsageTotals},
    dialog::{Dialog, DialogKind, Field},
    forms,
    instance::Paths,
    lens_ui,
    presentation::{
        self as model,
        task_text::{self, Detail},
    },
    readiness::Readiness,
};
use std::fmt::Write as _;
use std::{collections::BTreeMap, path::Path};

pub(crate) const APPROVAL: &str = "Approval";

/// Everything the screens are drawn from, as one read of the store.
pub(crate) struct ProjectData {
    pub session: Option<ExecutionSession>,
    pub workflow_config: domain::workflow::Config,
    pub launch_storage_pause: Option<domain::retention::LaunchStoragePause>,
    pub queue: Vec<domain::Task>,
    pub history: Vec<domain::Task>,
    /// Newest first.
    pub events: Vec<domain::Event>,
    pub supervisor_alive: bool,
    pub observer_alive: bool,
    pub runner_registered: bool,
    pub draft_preparation: Option<String>,
}

pub(crate) fn read(service: &mut Service, paths: &Paths) -> Result<ProjectData, String> {
    let service = std::cell::RefCell::new(service);
    let alive = || crate::runner::supervisor_alive(&service.borrow()).map_err(|e| e.to_string());
    while_unchanged(alive, |supervisor_alive| {
        let service = &mut **service.borrow_mut();
        // Recover a pending Pause or orphaned attempt before rendering.
        if !supervisor_alive {
            crate::runner::control::settle(service, paths).map_err(|e| e.to_string())?;
            crate::runner::control::finish_pending(service).map_err(|e| e.to_string())?;
        }
        let snapshot = service.snapshot_brief().map_err(|e| e.to_string())?;
        let launch_storage_pause = service.launch_storage_pause().map_err(|e| e.to_string())?;
        Ok(ProjectData {
            session: snapshot.session,
            workflow_config: snapshot.workflow_config,
            launch_storage_pause,
            queue: snapshot.queue,
            history: snapshot.history,
            events: snapshot.events,
            supervisor_alive,
            runner_registered: crate::runner::registration::active(paths, service.project_id)
                .map_err(|e| e.to_string())?
                .is_some(),
            observer_alive: crate::runner::registration::observer_alive(paths)
                .map_err(|e| e.to_string())?,
            draft_preparation: if crate::runner::queue_review::active(paths, service.project_id)
                .map_err(|e| e.to_string())?
                .is_some()
            {
                service
                    .draft_preparation_status()
                    .map_err(|e| e.to_string())?
            } else {
                None
            },
        })
    })
}

/// Reads again until the supervisor's liveness is the same before and after, so
/// a supervisor that just exited is not rendered with its earlier running state.
fn while_unchanged<T>(
    mut alive: impl FnMut() -> Result<bool, String>,
    mut read: impl FnMut(bool) -> Result<T, String>,
) -> Result<T, String> {
    let mut before = alive()?;
    loop {
        let value = read(before)?;
        let after = alive()?;
        if after == before {
            return Ok(value);
        }
        before = after;
    }
}

/// Why the current task's latest launch failed, when it did.
pub(crate) fn launch_issue(
    service: &Service,
    current: Option<i64>,
) -> Result<Option<String>, String> {
    current.map_or(Ok(None), |id| {
        service.latest_launch_issue(id).map_err(|e| e.to_string())
    })
}

/// Replaces the screen's projection with `data`, keeping view, selection and scroll; a new
/// current task starts on its own output. Returns the stored tasks behind the projection.
pub(crate) fn show(
    screen: &mut Screen,
    data: ProjectData,
) -> Result<BTreeMap<usize, domain::Task>, String> {
    let project = |tasks: &[domain::Task]| {
        tasks
            .iter()
            .map(crate::projection::project_task)
            .collect::<Result<Vec<_>, _>>()
    };
    let (queue, history) = (project(&data.queue)?, project(&data.history)?);
    let previous = screen.current().map(|t| t.id);
    let stored = data
        .queue
        .into_iter()
        .chain(data.history)
        .map(|t| (t.id as usize, t))
        .collect();
    screen.execution_session = data.session;
    screen.workflow_config = data.workflow_config;
    screen.launch_storage_pause = data.launch_storage_pause;
    screen.supervisor_alive = Some(data.supervisor_alive);
    screen.queue = queue;
    screen.draft_preparation = data.draft_preparation;
    screen.history = history;
    screen.task_events = screen
        .current()
        .map_or_else(Vec::new, |task| activity(task, &data.events));
    if let Some(task) = screen
        .execution_session
        .as_ref()
        .filter(|session| session.state == "stopped")
        .and_then(|session| session.stopped_after_task)
        && screen.current().is_some()
    {
        screen
            .task_events
            .insert(0, format!("Stopped after task #{task} completed"));
    }
    screen.events = data.events.into_iter().map(|event| event.message).collect();
    if screen.current().map(|t| t.id) != previous {
        screen.reset_current_output();
    }
    screen.reconcile();
    Ok(stored)
}

fn activity(task: &model::Task, events: &[domain::Event]) -> Vec<String> {
    let attempt = task.attempts.last();
    let id = attempt.and_then(|a| a.id);
    let path = attempt.and_then(|a| a.workflow.as_ref());
    let current = path
        .and_then(|path| path.current)
        .map(|current| current.stage);
    let task_prefix = format!("#{} ", task.id);
    let mut truncated = attempt.and_then(|a| a.truncated.as_ref());
    events
        .iter()
        .filter(|event| {
            event
                .task_id
                .is_none_or(|task_id| task_id == task.id as i64)
                || event.kind == "task.created"
                    && task
                        .follow_ups
                        .iter()
                        .any(|(id, _)| Some(*id as i64) == event.task_id)
        })
        .filter_map(|event| {
            let live = event.attempt_id.is_some() && event.attempt_id == id;
            match event.kind.as_str() {
                "workflow.progress" => {
                    let (label, _) = event
                        .message
                        .strip_prefix("Workflow · ")?
                        .split_once(" · repair round ")?;
                    let stage = domain::workflow::event_stage(label)?;
                    (Some(stage) != current || !live).then(|| format!("Entered {}", stage.label()))
                }
                "launch" if event.level == "info" => None,
                "task.created" => event.task_id.map(|id| {
                    if id == task.id as i64 {
                        "Task created".into()
                    } else {
                        format!("Follow-up #{id} filed")
                    }
                }),
                "attempt.waiting"
                    if live
                        && attempt.and_then(|a| a.question.as_deref())
                            == Some(event.message.as_str()) =>
                {
                    None
                }
                "attempt.waiting" if live && task.waiting_for_limit() => None,
                kind if kind.starts_with("dependency.")
                    && task.status() == model::Status::NeedsDependency =>
                {
                    None
                }
                "attempt.failed" if live && task.status() == model::Status::Failed => None,
                "attempt.paused" if live && task.status() == model::Status::Paused => None,
                "evidence.truncated" if live => truncated.take().map(|evidence| {
                    format!(
                        "Truncated evidence {}/{}",
                        evidence.archived_files, evidence.total_files
                    )
                }),
                _ => Some(if event.task_id.is_some() {
                    event
                        .message
                        .strip_prefix(&task_prefix)
                        .unwrap_or(&event.message)
                        .to_owned()
                } else {
                    event.message.clone()
                }),
            }
        })
        .collect()
}

/// The Readiness dialog for the report on screen.
pub(crate) fn readiness_dialog(screen: &Screen, launch_issue: Option<&str>) -> Dialog {
    let report = screen
        .readiness
        .clone()
        .unwrap_or_else(|| Readiness::refresh_error("Not inspected yet"));
    if report.live {
        return Dialog::new(
            DialogKind::Readiness,
            "Execution readiness",
            &report.lines.join("\n"),
            vec![],
        );
    }
    let heading = match screen.current_situation {
        Some(domain::situation::Situation::Capacity) => "Capacity limit".into(),
        Some(domain::situation::Situation::Answer) => "Needs input · answer to continue".into(),
        _ if report.blockers == 0 => "Can run · 0 blocker(s)".into(),
        _ => format!("Run blocked · {} blocker(s)", report.blockers),
    };
    let mut body = format!("{heading}\n\n{}", report.lines.join("\n"));
    if let Some(issue) = launch_issue
        && !report.refresh_failed
    {
        body.push_str(&format!("\n\nLast launch failure: {issue}"));
    }
    if let Some(session) = &screen.execution_session
        && !report.refresh_failed
        && session.state != "running"
        && session.state != "completed"
    {
        body.push_str(&format!("\n\nQueue: {}", session.state));
        if session.state != "paused" || !report.revision_adoption_blocked {
            body.push_str(&format!(" · {}", session.reason));
        }
    }
    body.push_str("\n\nAfter fixing setup, Refresh here or press r on Current. Inspection creates no attempt.");
    Dialog::new(DialogKind::Readiness, "Execution readiness", &body, vec![])
}

/// The Statistics dialog's text.
pub(crate) fn stats(service: &Service, queued: usize, finished: usize) -> Result<String, String> {
    let usage = service.project_usage().map_err(|e| e.to_string())?;
    let timing = service.project_timing().map_err(|e| e.to_string())?;
    let limits = service.resource_limit_stats().map_err(|e| e.to_string())?;
    Ok(format!(
        "Queue: {queued}\nHistory: {finished}\nAttempts: {} ({} failed/interrupted)\nActive time: {}\nWaiting time: {}\nProject usage: {}\n{}Human tasks are marked done without AI attempts.",
        timing.attempts,
        timing.failed,
        domain::limits::elapsed(timing.active_ms),
        domain::limits::elapsed(timing.waiting_ms),
        usage.label(),
        crate::application::resource_breach::limit_lines(&limits)
    ))
}

pub(crate) fn usage(stored: Option<&domain::Task>) -> UsageTotals {
    stored.map(task_text::usage).unwrap_or_default()
}

/// The names a task form offers.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct FormChoices {
    pub categories: Vec<String>,
    pub lenses: Vec<String>,
    /// The lenses a new task takes by default.
    pub lens_defaults: Vec<String>,
}

impl FormChoices {
    pub fn read(service: &Service) -> Self {
        Self {
            categories: service
                .categories()
                .unwrap_or_default()
                .into_iter()
                .map(|entry| entry.category.name)
                .collect(),
            lenses: lens_ui::available(service.lenses().unwrap_or_default()),
            lens_defaults: service.lens_defaults().unwrap_or_default(),
        }
    }
}

/// Add, Insert or Edit with approval, work category and review lenses.
pub(crate) fn task_form(
    screen: &Screen,
    action: Action,
    stored: &BTreeMap<usize, domain::Task>,
    choices: &FormChoices,
    execution_default: Option<&domain::ModelConfig>,
) -> Dialog {
    let task = screen.target(action).filter(|_| action == Action::Edit);
    let body = if task.is_none() {
        "Needs review saves a draft."
    } else {
        "Needs review saves a draft. Previous ready revisions stay usable."
    };
    let stored = task.and_then(|task| stored.get(&task.id));
    let criteria = stored.map_or(&[][..], |task| {
        task.definition().definition.criteria.as_slice()
    });
    let mut dialog = forms::task(action, task, body, Field::criteria(forms::CHECK, criteria));
    let ready = stored.is_none_or(|t| t.definition().lifecycle == "ready");
    dialog.fields.push(Field::choice(
        APPROVAL,
        &["Ready", "Needs review"],
        if ready { "Ready" } else { "Needs review" },
    ));
    let current = stored.and_then(|t| t.definition().definition.category.clone());
    let mut names = vec![forms::DEFAULT_CATEGORY.to_owned()];
    names.extend(choices.categories.iter().cloned());
    if let Some(name) = current.as_ref().filter(|n| !names.contains(n)) {
        names.push(name.clone());
    }
    let pinned = stored.and_then(|task| task.definition().definition.models[0].as_ref());
    let mut settings = forms::execution_fields(
        &pinned
            .map(domain::ModelConfig::identifier)
            .unwrap_or_default(),
        pinned
            .and_then(|model| model.effort.as_deref())
            .unwrap_or_default(),
    );
    settings.push(Field::choice(
        forms::CATEGORY,
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
        current.as_deref().unwrap_or(forms::DEFAULT_CATEGORY),
    ));
    settings.extend(lens_slots(stored, choices));
    let identifier = execution_default.map(domain::ModelConfig::identifier);
    let execution = forms::execution_preview(
        identifier
            .as_deref()
            .zip(execution_default)
            .map(|(identifier, model)| (identifier, model.effort.as_deref())),
    );
    let lenses = lens_ui::defaults_text(&choices.lens_defaults);
    let categories = [model::Kind::Ai, model::Kind::Docs, model::Kind::Human]
        .map(|kind| {
            let category = domain::categories::Category::for_kind(self::kind(kind.label()));
            let name = category
                .as_ref()
                .map_or("none", |category| category.name.as_str());
            format!("{} → {name}", kind.label())
        })
        .join(", ");
    dialog.task_settings(
        format!("{execution}\nDefault category: {categories}\nDefault review lenses: {lenses}"),
        settings,
    );
    dialog.remember_category();
    dialog.expected = stored.map(versioned);
    dialog
}

/// The review lens choice of a task form: the project default for a new task, the pinned
/// lenses (or an explicit ordinary review) for an edited one.
fn lens_slots(stored: Option<&domain::Task>, choices: &FormChoices) -> Vec<Field> {
    let pinned: Vec<String> = stored
        .map(|t| {
            t.definition()
                .lenses
                .iter()
                .map(|lens| lens.name.clone())
                .collect()
        })
        .unwrap_or_default();
    // An edited task with no pinned lenses keeps the ordinary single review.
    let mut fields = lens_ui::slots(&pinned, &choices.lenses, true);
    if stored.is_some() && pinned.is_empty() {
        fields[0].value = lens_ui::NO_LENS.into();
    }
    fields
}

pub(crate) fn versioned(task: &domain::Task) -> domain::VersionedTask {
    domain::VersionedTask {
        id: task.id,
        version: task.version,
    }
}

pub(crate) fn with_version(
    mut dialog: Dialog,
    stored: &BTreeMap<usize, domain::Task>,
    id: usize,
) -> Dialog {
    dialog.expected = stored.get(&id).map(versioned);
    dialog
}

pub(crate) fn kind(label: &str) -> domain::Kind {
    match model::Kind::from_label(label) {
        Some(model::Kind::Human) => domain::Kind::Human,
        Some(model::Kind::Docs) => domain::Kind::Docs,
        _ => domain::Kind::Ai,
    }
}

pub(crate) fn before_id(text: &str) -> Result<Option<i64>, String> {
    if text.is_empty() {
        Ok(None)
    } else {
        text.trim_start_matches('#')
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| "Enter a task ID or leave blank for end of Queue".into())
    }
}

/// "#3 stopped · back to Pending", naming the stash that holds the attempt's changes.
pub(crate) fn control_notice(id: i64, action: Action, stash: Option<String>) -> String {
    let done = forms::control_done(action);
    match stash {
        Some(stash) => format!("#{id} {done} · changes stashed as \"{stash}\" (git stash list)"),
        None => format!("#{id} {done}"),
    }
}

/// The text of the Help dialog's task commands.
pub(crate) const HELP: &str = "r runs the current task in a background supervisor; p pauses it.\nr on a paused task resumes the same attempt; on a failed task it retries, keeping the code and restarting the limits.\ns Stop returns any live task to Pending and stashes its uncommitted changes; the next Run starts fresh. T Restart also starts it again from current HEAD.\nD marks any unfinished task done. Pending tasks can be cancelled (x) or superseded (R); History offers C Copy to queue.\nChecks gate every result; review and validation judge it once the checks pass.\n0 Projects lists every project of this instance; Enter opens one, and each keeps its own queue and background runner. There m points a project at another folder and D deletes one permanently.";

/// Which part of an attempt's evidence a details dialog shows.
pub(crate) struct EvidencePageAt<'a> {
    pub attempt: i64,
    pub section: EvidenceSection,
    pub page: usize,
    pub chunk: usize,
    pub artifact: usize,
    pub step: usize,
    pub selected_match: Option<(i64, &'a str)>,
    pub watermark: i64,
}

/// One bounded page of stored evidence; `state` is the instance's state directory.
pub(crate) fn evidence(service: &Service, state: &Path, at: &EvidencePageAt<'_>) -> String {
    let record = at.attempt;
    match at.section {
        EvidenceSection::Overview => unreachable!("the task overview has no evidence page"),
        EvidenceSection::Output => {
            service.browse_output_at(record, at.page, at.chunk, at.selected_match, at.watermark)
        }
        EvidenceSection::Results => service.browse_results(record),
        EvidenceSection::Transcripts => {
            service.browse_transcript(record, at.artifact, at.page, state)
        }
        EvidenceSection::Summary => service.browse_step_outline(record),
        EvidenceSection::Reviews => service.browse_step_group(record, true, at.step),
        EvidenceSection::Failures => service.browse_step_group(record, false, at.step),
    }
    .unwrap_or_else(|error| format!("Evidence unavailable: {error}"))
}

/// The details body of one attempt around its evidence page.
pub(crate) fn inspect_attempt(
    dialog: &Dialog,
    task: &domain::Task,
    record: &domain::Attempt,
    evidence: &str,
) -> String {
    let DialogKind::Inspect {
        attempt,
        section,
        ref excerpt,
        ..
    } = dialog.kind
    else {
        return String::new();
    };
    let outcome = outcome_line(record).unwrap_or_else(|| {
        record
            .outcome
            .as_deref()
            .unwrap_or("No outcome recorded")
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    });
    let truncated = record
        .truncated_evidence
        .as_ref()
        .map_or_else(String::new, |evidence| format!("\n{}", evidence.label()));
    let heading = format!(
        "Attempt {} / {} · #{} · revision {} · {}\nOutcome: {outcome}{truncated}",
        attempt + 1,
        task.attempts.len(),
        record.id,
        record.revision,
        record.state,
    );
    if section >= 3 {
        let reason = if section == 5 {
            format!(
                "Failure category: {}\nReason: {}\n",
                record.failure_category.as_deref().unwrap_or("not recorded"),
                record
                    .report
                    .as_deref()
                    .unwrap_or("No attempt report recorded")
            )
        } else {
            String::new()
        };
        return format!(
            "#{} {}\n{heading}\n{reason}\n{evidence}",
            task.id,
            task.definition().definition.title,
        );
    }
    let revision = task
        .revisions
        .iter()
        .find(|revision| revision.number == record.revision)
        .unwrap_or_else(|| task.definition());
    format!(
        "{heading}\n{}{}{evidence}\n\nAttempt inputs: revision {} · session {}\n{}\nActive {} · waiting {}\nUsage: {}\n{}\n\n{}",
        record
            .report
            .as_deref()
            .filter(|report| Some(*report) != record.outcome.as_deref())
            // The sentence above stands in for it.
            .filter(|_| record.summary.is_none())
            .map_or(String::new(), |report| format!(
                "Supervisor outcome: {}\n",
                report.lines().next().unwrap_or_default()
            )),
        if excerpt.is_empty() {
            String::new()
        } else {
            format!("Match: {excerpt}\n")
        },
        record.revision,
        record
            .session
            .map_or("not recorded".into(), |id| id.to_string()),
        task_text::revision(revision, str::to_owned),
        domain::limits::elapsed(record.active_ms),
        domain::limits::elapsed(record.waiting_ms),
        record.usage.label(),
        record
            .role_usage
            .iter()
            .map(task_text::role_usage)
            .collect::<Vec<_>>()
            .join("\n"),
        task_text::task(task, Detail::Overview, str::to_owned).trim_end(),
    )
}

/// Ops' sentence for an attempt, marked as its own.
fn outcome_line(record: &domain::Attempt) -> Option<String> {
    record
        .summary
        .as_deref()
        .map(|sentence| format!("{sentence} (ops summary)"))
}

/// The details body of a task without the attempt asked for.
pub(crate) fn inspect_overview(task: &domain::Task) -> String {
    format!(
        "{}\nNo attempt evidence recorded.",
        task_text::task(task, Detail::Overview, str::to_owned).trim_end()
    )
}

pub(crate) fn history_details(
    task: &domain::Task,
    selected_attempt: usize,
    delivery: crate::storage::Result<Option<domain::delivery::HistoryDelivery>>,
) -> String {
    use domain::{delivery::PrState, workflow::Delivery};

    let mut text = format!(
        "#{} {}\nOutcome: {}\n",
        task.id,
        task.definition().definition.title,
        task.history_outcome().unwrap_or(task.state().label()),
    );
    match delivery {
        Ok(Some(receipt)) => {
            match receipt.mode {
                Some(Delivery::Local) => text.push_str("Delivery: Local only\n"),
                Some(mode) => {
                    let label = if receipt.pushed.is_some() {
                        "Delivery"
                    } else {
                        "Intended destination"
                    };
                    let remote = receipt.remote.as_deref().unwrap_or("unknown remote");
                    let base = receipt.base.as_deref().unwrap_or("unknown branch");
                    if mode == Delivery::Pr {
                        let branch = receipt.branch.as_deref().unwrap_or("unknown branch");
                        let _ = writeln!(text, "{label}: {remote}/{branch} → {base}");
                    } else {
                        let _ = writeln!(text, "{label}: {remote}/{base}");
                    }
                    if let Some(destination) = receipt.destination.as_deref() {
                        let _ = writeln!(text, "Remote: {}", display_remote(destination));
                    }
                }
                None => text.push_str("Delivery: No receipt recorded\n"),
            }
            if let Some(commit) = &receipt.commit {
                if receipt.no_new_commit {
                    let _ = writeln!(text, "No new commit\nVerified revision: {commit}");
                } else {
                    let _ = writeln!(text, "Commit: {commit}");
                }
            }
            write_push_receipt(&mut text, &receipt);
            if let Some(url) = receipt.pr_url {
                let _ = writeln!(text, "PR: {url}");
                if let Some(observation) = receipt.pr_observation {
                    let status = match observation.state {
                        PrState::Open => "Open",
                        PrState::Merged => "Merged",
                        PrState::Closed => "Closed unmerged",
                    };
                    let when =
                        crate::clock::format_local(observation.observed_at_ms, domain::now_ms());
                    let _ = writeln!(text, "PR status: {status} (last observed {when})");
                } else {
                    text.push_str("PR status: Unknown (no dated observation)\n");
                }
            }
        }
        Ok(None) => text.push_str("Delivery: No attempt recorded\n"),
        Err(_) => text.push_str("Delivery: Receipt unavailable\n"),
    }
    if task.lifecycle != "succeeded" || task.definition().definition.kind == domain::Kind::Human {
        if let Some(reason) = &task.resolution_reason {
            let _ = writeln!(text, "Reason: {reason}");
        }
        if let Some(actor) = &task.resolved_by {
            let _ = writeln!(text, "Resolved by: {actor}");
        }
    }
    for (number, sentence, _) in task
        .summarized()
        .filter(|(number, ..)| *number < task.attempts.len())
    {
        let _ = writeln!(text, "Attempt {number}: {sentence} (ops summary)");
    }
    if let Some(last) = task.attempts.last() {
        let _ = writeln!(
            text,
            "Last attempt #{}: {} · {}",
            last.id,
            last.state,
            outcome_line(last).unwrap_or_else(|| last
                .outcome
                .clone()
                .unwrap_or_else(|| "No outcome recorded".into()))
        );
        if let Some(evidence) = &last.truncated_evidence {
            let _ = writeln!(text, "{}", evidence.label());
        }
    }
    if task.attempts.len() > 1
        && let Some(selected) = task.attempts.get(selected_attempt)
    {
        let _ = writeln!(
            text,
            "Evidence: Attempt {} / {} · {}",
            selected_attempt + 1,
            task.attempts.len(),
            selected.state,
        );
        // A summarized attempt already has its sentence above.
        if selected_attempt + 1 < task.attempts.len()
            && selected.summary.is_none()
            && let Some(outcome) = &selected.outcome
        {
            let _ = writeln!(text, "{outcome}");
        }
    }
    for record in task
        .attempts
        .iter()
        .filter(|record| !record.repair_rounds.is_empty())
    {
        let _ = writeln!(text, "Repairs in attempt #{}", record.id);
        task_text::repairs(&mut text, record, str::to_owned);
    }
    let _ = write!(
        text,
        "\n{}",
        task_text::task(task, Detail::Overview, str::to_owned).trim_end()
    );
    text
}

fn write_push_receipt(text: &mut String, receipt: &domain::delivery::HistoryDelivery) {
    use domain::workflow::Delivery;

    if matches!(receipt.mode, Some(Delivery::Direct | Delivery::Pr)) {
        match &receipt.pushed {
            Some(head) if Some(head) != receipt.commit.as_ref() => {
                let _ = writeln!(text, "Push confirmed for {head}");
            }
            Some(_) => text.push_str("Push confirmed\n"),
            None if receipt.pending_head.is_none() => text.push_str("Not pushed\n"),
            None => {}
        }
        if let Some(head) = &receipt.pending_head
            && receipt.pushed.as_ref() != Some(head)
        {
            if receipt.commit.as_ref() == Some(head) {
                text.push_str("Push confirmation unavailable for this commit\n");
            } else {
                let _ = writeln!(text, "Push confirmation unavailable for {head}");
            }
        }
    }
    if receipt.pushed.is_none()
        && let Some((attempt, head)) = &receipt.earlier_push
    {
        let _ = writeln!(text, "Attempt #{attempt}: Push confirmed for {head}");
    }
}

/// Git transport credentials can be included in a pinned remote URL.
fn display_remote(destination: &str) -> String {
    let Some((scheme, rest)) = destination.split_once("://") else {
        return destination.to_owned();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.rsplit('@').next().unwrap_or_default();
    if rest.contains('/') {
        format!("{scheme}://{host}/{path}")
    } else {
        format!("{scheme}://{host}")
    }
}

/// The label of the search field a details section offers, if any.
pub(crate) fn find_label(section: EvidenceSection) -> Option<&'static str> {
    match section {
        EvidenceSection::Output => Some("Find output"),
        EvidenceSection::Results => Some("Find results"),
        EvidenceSection::Transcripts => Some("Find transcript"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::while_unchanged;

    #[test]
    fn a_supervisor_that_finishes_during_a_read_is_read_again() {
        // Alive before the first read, gone after it: that read mixes two moments.
        let mut liveness = [true, false, false].into_iter();
        let mut reads = Vec::new();
        let result = while_unchanged(
            || Ok(liveness.next().expect("liveness check")),
            |alive| {
                reads.push(alive);
                Ok((reads.len(), alive))
            },
        );
        assert_eq!(result, Ok((2, false)));
        assert_eq!(reads, [true, false]);
    }
}
