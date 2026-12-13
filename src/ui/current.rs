//! Current Task: the first unfinished task, its status, activity, and output or report.
use super::{
    ACCENT, BAD, MUTED, TEXT, WARN,
    actions::{RunControls, run_controls, shows_readiness},
    content, panel, panel_button,
    text::{clip, shortened, width, wrap_rows, wrapped},
};
use crate::{
    app::{Action, ActivityEntry, App, Output},
    application::{explanation::Message, situation::Situation},
    presentation::{Kind, Model, ROLES, Status, Task},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::Line,
    widgets::Paragraph,
};

/// The brief's narrowest width: room for a role line such as
/// "Remediation: codex/remediation / high".
const BRIEF_WIDTH: u16 = 40;

/// Rows the owner's question may take; its discussion keeps the whole text.
const QUESTION_ROWS: usize = 3;

const DETAILS: &str = "Enter Details";

/// Current Task commands, with the task's next step first.
pub(super) fn controls(app: &App) -> Vec<(&'static str, Action)> {
    use Action::*;
    let RunControls {
        leading: run,
        alternate,
        pause,
    } = run_controls(app);
    let raise_leads = run.1 == RaiseResume;
    let has_output = app.enabled(Output);
    let alternate_before_output = !raise_leads || has_output;
    let manual_without_output = !has_output
        && app
            .current()
            .is_some_and(|task| !task.definition().kind.runs_ai());
    let done = ("D Mark done", MarkDone);
    let has_forward = [Run, Reply, Approve]
        .into_iter()
        .any(|action| app.enabled(action));
    let reply = ("w Reply", Reply);
    // With nothing to run, the reply is the next step.
    let reply_leads = app.enabled(Reply) && !app.enabled(Run);
    let mut controls = vec![if reply_leads { reply } else { run }];
    if reply_leads && run.1 == Reply {
        controls.push(run);
    }
    if alternate_before_output {
        controls.extend(alternate);
    }
    controls.extend((!reply_leads).then_some(reply));
    controls.extend([
        ("! Full text", FullText),
        ("v Approve", Approve),
        ("n Reject", Reject),
    ]);
    if !has_forward {
        controls.extend(pause);
    }
    controls.extend(manual_without_output.then_some(done));
    // A queue waiting for the owner can still be paused, but its next action leads.
    if has_forward {
        controls.extend(pause);
    }
    controls.extend([("s Stop", Stop), (output_label(app), Output)]);
    if app.asking().is_some() && app.enabled(Pause) {
        controls.push((DETAILS, Inspect));
    }
    controls.extend((!manual_without_output).then_some(done));
    controls.extend([
        (super::stop_after_label(app), SetStopAfter),
        ("T Restart", Restart),
        ("x Cancel", CancelTask),
        ("R Supersede", Supersede),
        ("c Models", Models),
        ("e Edit", Edit),
        ("b Break down", Breakdown),
        ("d Discussion", Discussion),
    ]);
    let readiness = ("u Readiness", Readiness);
    let add = ("a Add", Add);
    if !raise_leads && shows_readiness(app) {
        controls.insert(0, readiness);
        controls.push(add);
    } else if app.current().is_none() {
        controls.extend([add, readiness]);
    } else {
        controls.extend([readiness, add]);
    }
    controls.extend([("S Stats", Stats)]);
    if !alternate_before_output {
        controls.extend(alternate);
    }
    controls
}

pub(super) fn has_panel_action(app: &App, action: Action) -> bool {
    action == Action::Events
        && app
            .current()
            .is_some_and(|task| task.attempts.is_empty() || app.output == Output::Hidden)
}

