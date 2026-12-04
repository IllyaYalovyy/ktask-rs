//! Current Task's workflow rail and the scrollable path of each recorded attempt.
use super::{
    ACCENT, BAD, MUTED, OK, WARN,
    text::{shortened, width},
};
use crate::{
    app::{App, Output},
    application::{
        limits,
        situation::{Next, Situation},
        workflow::{Current, Delivery, Stage, State, Visit, Workflow},
    },
    presentation::{Attempt, Kind, Status, Task, budget},
};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use std::borrow::Cow;

fn symbol(state: State) -> (&'static str, Color) {
    match state {
        State::Active => ("▶", ACCENT),
        State::Passed => ("✓", OK),
        State::Failed | State::ChangesRequested => ("✗", BAD),
        State::Waiting => ("‖", WARN),
        State::Skipped => ("–", MUTED),
        State::Interrupted => ("×", WARN),
        State::Pending => ("○", MUTED),
    }
}

fn state_label(state: State) -> &'static str {
    match state {
        State::Active => "active",
        State::Passed => "passed",
        State::Failed | State::ChangesRequested => "failed",
        State::Waiting => "waiting",
        State::Skipped => "skipped",
        State::Interrupted => "interrupted",
        State::Pending => "pending",
    }
}

fn compact_time(ms: Option<i64>) -> String {
    let Some(ms) = ms else { return "  ?".into() };
    let seconds = ms / 1000;
    let (value, unit) = match seconds {
        0..60 => (seconds, 's'),
        60..3600 => (seconds / 60, 'm'),
        3600..360000 => (seconds / 3600, 'h'),
        _ => return "99h+".into(),
    };
    format!("{value:>2}{unit}")
}

fn attempt_path(attempt: &Attempt) -> Cow<'_, Workflow> {
    if let Some(path) = &attempt.workflow {
        return Cow::Borrowed(path);
    }
    // Demo ticks are deterministic. There is no real baseline, commit or delivery.
    let plan = [
        (1, Stage::Build),
        (3, Stage::Verify),
        (4, Stage::Review),
        (5, Stage::Validate),
    ];
    let current = if attempt.state == Status::Done {
        None
    } else if attempt.state == Status::Failed && !attempt.revision.repaired && attempt.step == 6 {
        Some(Stage::Verify)
    } else {
        plan.iter()
            .rev()
            .find(|(step, _)| attempt.step >= *step)
            .map(|(_, stage)| *stage)
            .or(Some(Stage::Build))
    };
    let visits: Vec<_> = plan
        .into_iter()
        .filter_map(|(step, stage)| {
            let state = if current == Some(stage) {
                match attempt.state {
                    Status::Failed => State::Failed,
                    Status::Cancelled => State::Interrupted,
                    Status::Paused | Status::NeedsInput => State::Waiting,
                    _ if attempt.resume_at.is_some() => State::Waiting,
                    _ => State::Active,
                }
            } else if current == Some(Stage::Verify) || attempt.step < step {
                if stage == Stage::Build {
                    State::Passed
                } else {
                    return None;
                }
            } else {
                State::Passed
            };
            Some(Visit::new(stage, state, None))
        })
        .collect();
    Cow::Owned(Workflow {
        delivery: Some(Delivery::Local),
        current: current.map(|stage| Current {
            stage,
            state: visits
                .iter()
                .find(|v| v.stage == stage)
                .map_or(State::Active, |v| v.state),
        }),
        remediator: false,
        visits,
        loops: Vec::new(),
    })
}

fn next_actor(app: &App, task: &Task, current: Stage, remediator: bool) -> &'static str {
    if matches!(app.current_situation, Some(Situation::Provider(_))) {
        return "Supervisor";
    }
    match app.current_situation.as_ref().map(Situation::next) {
        Some(Next::Owner) => return "Owner",
        Some(Next::None) => return "—",
        Some(Next::Automatic) | None => {}
    }
    if matches!(
        task.status(),
        Status::NeedsInput
            | Status::NeedsDependency
            | Status::NeedsApproval
            | Status::Paused
            | Status::Failed
    ) || task.definition().kind == Kind::Human
    {
        return "Owner";
    }
    match current {
        Stage::Build => "Worker",
        Stage::Repair if remediator => "Remediator",
        Stage::Repair => "Worker",
        Stage::Review => "Reviewer",
        Stage::Validate => "Final judge",
        _ => "Supervisor",
    }
}

