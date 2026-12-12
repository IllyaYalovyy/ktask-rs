//! Current Task's workflow rail and the scrollable path of each recorded attempt.
use super::{
    ACCENT, BAD, MUTED, OK, WARN,
    text::{shortened, width, wrapped},
};
use crate::{
    app::{App, Output},
    application::{
        direction::{Recorded, one_line},
        limits,
        progress::REPAIR_ROUNDS,
        repair_round::{
            CLAIM_LABEL, REPAIR_SUMMARY_LABEL, REVIEW_SUMMARY_LABEL, SUMMARY_LOG_POINTER,
            sentence_ends,
        },
        situation::Situation,
        workflow::{Current, Delivery, Stage, State, Visit, Workflow},
    },
    presentation::{Attempt, Kind, Status, Task, duration},
};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use std::borrow::Cow;

const SUMMARY_ROWS: usize = 4;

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
                    Status::Paused => State::Waiting,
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
        repair_round: 0,
        repair_reason: None,
        live_repair: None,
        redirect: None,
        review_summary: None,
        visits,
        loops: Vec::new(),
    })
}

struct Pass {
    id: Option<i64>,
    state: State,
    failed: bool,
    reused_from: Option<i64>,
    elapsed_ms: Option<i64>,
}

fn passes(visits: &[Visit], stage: Stage) -> Vec<Pass> {
    let mut passes: Vec<Pass> = Vec::new();
    for visit in visits.iter().filter(|v| v.stage == stage) {
        let elapsed = if visit.reused_from_task.is_some() || visit.state == State::Skipped {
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
            if pass.reused_from != visit.reused_from_task {
                pass.reused_from = None;
            }
            pass.elapsed_ms = pass.elapsed_ms.zip(elapsed).map(|(a, b)| a + b);
        } else {
            passes.push(Pass {
                id: visit.pass,
                state: visit.state,
                failed: visit.state.is_failure(),
                reused_from: visit.reused_from_task,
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
        if let Some(source) = last.and_then(|pass| pass.reused_from) {
            label.push_str(&format!(" (reused from #{source})"));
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
    status: &str,
    tone: Color,
    reason: Option<String>,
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
        _ if app.terminal_startup.is_some() => Some(State::Active),
        _ if status == "Runner stopped" => Some(State::Waiting),
        Some(
            Situation::Question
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
    use std::fmt::Write as _;
    let mut summary = status.to_owned();
    if let Some(attempt) =
        attempt.filter(|_| !matches!(task.status(), Status::Pending | Status::NeedsApproval))
    {
        let _ = write!(
            summary,
            " · {} · attempt {}",
            duration(attempt.elapsed_ms),
            task.attempt_number
        );
        let limit = attempt.revision.settings.attempt_limit;
        if limit > 0 {
            let _ = write!(summary, " of {limit}");
        }
        if let Some(round) = path.map(|p| p.repair_round).filter(|&round| round > 0) {
            let _ = write!(summary, " · repair round {round} of {REPAIR_ROUNDS}");
        }
    }
    if task.stop_after_completion {
        summary.push_str(" · stops after this task");
    }
    let mut lines = wrapped(&summary, columns.max(1))
        .into_iter()
        .map(|line| Line::styled(line, Style::new().fg(tone).bold()))
        .collect::<Vec<_>>();
    lines.extend(rail(
        &stages,
        visits,
        current,
        overlay.or(recorded_current.map(|c| c.state)),
        columns,
    ));
    let active = path
        .filter(|_| recorded_current.is_some())
        .and_then(|p| p.live_repair.as_ref());
    let review = path.and_then(|p| p.review_summary.as_deref());
    let detail = active.map(|repair| match repair.timeout_detail() {
        Some((name, explanation)) => timeout_detail(repair.stage, name, &explanation, columns),
        None => repair.reason(),
    });
    let detail = detail.as_deref().or(review);
    let claim = active
        .and_then(|repair| repair.worker_claim.as_deref())
        .map(|claim| format!("{CLAIM_LABEL} {claim}"));
    let redirect = path
        .filter(|_| recorded_current.is_some())
        .and_then(|p| p.redirect.as_ref());
    let reason = reason.or_else(|| {
        if active.is_some() || review.is_some() {
            return None;
        }
        if current != Stage::Repair {
            return None;
        }
        let path = path?;
        path.repair_reason.clone().or_else(|| {
            path.loops
                .iter()
                .rev()
                .find(|turn| turn.to == Stage::Repair)
                .map(|turn| turn.reason.clone())
        })
    });
    let reason = reason.map(|reason| {
        format!(
            "Why: {}",
            reason.split_whitespace().collect::<Vec<_>>().join(" ")
        )
    });
    if app.output == Output::Log
        && attempt.is_some_and(|attempt| attempt.workflow.is_some())
        && matches!(task.status(), Status::Running | Status::Paused)
        && (active.is_some()
            || matches!(
                current,
                Stage::Verify | Stage::Review | Stage::Validate | Stage::Repair
            ))
    {
        let direction = redirect.map(redirect_text);
        // Review advice can include a count above the individual blocker names.
        let detail_limit = if active.is_some() { 2 } else { SUMMARY_ROWS };
        let sections = [
            (detail, detail_limit, "See the log."),
            (claim.as_deref(), 2, "See the log."),
            (direction.as_deref(), 2, "See Path."),
            (reason.as_deref(), 2, "See the log."),
        ];
        append_open_log_details(&mut lines, &sections, columns, tone);
        return lines;
    }
    let detail_label = if active.is_some() {
        REPAIR_SUMMARY_LABEL
    } else {
        REVIEW_SUMMARY_LABEL
    };
    if let Some(detail) = detail.filter(|_| active.is_some_and(|r| r.timeout_reason.is_some())) {
        lines.extend(
            compact_rows(detail, columns, SUMMARY_ROWS, SUMMARY_LOG_POINTER)
                .into_iter()
                .map(|line| Line::styled(line, Style::new().fg(tone))),
        );
    } else {
        append_summary(&mut lines, detail, detail_label, columns, tone);
    }
    append_summary(&mut lines, claim.as_deref(), CLAIM_LABEL, columns, tone);
    if let Some(redirect) = redirect {
        lines.extend(
            redirect_rows(redirect, columns)
                .into_iter()
                .map(|line| Line::styled(line, Style::new().fg(tone))),
        );
    }
    // An ops sentence is written once for its text, so it can wrap in full.
    let summarized = super::current::ops_reason(app, task).is_some();
    if !summarized && app.output != Output::Hidden && active.is_none() && review.is_none() {
        // A changing cause must not move the open log and its selected cells.
        lines.push(reason.map_or_else(Line::default, |reason| {
            Line::styled(shortened(&reason, columns), Style::new().fg(tone))
        }));
    } else if let Some(reason) = reason {
        let columns = columns.max(1);
        let mut rows = wrapped(&reason, columns);
        let limit = if summarized { 4 } else { 2 };
        if rows.len() > limit {
            rows.truncate(limit);
            if let Some(last) = rows.last_mut() {
                *last = shortened(&format!("{last}…"), columns);
            }
        }
        lines.extend(
            rows.into_iter()
                .map(|line| Line::styled(line, Style::new().fg(tone))),
        );
    }
    lines
}

fn redirect_text(redirect: &Recorded) -> String {
    format!(
        "Direction · round {} · not improving, redirected: {}",
        redirect.round,
        one_line(&redirect.evidence)
    )
}

/// The judge's evidence for a redirect in force, at most two rows.
fn redirect_rows(redirect: &Recorded, columns: usize) -> Vec<String> {
    let mut rows = wrapped(&redirect_text(redirect), columns.max(1));
    if rows.len() > 2 {
        rows.truncate(2);
        if let Some(last) = rows.last_mut() {
            *last = shortened(&format!("{last}…"), columns);
        }
    }
    rows
}

fn append_open_log_details(
    lines: &mut Vec<Line<'static>>,
    sections: &[(Option<&str>, usize, &str)],
    columns: usize,
    tone: Color,
) {
    // Reserve space before a verdict enters Repair, since that transition can
    // wrap the rail as well as introduce a summary. Selections use screen rows.
    const WORKFLOW_ROWS: usize = 8;
    const HEADER_ROWS: usize = 4;
    if lines.len() > HEADER_ROWS {
        lines.truncate(HEADER_ROWS - 1);
        lines.push(Line::styled("More stages in Path.", Style::new().fg(MUTED)));
    }
    let mut remaining = sections
        .iter()
        .filter(|(text, _, _)| text.is_some())
        .count();
    for &(text, max_rows, pointer) in sections {
        if let Some(text) = text {
            remaining -= 1;
            // Leave at least one row for each of the remaining sections.
            let limit = (WORKFLOW_ROWS - lines.len() - remaining).min(max_rows);
            lines.extend(
                compact_rows(text, columns, limit, pointer)
                    .into_iter()
                    .map(|line| Line::styled(line, Style::new().fg(tone))),
            );
        }
    }
    lines.resize_with(WORKFLOW_ROWS, Line::default);
}

fn timeout_detail(stage: Stage, name: &str, explanation: &str, columns: usize) -> String {
    let prefix = format!("{} check", stage.label());
    let suffix = " timed out. ";
    // Keep the timeout and the start of its explanation together on the first row,
    // including when the open Log leaves only one row for this detail.
    let explanation_cells = width(explanation).min(columns / 2);
    let name_cells = columns.saturating_sub(width(&prefix) + 1 + width(suffix) + explanation_cells);
    let name = shortened(
        &name.split_whitespace().collect::<Vec<_>>().join(" "),
        name_cells,
    );
    let separator = if name.is_empty() { "" } else { " " };
    format!("{prefix}{separator}{name}{suffix}{explanation}")
}

fn compact_rows(text: &str, columns: usize, limit: usize, pointer: &str) -> Vec<String> {
    let mut rows = wrapped(text.trim(), columns);
    if rows.len() > limit {
        rows.truncate(limit);
        let last = rows
            .last_mut()
            .expect("a compact summary allows at least one row");
        let preview = super::text::clip(last, columns.saturating_sub(width(pointer) + 2));
        *last = format!("{}… {pointer}", preview.trim_end());
    }
    rows
}

fn append_summary(
    lines: &mut Vec<Line<'static>>,
    summary: Option<&str>,
    label: &str,
    columns: usize,
    tone: Color,
) {
    if let Some(summary) = summary {
        lines.extend(
            summary_rows(summary, label, columns)
                .into_iter()
                .map(|line| Line::styled(line, Style::new().fg(tone))),
        );
    }
}

fn summary_rows(summary: &str, label: &str, columns: usize) -> Vec<String> {
    let width = columns.max(1);
    let summary = summary.trim();
    let rows = wrapped(summary, width);
    if rows.len() <= SUMMARY_ROWS {
        return rows;
    }
    let body = summary.strip_prefix(label).unwrap_or(summary);
    let label_len = summary.len() - body.len();
    let complete_sentences = sentence_ends(body)
        .map(|end| {
            wrapped(
                &format!("{} {SUMMARY_LOG_POINTER}", &summary[..label_len + end]),
                width,
            )
        })
        .take_while(|rows| rows.len() <= SUMMARY_ROWS)
        .last();
    complete_sentences.unwrap_or_else(|| wrapped(&format!("{label} {SUMMARY_LOG_POINTER}"), width))
}

fn loop_label(repair: &crate::application::workflow::Loop) -> String {
    let from = repair.from.map_or("Prior attempt", Stage::label);
    let round = repair
        .round
        .map_or(String::new(), |n| format!(" round {n}"));
    format!(
        "↶ {from} → {}{round} · {}",
        repair.to.label(),
        repair.reason
    )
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
    fn long_timeout_names_leave_space_for_a_short_explanation() {
        let detail = timeout_detail(
            Stage::Verify,
            "build\nintegration for several different platforms with local test fixtures",
            "Setup stalled.",
            68,
        );
        assert!(detail.starts_with("Verify check build integration"));
        assert!(detail.ends_with("… timed out. Setup stalled."));
        assert!(width(&detail) <= 68);
    }

    #[test]
    fn summary_rows_preserves_fitting_text_and_complete_sentences() {
        let label = "Worker claim (unverified):";
        let sentences = "I fixed issue No. 42 in result.txt. I also fixed the header.";
        let fitting = format!("{label}\n{sentences}\nI checked the export.\nThe test is ready.");
        assert_eq!(
            summary_rows(&fitting, label, 70),
            [
                label,
                sentences,
                "I checked the export.",
                "The test is ready."
            ]
        );
        let oversized = format!("{}ends here.", "The long last sentence ".repeat(24));
        let text = format!("{label} {sentences} {oversized}");
        assert_eq!(
            summary_rows(&text, label, 70).join(" "),
            format!("{label} {sentences} See the log for the rest.")
        );
        let answer = "I changed the default answer to no.";
        for (first, next) in [
            (answer, "42 regression cases now cover"),
            (answer, "The regression tests now cover"),
            (
                "I finished the update in Jan.",
                "12 regression cases now cover",
            ),
            (
                "I finished the update on 1 Jan.",
                "12 regression cases now cover",
            ),
            ("I restored the export.", "ktask now lists every record in"),
        ] {
            let text = format!("{label} {first} {next} {oversized}");
            for columns in [70, 100] {
                assert_eq!(
                    summary_rows(&text, label, columns).join(" "),
                    format!("{label} {first} See the log for the rest."),
                    "{first} at {columns} columns"
                );
            }
        }
    }

    #[test]
    fn summary_rows_shows_only_label_and_pointer_when_first_sentence_overflows() {
        let claim_label = "Worker claim (unverified):";
        for start in [
            "I corrected empty-input totals",
            "1. Restore the missing export rows",
            "I fixed the Jan. 1 rollover by comparing the exported totals",
            "I repaired the 1 Jan. rollover by comparing the exported totals",
            "I fixed the Sept. 30 rollover by comparing the exported totals",
            "I corrected issue No. 42",
            "I corrected issue no. 42",
            "I corrected issue no. 42 regression cases now cover",
            "I checked rows up to no. 42",
            "I moved the default option to no. 42 in the list",
            "I corrected the difference between . and the project root",
            "I corrected the difference between .. and the project root",
            "I fixed the handling of ! in shell conditions",
            "I fixed the handling of ? in glob patterns",
            "I compared expected vs. actual totals",
            "I checked the totals for Dr. Smith",
            "I checked the totals for multiple cases, e.g. empty groups",
        ] {
            let text = format!("{start} {}ends here.", "and its export ".repeat(30));
            let claim = format!("{claim_label} {text}");
            for columns in [70, 100] {
                assert_eq!(
                    summary_rows(&text, "Repair summary:", columns),
                    ["Repair summary: See the log for the rest."],
                    "{start} at {columns} columns"
                );
                assert_eq!(
                    summary_rows(&claim, claim_label, columns),
                    ["Worker claim (unverified): See the log for the rest."],
                    "{start} at {columns} columns"
                );
            }
        }
    }

    #[test]
    fn summary_rows_distinguishes_continuing_abbreviations_from_sentence_endings() {
        let label = "Worker claim (unverified):";
        let tail = format!("{}this week.", "the results and the export ".repeat(24));
        for (continuation, first_sentence, new_clause) in [
            (
                "I moved the default option to no. 42 before release and verified",
                "I changed the default answer to no.",
                "42 regression cases now cover",
            ),
            (
                "I fixed the U.S. English locale and verified",
                "The nightly job now runs at 9 p.m.",
                "The regression tests now cover",
            ),
            (
                "I changed the default option to no. 42 because it can handle",
                "I set the answer to no.",
                "42 cases cover",
            ),
            (
                "I checked rows up to no. 42 in the export and compared",
                "The confirmation dialog now defaults to no.",
                "42 regression cases now cover",
            ),
            (
                "I replayed the Jan. 1 rollover and compared",
                "I finished the update in Jan.",
                "42 regression cases now cover",
            ),
            (
                "The nightly job runs at 9 p.m. UTC and processes",
                "The nightly job now runs at 9 p.m.",
                "Retries begin after checking",
            ),
            (
                "The nightly job runs at 9 p.m. Tuesday and processes",
                "The nightly job now runs at 9:30 p.m.",
                "Backups start after checking",
            ),
            (
                "I corrected the conversion from 9 p.m. London time to UTC and verified",
                "The nightly job now runs at 9 p.m.",
                "Retries begin after checking",
            ),
            (
                "I fixed the U.S. English locale and verified",
                "I enabled exports in the U.S.",
                "Retries now cover",
            ),
            (
                "I corrected the conversion from 9 p.m. New York Time to UTC and verified",
                "The nightly job now runs at 9 p.m.",
                "The time changed after testing",
            ),
            (
                "I corrected the U.S. English translation of the export dialog and verified",
                "I enabled exports in the U.S.",
                "CI now checks every exported row in",
            ),
            (
                "I corrected the U.S. English translations of the export dialogs and verified",
                "I enabled exports in the U.S.",
                "CI checks every exported row in",
            ),
            (
                "I corrected the U.S. English translations used by the export dialog and verified",
                "I enabled exports in the U.S.",
                "Each row now includes the results for",
            ),
        ] {
            let one_sentence = format!("{label} {continuation} {tail}");
            let two_sentences = format!("{label} {first_sentence} {new_clause} {tail}");
            for columns in [70, 100] {
                assert_eq!(
                    summary_rows(&one_sentence, label, columns),
                    ["Worker claim (unverified): See the log for the rest."],
                    "{continuation} at {columns} columns"
                );
                assert_eq!(
                    summary_rows(&two_sentences, label, columns).join(" "),
                    format!("{label} {first_sentence} See the log for the rest."),
                    "{first_sentence} at {columns} columns"
                );
            }
        }

        let first_sentence = "I changed the export.";
        let text = format!(
            "{label} {first_sentence} I moved the default option to no. 42 which will affect {tail}"
        );
        for columns in [70, 100] {
            assert_eq!(
                summary_rows(&text, label, columns).join(" "),
                format!("{label} {first_sentence} See the log for the rest."),
                "a numbered reference in the second sentence at {columns} columns"
            );
        }
    }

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
        assert_eq!(passes[0].reused_from, None);
        assert_eq!(passes[1].reused_from, Some(5));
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