/// The goal, the proof, and the models that handle the task: its pinned executor and the
/// project's current review, validation and remediation defaults. One line each, so a
/// narrow pane under a tall Workflow panel still shows every role.
fn brief(task: &Task, oversight: &[Model; 3], width: u16) -> Vec<Line<'static>> {
    let revision = task.approvable_draft().unwrap_or_else(|| task.definition());
    let columns = width.saturating_sub(2) as usize;
    let mut lines = vec![
        Line::raw(shortened(&format!("Goal: {}", revision.goal), columns)),
        Line::raw(shortened(
            // Criteria are stored one per line; the one-line brief separates them.
            &format!("Proof: {}", revision.check.replace('\n', "; ")),
            columns,
        )),
    ];
    let models = std::iter::once(&revision.settings.executor).chain(oversight);
    lines.extend(ROLES.iter().zip(models).map(|(role, model)| {
        let line = shortened(&model.role_line(role), columns);
        if model.configured() {
            Line::raw(line)
        } else {
            Line::styled(line, Style::new().fg(WARN))
        }
    }));
    lines
}

fn capacity_reason(app: &App, task: &Task) -> String {
    if let Some(pause) = app
        .launch_storage_pause
        .as_ref()
        .filter(|pause| pause.task == task.id as i64)
    {
        if !pause.can_raise() {
            return pause.offer();
        }
        return format!("Storage capacity reserve reached: {}", pause.usage());
    }
    if let Some(pause) = task.attempts.last().and_then(|a| a.resource.as_ref()) {
        let needed = pause
            .measured
            .map_or_else(String::new, |need| format!(" · needed {need}"));
        return format!("Limit {} · now {}{needed}", pause.limit, pause.current);
    }
    "The project has reached a resource limit".into()
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, details_on_bar: bool) {
    let columns = usize::from(area.width.saturating_sub(2));
    let Some(task) = app.current() else {
        let (first, second) = if !app.history.is_empty() {
            (
                "Queue complete.",
                "Inspect results in History, or add more work.",
            )
        } else if app.needs_initial_setup() {
            ("No current task.", "Project setup is required.")
        } else {
            ("No current task.", "Add or import work to begin.")
        };
        let mut lines = vec![Line::raw(first), Line::raw(second)];
        if let Some(session) = &app.execution_session {
            if let Some(task) = session
                .stopped_after_task
                .filter(|_| session.state == "stopped")
            {
                lines.push(Line::raw(format!("Stopped after task #{task} completed")));
            } else if session.state == "completed" {
                lines.push(Line::styled(
                    "Queue run · complete",
                    Style::new().fg(ACCENT),
                ));
            }
        }
        frame.render_widget(Paragraph::new(lines).block(panel(" Ready ")), area);
        return;
    };
    let (status, tone) = status(app, task);
    let reason = reason(app, task, status);
    let mut lines = super::workflow::lines(app, task, columns, status, tone, reason);
    lines.extend(
        question_rows(app, columns)
            .into_iter()
            .map(|row| Line::styled(row, Style::new().fg(WARN))),
    );
    let [workflow, body] = Layout::vertical([
        Constraint::Length((lines.len() as u16 + 2).min(area.height)),
        Constraint::Min(0),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(lines).block(panel(" Workflow ")), workflow);
    let output_visible = !task.attempts.is_empty() && app.output != Output::Hidden;
    app.selection.zone(content(workflow));
    let output_label = output_label(app);
    if app.enabled(Action::Output) {
        panel_button(frame, app, workflow, output_label, Action::Output);
        let before_output = Rect {
            width: workflow
                .width
                .saturating_sub(width(output_label) as u16 + 3),
            ..workflow
        };
        panel_button(frame, app, before_output, "g Path", Action::Workflow);
        if app.output != Output::Hidden && next_output(app) != Output::Hidden {
            let before_path = Rect {
                width: before_output.width.saturating_sub(9),
                ..before_output
            };
            panel_button(frame, app, before_path, "Esc Close", Action::Clear);
        }
    }
    if body.height < 3 {
        return;
    }
    if output_visible {
        draw_output(frame, app, body);
        let mut before_details = body;
        if !details_on_bar {
            panel_button(frame, app, body, DETAILS, Action::Inspect);
            before_details.width -= width(DETAILS) as u16 + 3;
        }
        if app.output == Output::Log && !app.follow {
            panel_button(frame, app, before_details, "End Follow", Action::Follow);
        }
        return;
    }
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Min(BRIEF_WIDTH)]).areas(body);
    frame.render_widget(
        Paragraph::new(brief(
            app.current().expect("current task"),
            &app.oversight_models,
            right.width,
        ))
        .block(panel(" Task brief ")),
        right,
    );
    if !details_on_bar {
        panel_button(frame, app, right, DETAILS, Action::Inspect);
    }
    app.selection.zone(content(right));
    let activity = activity_lines(
        &app.task_events,
        left.width.saturating_sub(2) as usize,
        left.height.saturating_sub(2) as usize,
    );
    frame.render_widget(
        Paragraph::new(if activity.is_empty() {
            vec![Line::styled("Nothing recorded yet", Style::new().fg(MUTED))]
        } else {
            activity
        })
        .block(panel(" Activity ")),
        left,
    );
    panel_button(frame, app, left, "l Events", Action::Events);
    app.selection.zone(content(left));
}