struct Pass {
    id: Option<i64>,
    state: State,
    failed: bool,
    reused: bool,
    elapsed_ms: Option<i64>,
}

fn passes(visits: &[Visit], stage: Stage) -> Vec<Pass> {
    let mut passes: Vec<Pass> = Vec::new();
    for visit in visits.iter().filter(|v| v.stage == stage) {
        let reused = visit.reused_from_task.is_some();
        let elapsed = if reused || visit.state == State::Skipped {
            Some(0)
        } else {
            visit.elapsed_ms
        };
        if let Some(pass) = passes
            .last_mut()
            .filter(|p| p.id.is_some() && p.id == visit.pass)
        {
            // A decided verdict applies to the whole pass. An operational failure
            // may be followed by a successful retry within that same pass.
            if pass.state != State::ChangesRequested {
                pass.state = visit.state;
            }
            pass.failed |= visit.state.is_failure();
            pass.reused &= reused;
            pass.elapsed_ms = pass.elapsed_ms.zip(elapsed).map(|(a, b)| a + b);
        } else {
            passes.push(Pass {
                id: visit.pass,
                state: visit.state,
                failed: visit.state.is_failure(),
                reused,
                elapsed_ms: elapsed,
            });
        }
    }
    passes
}

fn rail(
    stages: &[(Stage, bool)],
    visits: &[Visit],
    current: Stage,
    overlay: Option<State>,
    columns: usize,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut line = Line::default();
    for &(stage, applies) in stages {
        let passes = passes(visits, stage);
        let last = passes.last();
        let prior_failed = passes.iter().any(|p| p.failed);
        let repeats = passes.len();
        let state = overlay
            .filter(|_| current == stage)
            .or(last.map(|v| v.state))
            .unwrap_or(if applies {
                State::Pending
            } else {
                State::Skipped
            });
        let (glyph, color) = symbol(state);
        let mut label = format!("{glyph} {}", stage.label());
        if prior_failed && !state.is_failure() {
            label.push('!');
        }
        if repeats > 1 {
            label.push_str(&format!("×{repeats}"));
        }
        if last.is_some_and(|pass| pass.reused) {
            label.push_str(" ↺");
        } else if last.is_some_and(|v| v.state != State::Skipped) {
            label.push_str(&format!(
                " {}",
                compact_time(last.and_then(|v| v.elapsed_ms))
            ));
        }
        let arrow = " → ";
        if !line.spans.is_empty() && line.width() + width(arrow) + width(&label) > columns {
            rows.push(line);
            line = Line::default();
            line.spans.push(Span::styled("→ ", Style::new().fg(MUTED)));
        } else if !line.spans.is_empty() {
            line.spans.push(Span::styled(arrow, Style::new().fg(MUTED)));
        }
        line.spans
            .push(Span::styled(label, Style::new().fg(color).bold()));
    }
    rows.push(line);
    rows
}

