//! Current Task: the first unfinished task, its status, activity, and output or report.
use super::{
    ACCENT, BAD, MUTED, TEXT, WARN,
    actions::{run_controls, shows_readiness},
    content, panel, panel_button,
    text::{shortened, width, wrapped},
};
use crate::{
    app::{Action, App, Output},
    application::{
        explanation::{DependencyMessage, FOLLOW_PROJECT_SETUP, Message},
        situation::Situation,
    },
    presentation::{Kind, Status, Task},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph, Wrap},
};

/// Current Task commands, with the task's next step first.
pub(super) fn controls(app: &App) -> Vec<(&'static str, Action)> {
    use Action::*;
    let (run, alternate) = run_controls(app);
    let raise_leads = run.1 == RaiseResume;
    let manual = app
        .current()
        .is_some_and(|task| !task.definition().kind.runs_ai());
    let done = ("D Mark done", MarkDone);
    let pause = (!raise_leads || alternate.is_some()).then_some(("p Pause", Pause));
    let has_forward = [Run, Answer, Approve]
        .into_iter()
        .any(|action| app.enabled(action));
    let mut controls = vec![run];
    if !raise_leads {
        controls.extend(alternate);
    }
    controls.extend([
        ("w Answer", Answer),
        ("v Approve", Approve),
        ("n Reject", Reject),
    ]);
    if !has_forward {
        controls.extend(pause);
    }
    controls.extend(manual.then_some(done));
    controls.extend([
        ("Enter Details", Inspect),
        (output_label(app), Output),
        ("End Follow", Follow),
        ("g Path", Workflow),
    ]);
    // A queue waiting for the owner can still be paused, but its next action leads.
    if has_forward {
        controls.extend(pause);
    }
    controls.extend([("X Decline", DeclineDependency), ("s Stop", Stop)]);
    controls.extend((!manual).then_some(done));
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
    controls.extend([
        ("i Investigate", Investigate),
        ("f Fix", Fix),
        ("S Stats", Stats),
    ]);
    if raise_leads {
        controls.extend(alternate);
    }
    controls
}