/// The question the owner is asked, in one sentence, whatever task Current shows.
fn question_rows(app: &App, columns: usize) -> Vec<String> {
    let Some(task) = app.asking() else {
        return Vec::new();
    };
    let question = task.escalation.as_deref().unwrap_or_default();
    let mut rows = wrapped(
        &format!("#{} asks you: {question}", task.id),
        columns.max(1),
    );
    if rows.len() > QUESTION_ROWS {
        rows.truncate(QUESTION_ROWS);
        if let Some(last) = rows.last_mut() {
            *last = shortened(&format!("{last}…"), columns);
        }
    }
    rows
}

fn activity_lines(entries: &[ActivityEntry], width: usize, height: usize) -> Vec<Line<'static>> {
    // Compact Activity can need three rows for the label and two for the stage and failure.
    const VERSIONED_REQUEST_ROWS: usize = 5;

    let mut lines = Vec::new();
    if width < 3 {
        return lines;
    }
    for entry in entries {
        let remaining = height - lines.len();
        if remaining == 0 {
            break;
        }
        let (rows, row_limit, has_continuation) = match entry {
            ActivityEntry::Message(message) => (wrapped(message, width - 2), 2, false),
            ActivityEntry::VersionedDependencyRequest {
                message,
                details_start,
            } => {
                let limit = remaining.min(VERSIONED_REQUEST_ROWS);
                let (rows, continued) = request_rows(message, *details_start, width - 2, limit);
                (rows, limit, continued)
            }
        };
        let visible = rows.len().min(row_limit).min(remaining);
        let elided = has_continuation || (visible == row_limit && rows.len() > visible);
        for (index, row) in rows.iter().take(visible).enumerate() {
            let text = if index + 1 == visible && elided {
                shortened(&format!("{row}…"), width - 2)
            } else {
                row.clone()
            };
            lines.push(Line::styled(
                format!("{}{}", if index == 0 { "• " } else { "  " }, text),
                Style::new().fg(TEXT),
            ));
        }
    }
    lines
}

fn request_rows(
    message: &str,
    details_start: usize,
    columns: usize,
    height: usize,
) -> (Vec<String>, bool) {
    let (label, details) = message.split_at(details_start);
    let Some((stage, failure)) = details.split_once(": ") else {
        return (wrapped(message, columns), false);
    };
    let mut diagnostic = failure.trim().lines();
    let first = diagnostic.next().unwrap_or_default();
    let continued = diagnostic.next().is_some();
    let summary = format!("{label}{stage}: {first}");
    let rows = wrap_rows(&summary, columns);
    if rows.len() > height {
        let last = &rows[height - 1];
        let visible_end = last.start + clip(&last.text, columns - 1).chars().count();
        let stage_end = label.chars().count() + stage.chars().count() + 1;
        if visible_end <= stage_end {
            return (wrapped(&summary[details_start..], columns), continued);
        }
    }
    (rows.into_iter().map(|row| row.text).collect(), continued)
}

fn launch_error(app: &App) -> Option<&str> {
    app.execution_session
        .as_ref()
        .filter(|session| matches!(session.state.as_str(), "stopped" | "waiting"))
        .and_then(|session| super::stop_error(&session.reason))
}