pub(super) fn lines(
    app: &App,
    task: &Task,
    columns: usize,
    situation: &str,
    tone: Color,
) -> Vec<Line<'static>> {
    let attempt = task.attempts.last();
    let path = attempt.map(attempt_path);
    let path = path.as_deref();
    let visits = path.map_or(&[][..], |path| path.visits.as_slice());
    let human = task.definition().kind == Kind::Human;
    let checks = !human
        && app.backend.stored_task(task.id).is_none_or(|task| {
            let revision = task
                .attempts
                .last()
                .and_then(|a| task.revisions.iter().find(|r| r.number == a.revision));
            revision.unwrap_or_else(|| task.definition()).runs_checks()
        });
    let config = app.workflow_config;
    let recorded_current = path
        .filter(|_| !matches!(task.status(), Status::Pending | Status::NeedsApproval))
        .and_then(|p| p.current);
    let current = recorded_current.map_or(Stage::Setup, |c| c.stage);
    let delivery = path.and_then(|p| p.delivery).unwrap_or(config.delivery);
    let mut stages = vec![
        (Stage::Setup, true),
        (
            Stage::Baseline,
            checks && config.baseline && matches!(current, Stage::Setup | Stage::Baseline),
        ),
        (Stage::Build, !human),
    ];
    if current == Stage::Sync || visits.iter().any(|v| v.stage == Stage::Sync) {
        stages.push((Stage::Sync, true));
    }
    stages.extend([
        (Stage::Verify, checks),
        (Stage::Review, !human),
        (Stage::Validate, !human),
        (Stage::Commit, !human && app.hub.stored()),
        (Stage::Push, !human && delivery != Delivery::Local),
    ]);
    if delivery == Delivery::Pr {
        stages.push((Stage::Pr, !human));
    }
    let repair = path.and_then(|p| p.loops.last());
    if current == Stage::Repair || visits.iter().any(|v| v.stage == Stage::Repair) {
        // A hand-over inside the repair (remediator to worker) keeps Repair where it entered.
        let from = path
            .and_then(|p| {
                p.loops
                    .iter()
                    .rev()
                    .find(|turn| turn.to == Stage::Repair && turn.from != Some(Stage::Repair))
            })
            .and_then(|turn| turn.from)
            .unwrap_or(Stage::Build);
        let position = stages
            .iter()
            .position(|(stage, _)| *stage == from)
            .unwrap_or(2);
        stages.insert(position + 1, (Stage::Repair, true));
    }
    let overlay = match app.current_situation.as_ref() {
        Some(
            Situation::Dependency
            | Situation::Answer
            | Situation::Provider(_)
            | Situation::Paused
            | Situation::Capacity
            | Situation::Approval
            | Situation::Setup(_)
            | Situation::SupervisorMissing,
        ) => Some(State::Waiting),
        Some(Situation::Starting) if attempt.is_none() => Some(State::Active),
        _ => None,
    };
    let next = next_actor(app, task, current, path.is_some_and(|p| p.remediator));
    let mut lines = vec![Line::styled(
        format!(
            "{} · Next: {next} · {}",
            current.label(),
            attempt.map_or_else(
                || "No attempts yet".to_owned(),
                |_| format!("Attempt {}", task.attempts.len())
            )
        ),
        Style::new().bold(),
    )];
    lines.extend(rail(
        &stages,
        visits,
        current,
        overlay.or(recorded_current.map(|c| c.state)),
        columns,
    ));
    let failure = task
        .unresolved
        .as_ref()
        .map(|stop| stop.reason.as_str())
        .or_else(|| visits.last().and_then(|v| v.trigger.as_deref()))
        .or_else(|| {
            attempt
                .filter(|a| a.state == Status::Failed)
                .and_then(|a| a.outcome.lines().next().filter(|s| !s.is_empty()))
        });
    let reason = if repair.is_none() || overlay.is_some() || task.status() == Status::Failed {
        failure.filter(|_| overlay.is_none()).unwrap_or(situation)
    } else {
        ""
    };
    if !reason.is_empty() && reason != situation {
        lines.push(Line::raw(shortened(reason, columns)));
    }
    // With output open, use the recorded reason in place of repeated controls.
    // A new reason should not move the log while its output is being selected.
    if reason.is_empty()
        || reason == situation
        || app.output == Output::Hidden
        || app.current_explanation.is_some()
    {
        lines.push(Line::styled(
            shortened(situation, columns),
            Style::new().fg(tone),
        ));
    }
    if let Some(repair) = repair {
        lines.push(Line::styled(
            shortened(&loop_label(repair), columns),
            Style::new().fg(WARN),
        ));
    }
    if let Some(reused) = visits.iter().rev().find(|v| v.reused_from_task.is_some()) {
        lines.push(Line::styled(
            shortened(
                &format!("{} {}", reused.stage.label(), reuse_label(reused)),
                columns,
            ),
            Style::new().fg(ACCENT),
        ));
    }
    if let Some(a) = attempt.filter(|a| a.id.is_none()) {
        lines.push(Line::raw(format!("Simulation · step {}/6", a.step)));
    } else if let Some(at) = attempt.and_then(|a| a.resume_at) {
        let seconds = at
            .saturating_duration_since(std::time::Instant::now())
            .as_millis()
            .div_ceil(1000);
        lines.push(Line::styled(
            format!(
                "Resumes in {}",
                crate::clock::format_remaining(seconds.try_into().unwrap_or(i64::MAX))
            ),
            Style::new().fg(WARN),
        ));
    } else if let Some(readiness) = app
        .readiness
        .as_ref()
        .filter(|r| !r.live && app.supervisor_alive != Some(true))
    {
        let text = if readiness.blockers == 0 {
            "Can run · u Readiness".to_owned()
        } else {
            format!("Run blocked ({}) · u Readiness", readiness.blockers)
        };
        if matches!(task.status(), Status::Pending | Status::NeedsApproval) {
            lines.push(Line::raw(text));
        }
    }
    let settings = attempt.map_or_else(|| &task.definition().settings, |a| &a.revision.settings);
    lines.push(Line::styled(
        budget(task.used(), settings.attempt_limit),
        Style::new().fg(MUTED),
    ));
    lines
}