fn brief(task: &Task, width: u16) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::raw(shortened(
            &format!("Goal: {}", task.definition().goal),
            width.saturating_sub(2) as usize,
        )),
        Line::raw(shortened(
            // Criteria are stored one per line; the one-line brief separates them.
            &format!("Proof: {}", task.definition().check.replace('\n', "; ")),
            width.saturating_sub(2) as usize,
        )),
    ];
    if task.stop_after_completion {
        lines.insert(
            0,
            Line::styled("Stop after completion", Style::new().fg(WARN)),
        );
    }
    if !task.follow_ups.is_empty() {
        lines.push(Line::raw(shortened(
            &format!(
                "Follow-ups: {} · Queue for details",
                task.follow_ups
                    .iter()
                    .map(|(id, _)| format!("#{id}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            width.saturating_sub(2) as usize,
        )));
    }
    lines
}

/// The limit a paused task waits on, and evidence the latest attempt did not archive.
fn resource_lines(task: &Task, width: usize) -> Vec<Line<'static>> {
    let Some(attempt) = task.attempts.last() else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if let Some(pause) = attempt
        .resource
        .as_ref()
        .filter(|_| task.status() == Status::Paused)
    {
        lines.push(format!("Limit {}", pause.limit));
        lines.push(format!(
            "Now {}{}",
            pause.current,
            pause
                .measured
                .map_or_else(String::new, |need| format!(" · needed {need}"))
        ));
        lines.push(match pause.proposal {
            Some(to) => format!("+ Raise to {to} and resume"),
            None => "Cannot raise · + explains".to_owned(),
        });
    }
    if let Some(truncated) = &attempt.truncated {
        lines.push(format!(
            "Truncated evidence {}/{}",
            truncated.archived_files, truncated.total_files
        ));
    }
    // A byte budget's value and need are long numbers: wrap rather than cut them off.
    lines
        .into_iter()
        .flat_map(|line| wrapped(&line, width.max(1)))
        .map(|line| Line::styled(line, Style::new().fg(WARN)))
        .collect()
}

/// The run's scope and recorded disposition, independent of the current task's phase.
fn run_summary(app: &App) -> Option<String> {
    let session = app.execution_session.as_ref()?;
    if matches!(app.current_situation, Some(Situation::Provider(_))) {
        return None;
    }
    if session.stopped_after_task.is_some() && session.state == "stopped" {
        return Some(session.reason.clone());
    }
    let mode = if session.mode == "queue" {
        "Queue run"
    } else {
        "Single run"
    };
    let alive = app.supervisor_alive == Some(true);
    let (state, reason) = match session.state.as_str() {
        "running" | "resume_requested" if !alive => (
            "supervisor absent",
            if session
                .reason
                .starts_with("Continuation could not be confirmed:")
            {
                session.reason.as_str()
            } else {
                "Supervisor absent; the next refresh pauses current, then r Resume"
            },
        ),
        "running" => ("running", session.reason.as_str()),
        "resume_requested" => ("continuing", session.reason.as_str()),
        "waiting" if session.reason.starts_with("Waiting for answer:") => {
            ("waiting", "Awaiting answer to current task")
        }
        "waiting" => ("waiting", session.reason.as_str()),
        "paused"
            if alive
                && app
                    .current()
                    .is_some_and(|task| task.status() == Status::Paused) =>
        {
            ("pausing", session.reason.as_str())
        }
        "paused"
            if app
                .readiness
                .as_ref()
                .is_some_and(|r| r.revision_adoption_blocked) =>
        {
            ("paused", "s Stop to decide the draft")
        }
        "paused" => ("paused", session.reason.as_str()),
        "completed" if session.reason.starts_with("Queue complete") => ("complete", ""),
        "completed" => ("complete", session.reason.as_str()),
        _ => ("stopped", session.reason.as_str()),
    };
    let reason = super::stop_error(reason).unwrap_or(reason);
    let mut summary = format!("{mode} · {state}");
    if !reason.is_empty() {
        summary.push_str(" · ");
        summary.push_str(reason);
    }
    Some(summary)
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let columns = usize::from(area.width.saturating_sub(2));
    let run = run_summary(app)
        .map(|summary| Line::styled(shortened(&summary, columns), Style::new().fg(ACCENT)));
    let Some(task) = app.current() else {
        let (first, second) = if !app.history.is_empty() {
            (
                "Queue complete.",
                "Inspect results in History, or add more work.",
            )
        } else if app.needs_initial_setup() {
            (
                "No current task.",
                "Set up this project first: u Readiness lists what is missing.",
            )
        } else {
            ("No current task.", "Add or import work to begin.")
        };
        let mut lines = vec![Line::raw(first), Line::raw(second)];
        lines.extend(run);
        frame.render_widget(Paragraph::new(lines).block(panel(" Ready ")), area);
        return;
    };
    let (situation, tone) = situation(app, task, columns);
    let mut lines = super::workflow::lines(app, task, columns, &situation, tone);
    lines.extend(run);
    lines.extend(resource_lines(task, columns));
    let [workflow, body] = Layout::vertical([
        Constraint::Length((lines.len() as u16 + 2).min(area.height)),
        Constraint::Min(0),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(lines).block(panel(" Workflow ")), workflow);
    let question = task.attempts.last().and_then(|a| a.question.clone());
    let activity_title = app.backend.activity_title(task.id);
    let output_visible = !task.attempts.is_empty() && app.output != Output::Hidden;
    let body = if output_visible {
        body
    } else {
        draw_stop_banner(frame, app, task, body)
    };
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
    if output_visible && question.is_none() {
        draw_output(frame, app, body);
        panel_button(frame, app, body, "Enter Details", Action::Inspect);
        return;
    }
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Min(0)]).areas(body);
    if let Some(question) = question {
        frame.render_widget(
            Paragraph::new(question)
                .wrap(Wrap { trim: true })
                .block(panel(" Question from the worker ").border_style(Style::new().fg(WARN))),
            right,
        );
        panel_button(frame, app, right, "w Answer", Action::Answer);
    } else {
        frame.render_widget(
            Paragraph::new(brief(app.current().expect("current task"), right.width))
                .block(panel(" Task brief ")),
            right,
        );
        panel_button(frame, app, right, "Enter Details", Action::Inspect);
    }
    app.selection.zone(content(right));
    if !output_visible {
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
            .block(panel(activity_title)),
            left,
        );
        panel_button(frame, app, left, "l Events", Action::Events);
        app.selection.zone(content(left));
    } else {
        draw_output(frame, app, left);
    }
}