fn status<'a>(app: &'a App, task: &Task) -> (&'a str, Color) {
    if app.terminal_startup.is_some() {
        return ("Starting", ACCENT);
    }
    let label = match &app.current_situation {
        Some(Situation::Setup(_)) => "Run blocked",
        Some(Situation::Starting) => "Starting",
        Some(situation @ Situation::SupervisorMissing) => situation.label(),
        _ if task.status() == Status::Running
            && app.supervisor_alive == Some(false)
            && !matches!(app.current_situation, Some(Situation::Provider(_))) =>
        {
            "Runner stopped"
        }
        _ if task.status() == Status::Pending && launch_error(app).is_some() => "Run blocked",
        Some(situation) => situation.label(),
        None if task.waiting_for_limit() => "Waiting for provider reset",
        None if task.status() == Status::Pending && task.definition().kind == Kind::Human => {
            "Your task"
        }
        None => task.status().label(),
    };
    let tone = match label {
        "Starting" | "Running" => ACCENT,
        "Failed" | "Runner stopped" => BAD,
        "Ready" | "Pending" | "Queued" | "Your task" => MUTED,
        _ => WARN,
    };
    (label, tone)
}

/// Ops' sentence for what the current task asks the owner to read: its latest attempt's
/// failure, fault or wait, else why the queue would not start it.
pub(super) fn ops_reason(app: &App, task: &Task) -> Option<String> {
    let stored = app.backend.stored_task(task.id)?;
    let latest = stored.attempts.last().and_then(|a| a.summary.as_deref());
    let refusal = app
        .execution_session
        .as_ref()
        .filter(|session| matches!(session.state.as_str(), "stopped" | "waiting"))
        .and_then(|session| stored.sentence(&session.reason));
    Some(format!("{} (ops summary)", latest.or(refusal)?))
}

fn reason(app: &App, task: &Task, status: &str) -> Option<String> {
    if let Some(step) = &app.terminal_startup {
        return Some(step.clone());
    }
    // The question row says why this task waits.
    if task.escalation.is_some() {
        return None;
    }
    if app.supervisor_alive == Some(false)
        && let Some(session) = &app.execution_session
        && session.state == "resume_requested"
        && session
            .reason
            .starts_with("Continuation could not be confirmed:")
    {
        return Some(session.reason.clone());
    }
    // The sentence stands in for the stored text, which ! Full text keeps one key away.
    if let Some(sentence) = ops_reason(app, task) {
        return Some(sentence);
    }
    let attempt = task.attempts.last();
    match status {
        "Runner stopped" => return Some("The runner exited before the attempt finished".into()),
        "Your task" => return Some("This task is assigned to you".into()),
        label if label == Status::NeedsApproval.label() => {
            return task.draft().map(|draft| {
                if task.ready().is_some() {
                    format!("Pending revision {} · {}", draft.number, draft.title)
                } else {
                    format!("Pending revision {}", draft.number)
                }
            });
        }
        "Capacity limit" => return Some(capacity_reason(app, task)),
        "Run blocked" | "Queued" | "Ready" => {
            let launch_error = app
                .execution_session
                .as_ref()
                .filter(|session| {
                    session.state == "waiting"
                        || session.state == "stopped"
                            && (status != "Ready"
                                || session.reason
                                    == crate::application::session::STOPPED_DURING_STARTUP)
                })
                .map(|session| super::stop_error(&session.reason).unwrap_or(&session.reason))
                .filter(|reason| !reason.starts_with("Stopped after task #"));
            if let Some(issue) = launch_error {
                return Some(issue.into());
            }
            if let Some(Situation::Setup(reason)) = &app.current_situation {
                return Some(reason.clone());
            }
        }
        "Failed" => {
            return task
                .unresolved
                .as_ref()
                .map(|stop| format!("{} · {}", stop.reason, stop.unresolved))
                .or_else(|| attempt.map(|a| a.outcome.clone()));
        }
        "Paused" => {
            if let Some(issue) = launch_error(app) {
                return Some(issue.into());
            }
            let draft = app
                .readiness
                .as_ref()
                .is_some_and(|r| r.revision_adoption_blocked);
            if draft && let Some(revision) = task.draft() {
                return Some(format!(
                    "Pending revision {} can be decided after this attempt stops",
                    revision.number
                ));
            }
            if let Some(report) = app
                .backend
                .stored_task(task.id)
                .and_then(|task| task.attempts.last())
                .filter(|attempt| attempt.state == "paused")
                .and_then(|attempt| attempt.report.as_deref())
                .filter(|report| !report.starts_with("Paused;") && *report != "Paused")
            {
                let headline = report.lines().next().unwrap_or_default();
                return Some(
                    headline
                        .split_once(". ")
                        .map_or_else(|| headline.to_owned(), |(cause, _)| format!("{cause}.")),
                );
            }
        }
        _ => {}
    }
    if let Some(explanation) = &app.current_explanation {
        return match &explanation.message {
            Message::Repair(_)
                if attempt
                    .and_then(|a| a.workflow.as_ref())
                    .is_some_and(|path| path.live_repair.is_some()) =>
            {
                None
            }
            Message::Repair(message) | Message::Provider(message) => Some(message.clone()),
        };
    }
    if status == "Waiting for provider reset" {
        let resumed = attempt.and_then(|a| a.resume_at).map(|at| {
            let seconds = at
                .saturating_duration_since(std::time::Instant::now())
                .as_millis()
                .div_ceil(1000);
            crate::clock::format_remaining(seconds.try_into().unwrap_or(i64::MAX))
        });
        return Some(resumed.map_or_else(
            || "The provider has reached its limit".into(),
            |time| format!("Provider limit · resumes in {time}"),
        ));
    }
    None
}