fn loop_label(repair: &crate::application::workflow::Loop) -> String {
    let from = repair.from.map_or("Prior attempt", Stage::label);
    format!("↶ {from} → {} · {}", repair.to.label(), repair.reason)
}

fn reuse_label(visit: &Visit) -> String {
    let check = visit.check.as_deref().unwrap_or("check");
    match visit.reused_from_task {
        Some(task) => format!("reused from task #{task} · {check}"),
        None => format!("{check} · executed"),
    }
}

pub(crate) fn details(task: &Task) -> String {
    use std::fmt::Write;
    let mut out = format!("#{} {}\n", task.id, task.definition().title);
    for (i, attempt) in task.attempts.iter().enumerate().rev() {
        let path = attempt_path(attempt);
        let _ = writeln!(out, "\nAttempt {} · {}", i + 1, attempt.state.label());
        if let Some(current) = path.current.filter(|c| {
            path.visits
                .iter()
                .rfind(|v| v.stage == c.stage)
                .is_none_or(|v| state_label(v.state) != state_label(c.state))
        }) {
            let _ = writeln!(
                out,
                "Current · {} · {}",
                current.stage.label(),
                state_label(current.state)
            );
        }
        let mut loops = path.loops.iter().peekable();
        for visit in &path.visits {
            while loops
                .peek()
                .is_some_and(|item| item.at <= visit.at.unwrap_or(i64::MAX))
            {
                let repair = loops.next().expect("loop was peeked");
                let _ = writeln!(out, "{}", loop_label(repair));
            }
            let (glyph, _) = symbol(visit.state);
            let time = if visit.reused_from_task.is_some() || visit.state == State::Skipped {
                String::new()
            } else {
                format!(
                    " · {}",
                    visit
                        .elapsed_ms
                        .map_or("time unknown".into(), limits::elapsed)
                )
            };
            let provenance = visit
                .check
                .as_ref()
                .map_or(String::new(), |_| format!(" · {}", reuse_label(visit)));
            let _ = writeln!(
                out,
                "{glyph} {} · {}{time}{provenance}",
                visit.stage.label(),
                state_label(visit.state)
            );
            if let Some(trigger) = &visit.trigger {
                let _ = writeln!(out, "  {trigger}");
            }
        }
        for repair in loops {
            let _ = writeln!(out, "{}", loop_label(repair));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_pass_sums_recorded_time_and_only_marks_full_reuse() {
        let mut executed = Visit::new(Stage::Verify, State::Interrupted, Some(2_000));
        executed.pass = Some(1);
        let mut failed = Visit::new(Stage::Verify, State::Failed, Some(1_000));
        failed.pass = Some(1);
        let mut retry = Visit::new(Stage::Verify, State::Passed, Some(3_000));
        retry.pass = Some(1);
        let mut reused = Visit::new(Stage::Verify, State::Passed, None);
        reused.pass = Some(1);
        reused.reused_from_task = Some(5);
        let mut next_pass = reused.clone();
        next_pass.pass = Some(2);

        let passes = passes(&[executed, failed, retry, reused, next_pass], Stage::Verify);
        assert_eq!(passes.len(), 2);
        assert_eq!(passes[0].state, State::Passed);
        assert!(passes[0].failed);
        assert_eq!(passes[0].elapsed_ms, Some(6_000));
        assert!(!passes[0].reused);
        assert!(passes[1].reused);
    }

    #[test]
    fn changes_requested_fails_the_review_pass_in_either_order() {
        let mut rejected = Visit::new(Stage::Review, State::ChangesRequested, Some(2_000));
        rejected.pass = Some(1);
        let mut accepted = Visit::new(Stage::Review, State::Passed, Some(3_000));
        accepted.pass = Some(1);
        let mut next_pass = accepted.clone();
        next_pass.pass = Some(2);

        for steps in [
            [rejected.clone(), accepted.clone(), next_pass.clone()],
            [accepted, rejected, next_pass],
        ] {
            let passes = passes(&steps, Stage::Review);
            assert_eq!(passes.len(), 2);
            assert_eq!(passes[0].state, State::ChangesRequested);
            assert!(passes[0].failed);
            assert_eq!(passes[0].elapsed_ms, Some(5_000));
            assert_eq!(passes[1].state, State::Passed);
        }
    }
}