fn activity_lines(messages: &[String], width: usize, height: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if width < 3 {
        return lines;
    }
    for message in messages {
        if lines.len() >= height {
            break;
        }
        let rows = wrapped(message, width - 2);
        let visible = rows.len().min(2).min(height - lines.len());
        for (index, row) in rows.iter().take(visible).enumerate() {
            let text = if index == 1 && rows.len() > 2 {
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

/// The banner, when there is one, above the rest of Current; returns the remaining area.
fn draw_stop_banner(frame: &mut Frame, app: &App, task: &Task, area: Rect) -> Rect {
    let Some(body) = stop_banner(app, task) else {
        return area;
    };
    // Every line wraps to the inner width; the banner grows to show all of it.
    let inner = area.width.saturating_sub(2).max(1) as usize;
    let rows: usize = body
        .iter()
        .map(|line| line.width().div_ceil(inner).max(1))
        .sum();
    let available = if area.height >= 6 {
        area.height - 3
    } else {
        area.height
    };
    let height = (rows as u16 + 2).min(available);
    if height < 3 {
        return area;
    }
    let [banner, rest] =
        Layout::vertical([Constraint::Length(height), Constraint::Min(0)]).areas(area);
    frame.render_widget(
        Paragraph::new(body).wrap(Wrap { trim: true }).block(
            Block::bordered()
                .border_type(BorderType::Thick)
                .border_style(Style::new().fg(BAD))
                .title(Line::styled(
                    " ■ EXECUTION STOPPED ",
                    Style::new().fg(Color::Black).bg(BAD).bold(),
                )),
        ),
        banner,
    );
    rest
}

/// Why execution stopped on this task when its supervisor is not running: the reason, why
/// the supervisor did not resolve it, and what the owner can do.
fn stop_banner(app: &App, task: &Task) -> Option<Vec<Line<'static>>> {
    if app.supervisor_alive != Some(false) {
        return None;
    }
    if let Some(pause) = app
        .launch_storage_pause
        .as_ref()
        .filter(|pause| pause.task == task.id as i64 && !pause.can_raise())
    {
        return Some(
            std::iter::once(Line::raw(format!(
                "Storage reserve wait: {}.",
                pause.usage()
            )))
            .chain(pause.offer().lines().map(|line| Line::raw(line.to_owned())))
            .collect(),
        );
    }
    let lines = |reason: String, unresolved: String, next: String| {
        vec![
            Line::from(vec![
                Span::styled("Reason: ", Style::new().bold()),
                Span::raw(reason),
            ]),
            Line::from(vec![
                Span::styled("Not resolved automatically: ", Style::new().bold()),
                Span::raw(unresolved),
            ]),
            Line::from(vec![
                Span::styled("Next: ", Style::new().bold()),
                Span::raw(next),
            ]),
        ]
    };
    if task.status() == Status::Failed {
        // A repairable failure is the supervisor's job; only a real stop gets the banner.
        let stop = task.unresolved.clone()?;
        return Some(lines(stop.reason, stop.unresolved, stop.next.into()));
    }
    let session = app.execution_session.as_ref()?;
    let error = super::stop_error(&session.reason)?;
    matches!(session.state.as_str(), "stopped" | "waiting").then(|| {
        lines(
            error.into(),
            "The supervisor could not start or continue this task.".into(),
            "Fix the cause, then r Run (u Readiness lists each blocker)".into(),
        )
    })
}

/// " until Oct 26 23:33" for a waiting attempt with a scheduled resume.
fn until(task: &Task) -> String {
    let Some(attempt) = task.attempts.last() else {
        return String::new();
    };
    let now = crate::application::now_ms();
    let at = match (attempt.resume_at_ms, attempt.resume_at) {
        (Some(at), _) => at,
        (None, Some(at)) => {
            let remaining = at.saturating_duration_since(std::time::Instant::now());
            now + i64::try_from(remaining.as_millis()).unwrap_or(i64::MAX / 2)
        }
        (None, None) => return String::new(),
    };
    format!(" until {}", crate::clock::format_local(at, now))
}

/// One line that says what is happening and what the owner can do about it.
fn situation(app: &App, task: &Task, columns: usize) -> (String, Color) {
    if let Some(explanation) = &app.current_explanation {
        return match &explanation.message {
            Message::Repair(message) => {
                let controls = " · l Events";
                let message = shortened(message, columns.saturating_sub(width(controls)));
                (format!("{message}{controls}"), ACCENT)
            }
            Message::Dependency(message) => (dependency_situation(message, columns), WARN),
            Message::Provider(message) => (shortened(message, columns), WARN),
        };
    }
    if let Some(state) = &app.current_situation {
        match state {
            Situation::Provider(wait) => {
                return (format!("{} · {}", wait.label(), wait.detail()), WARN);
            }
            Situation::SupervisorMissing => {
                return (
                    "Supervisor missing · Resume continues the attempt".into(),
                    WARN,
                );
            }
            Situation::Capacity if task.status() == Status::Paused => {
                return (
                    "Capacity limit · resolve it, then r Resume · s Stop returns it to Pending"
                        .into(),
                    WARN,
                );
            }
            Situation::Setup(reason) => {
                return (format!("Run blocked · {reason} · u Readiness"), WARN);
            }
            Situation::Queued => return ("Queued · u Readiness".into(), MUTED),
            Situation::Starting if task.status() == Status::Pending => {
                return (
                    "Supervisor preparing the next task · p Pause stops the queue".into(),
                    ACCENT,
                );
            }
            _ => {}
        }
    }
    if let Some(draft) = task.draft() {
        return (
            format!(
                "Pending revision {} · needs approval · v Approve / n Reject",
                draft.number
            ),
            WARN,
        );
    }
    let human = task.definition().kind == Kind::Human;
    match task.status() {
        Status::NeedsDependency => (
            "Dependency setup needed · r Recheck after setup · u Readiness · s Stop".into(),
            WARN,
        ),
        Status::NeedsInput if task.awaits_answer() => (
            "The worker needs your answer · r Answer · s Stop returns it to Pending".into(),
            WARN,
        ),
        Status::NeedsInput => (
            "Answer saved · r Resume continues the attempt · s Stop returns it to Pending".into(),
            WARN,
        ),
        Status::Running if app.current_situation.is_none() && task.waiting_for_limit() => (
            format!(
                "Provider limit{} · resumes by itself · p Pause · s Stop",
                until(task)
            ),
            WARN,
        ),
        Status::Running => (
            format!("{} · p Pause · s Stop", app.backend.running_situation(task)),
            ACCENT,
        ),
        Status::Paused => (
            "Paused · r Resume continues this attempt · s Stop returns it to Pending".into(),
            WARN,
        ),
        Status::Failed => (
            "Failed · r Retry keeps the code and restarts the limits · s Stop · D Mark done".into(),
            BAD,
        ),
        Status::Pending if human => ("Human task · D Mark done when it is done".into(), MUTED),
        Status::Pending
            if app
                .execution_session
                .as_ref()
                .is_some_and(|session| session.state == "paused") =>
        {
            ("Queue paused before the next task".into(), WARN)
        }
        Status::Pending if app.supervisor_alive == Some(true) => (
            "Supervisor preparing the next task · p Pause stops the queue".into(),
            ACCENT,
        ),
        Status::Pending if app.readiness.as_ref().is_some_and(|r| r.blockers > 0) => (
            "Run blocked · u Readiness shows causes and actions".into(),
            WARN,
        ),
        Status::Pending if app.current_situation == Some(Situation::Capacity) => (
            "Capacity limit · u Readiness · r Run after reclaiming space".into(),
            WARN,
        ),
        Status::Pending => (app.backend.ready_situation().into(), MUTED),
        Status::NeedsApproval => ("Draft · v Approve / n Reject".into(), WARN),
        Status::Done | Status::Cancelled | Status::Superseded => ("Finished".into(), MUTED),
    }
}

fn dependency_situation(message: &DependencyMessage, columns: usize) -> String {
    let controls = if message.additional > 0 {
        format!(" · r Recheck · u Readiness (+{})", message.additional)
    } else {
        " · r Recheck · u Readiness".to_owned()
    };
    let available = columns.saturating_sub(width(&controls));
    let action = match &message.setup_item {
        Some(item) if width(&message.action) > available => {
            let directions = format!(" · {FOLLOW_PROJECT_SETUP}");
            if width(item) + width(&directions) <= available {
                format!("{item}{directions}")
            } else {
                let directions = " · See project setup";
                format!(
                    "{}{directions}",
                    shortened(item, available.saturating_sub(width(directions)))
                )
            }
        }
        _ => shortened(&message.action, available),
    };
    format!("{action}{controls}")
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
        Output::Report => "o Report",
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
            format!(" Report · attempt {} ", task.attempts.len()),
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
                " Log · {} · attempt {}{} ",
                if app.follow { "following" } else { "scrolled" },
                task.attempts.len(),
                if a.report.is_empty() {
                    ""
                } else {
                    " · o: report"
                }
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