pub(crate) fn next_output(app: &App) -> Output {
    let Some(attempt) = app.current().and_then(|task| task.attempts.last()) else {
        return Output::Hidden;
    };
    let primary = if !matches!(attempt.state, Status::Running | Status::Paused)
        && !attempt.report.is_empty()
    {
        Output::Report
    } else {
        Output::Log
    };
    match app.output {
        Output::Hidden => primary,
        Output::Log if !attempt.report.is_empty() => Output::Report,
        Output::Report => Output::Log,
        _ => Output::Hidden,
    }
}

fn output_label(app: &App) -> &'static str {
    match next_output(app) {
        Output::Hidden => "o Close output",
        Output::Log => "o Log",
        Output::Report => "o Results",
    }
}

fn draw_output(frame: &mut Frame, app: &mut App, output: Rect) {
    let showing_report = app.output == Output::Report;
    let task = app.current().expect("current task");
    let a = task
        .attempts
        .last()
        .expect("output only opens for an attempt");
    let (title, text, warn_prefixes): (String, String, &[&str]) = if showing_report {
        (
            " Report ".to_owned(),
            format!(
                "Outcome: {}\n\n{}",
                a.outcome.lines().next().unwrap_or_default(),
                a.report
            )
            .trim_end()
            .to_owned(),
            &["Outcome: Failed", "Outcome: failed", "FAIL", "Expected"],
        )
    } else {
        (
            format!(
                " Log · {} ",
                if app.follow { "following" } else { "scrolled" }
            ),
            a.logs.join("\n"),
            &["FAIL", "Expected", "QUESTION", "Failed", "Error"],
        )
    };
    let screen = &mut app.screen;
    screen
        .output_cache
        .prepare(text, output.width.saturating_sub(2) as usize);
    let lines = &screen.output_cache.rows;
    screen.log_height = output.height.saturating_sub(2) as usize;
    screen.log_rows = lines.len();
    screen.log_rect = output;
    screen.selection.zone(content(output));
    let last = lines.len().saturating_sub(screen.log_height);
    screen.log_offset = if screen.follow {
        if showing_report { 0 } else { last }
    } else {
        screen.log_offset.min(last)
    };
    frame.render_widget(
        Paragraph::new(
            lines
                .iter()
                .skip(screen.log_offset)
                .take(screen.log_height)
                .map(|line| {
                    let warning = warn_prefixes.iter().any(|p| line.starts_with(p));
                    Line::styled(
                        line.as_str(),
                        Style::new().fg(if warning { WARN } else { TEXT }),
                    )
                })
                .collect::<Vec<_>>(),
        )
        .block(panel(title).border_style(Style::new().fg(ACCENT))),
        output,
    );
}
