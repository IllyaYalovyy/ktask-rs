//! Modal dialogs: body, fields, hint and buttons; details dialogs jump to search matches.
use super::{
    ACCENT, BG, MUTED, TEXT, WARN, buttons, panel, run_label,
    text::{clip, tail, wrap_rows, wrapped},
};
use crate::{
    app::{Action, App},
    dialog::{Dialog, DialogKind, Field},
};
use crate::{
    app::{EvidenceSection, View},
    backend::EvidenceAt,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::Line,
    widgets::{Clear, Paragraph},
};
use std::{borrow::Cow, ops::Range};

fn hint(dialog: &Dialog, has_position: bool) -> Cow<'_, str> {
    if !dialog.error.is_empty() {
        if dialog.task_settings.is_some() {
            let other_panel = if dialog.settings_open() {
                "task text"
            } else {
                "settings"
            };
            return format!("{}\nCtrl-T: {other_panel}", dialog.error).into();
        }
        return dialog.error.as_str().into();
    }
    if dialog.task_settings.is_some() {
        if dialog.settings_open() {
            return "Enter / Ctrl-S: save task · Esc / Ctrl-T: task text\nTab: field · Space: choice · Ctrl-A: clear".into();
        }
        let save = if dialog.editing_lines() {
            "Enter: new line · Ctrl-S: save"
        } else {
            "Enter / Ctrl-S: save"
        };
        let position = if has_position {
            "\nAlt-Up/Down: position · Esc: cancel"
        } else {
            ""
        };
        return format!("{save} · Ctrl-T: settings\nTab: field · Ctrl-A: clear{position}").into();
    }
    if has_position {
        return "Alt-Up/Down: position · Ctrl-S: apply · Esc: cancel".into();
    }
    match dialog.kind {
        DialogKind::Inspect { .. } => {
            "[ ] attempt · s summary · v reviews · f failures · n/p step · o output · t artifacts"
        }
        DialogKind::Report { running: true, .. } => {
            "s stop · [ ] older/newer · b reports · Esc: close, it keeps running"
        }
        DialogKind::Report { finished: true, .. } => {
            "f fix this · [ ] older/newer · b reports · Wheel / PgUp / PgDn · Esc"
        }
        DialogKind::Report { .. } => {
            "[ ] older/newer · b reports · Wheel / PgUp / PgDn: scroll · Esc: close"
        }
        DialogKind::FixView { running: true, .. } => {
            "s stop · [ ] older/newer · b fixes · Esc: close, it keeps running"
        }
        DialogKind::FixView { .. } => {
            "[ ] older/newer · b fixes · Wheel / PgUp / PgDn: scroll · Esc: close"
        }
        DialogKind::FixConfirm(_) => "Enter / Ctrl-S: start the fix · Esc: cancel",
        DialogKind::RevisionDecision { .. } => {
            "Wheel / PgUp / PgDn: scroll · Enter / Ctrl-S: confirm · Esc: cancel"
        }
        DialogKind::StorageConfirm(_) => "Enter / Ctrl-S: delete evidence · Esc: cancel",
        DialogKind::BuildCacheConfirm(_) => "Enter / Ctrl-S: confirm · Esc: cancel",
        DialogKind::RaiseLimit(_) | DialogKind::RaiseStorage(_) => {
            "Enter / Ctrl-S: raise and resume · Esc: cancel"
        }
        DialogKind::QueueReviewPending => "Esc: cancel",
        _ if dialog.read_only() => "Wheel / PgUp / PgDn: scroll · Esc: close",
        _ => "Tab: field · Space: choice · Ctrl-A: clear · Ctrl-S: apply",
    }
    .into()
}

fn field_height(field: &Field, editor_height: usize) -> usize {
    1 + if field.editor.is_some() {
        editor_height
    } else {
        1
    }
}

fn field_window(dialog: &mut Dialog, budget: usize, editor_height: usize) -> (Range<usize>, usize) {
    let visible = dialog.visible_fields();
    if visible.is_empty() {
        return (visible, 0);
    }
    let height = |index: usize| field_height(&dialog.fields[index], editor_height);
    let capacity = (budget / 2)
        .min(dialog.field_limit.unwrap_or(usize::MAX))
        .max(1);
    let focus = dialog.focus.clamp(visible.start, visible.end - 1);
    let mut start = dialog
        .field_offset
        .clamp(visible.start, focus)
        .max((focus + 1).saturating_sub(capacity));
    let mut rows = (start..focus).map(height).sum::<usize>();
    while start < focus && rows + height(focus) > budget {
        rows -= height(start);
        start += 1;
    }
    let mut end = focus;
    while end < visible.end && end - start < capacity && rows + height(end) <= budget {
        rows += height(end);
        end += 1;
    }
    dialog.field_offset = start;
    dialog.field_capacity = if dialog.settings_open() {
        capacity
    } else {
        (end - start).max(1)
    };
    (start..end, rows)
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    app.hits.clear();
    app.selection.begin_frame();
    let mut dialog = app.dialog.take().expect("dialog exists");
    if let DialogKind::Move(proposal) = &mut dialog.kind {
        super::queue_move::draw(frame, app, area, proposal, &dialog.error);
        app.dialog = Some(dialog);
        return;
    }
    let position = dialog.position_field();
    let body_text = if let Some(settings) = dialog.task_settings.as_ref().filter(|s| s.open) {
        settings.body.clone()
    } else if let Some(index) = position {
        let preview = app.position_preview(dialog.fields[index].value.trim(), None);
        if dialog.body.is_empty() {
            preview
        } else {
            format!("{preview}\n{}", dialog.body)
        }
    } else {
        dialog.body.clone()
    };
    let width = area.width.min(78).saturating_sub(2) as usize;
    let editor_height = if area.height < 24 { 2 } else { 3 };
    let all_field_rows: usize = dialog
        .visible_fields()
        .map(|index| field_height(&dialog.fields[index], editor_height))
        .sum();
    let lines = wrapped(&body_text, width);
    // Errors wrap in full: their end often names the file or value to fix.
    let history_inspect =
        app.view == View::History && matches!(dialog.kind, DialogKind::Inspect { .. });
    let help = if history_inspect && dialog.error.is_empty() {
        Cow::Owned(history_hint(app, &dialog))
    } else {
        hint(&dialog, position.is_some())
    };
    let hint = wrapped(help.trim_end(), width);
    let overflow_rows = usize::from(matches!(dialog.kind, DialogKind::RevisionDecision { .. }));
    let hint_rows = if matches!(dialog.kind, DialogKind::Inspect { .. }) && dialog.error.is_empty()
    {
        1
    } else {
        (hint.len() + overflow_rows).max(2)
    };
    let action_rows = if matches!(
        dialog.kind,
        DialogKind::Inspect { .. } | DialogKind::Readiness
    ) {
        3
    } else {
        2
    };
    let height = (lines.len() + all_field_rows + 2 + hint_rows + action_rows)
        .max(12)
        .min(usize::from(area.height - 2)) as u16;
    let popup = Rect::new(
        area.x + (area.width - area.width.min(78)) / 2,
        area.y + (area.height - height) / 2,
        area.width.min(78),
        height,
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(
        panel(format!(
            " {} ",
            if dialog.settings_open() {
                "Task settings"
            } else {
                &dialog.title
            }
        ))
        .border_style(Style::new().fg(ACCENT)),
        popup,
    );
    let inner = Rect::new(popup.x + 1, popup.y + 1, popup.width - 2, popup.height - 2);
    // A long error takes at most half the dialog, so the fields it names stay in view.
    let hint_rows = (hint_rows as u16).min((inner.height / 2).max(1));
    let action_rows = action_rows as u16;
    let body_min = if dialog.settings_open() {
        lines.len().min(5) as u16
    } else {
        1
    };
    let field_budget = usize::from(
        inner
            .height
            .saturating_sub(body_min + action_rows + hint_rows),
    );
    let (shown, field_rows) = field_window(&mut dialog, field_budget, editor_height);
    let fields_overflow = shown != dialog.visible_fields();
    let [body, fields, error, actions] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(field_rows as u16),
        Constraint::Length(hint_rows),
        Constraint::Length(action_rows),
    ])
    .areas(inner);
    position_dialog(
        &mut dialog,
        &body_text,
        &lines,
        body.height as usize,
        popup.width.saturating_sub(2) as usize,
    );
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(dialog.scroll)
                .take(body.height as usize)
                .map(Line::raw)
                .collect::<Vec<_>>(),
        ),
        body,
    );
    app.selection.zone(body);
    draw_fields(frame, app, &mut dialog, fields, shown, editor_height);
    let mut hint = hint
        .into_iter()
        .take(usize::from(error.height).saturating_sub(overflow_rows))
        .map(Line::raw)
        .collect::<Vec<_>>();
    if overflow_rows > 0 && dialog.scroll < dialog.max_scroll {
        hint.push(Line::styled("↓ More below", Style::new().fg(ACCENT)));
    }
    frame.render_widget(
        Paragraph::new(hint).style(Style::new().fg(if dialog.error.is_empty() {
            MUTED
        } else {
            WARN
        })),
        error,
    );
    let decision_label = match dialog.kind {
        DialogKind::RevisionDecision {
            revision, approve, ..
        } => {
            let verb = if approve { "Approve" } else { "Reject" };
            Some(format!("{verb} revision {revision}"))
        }
        _ => None,
    };
    let controls = if let Some(label) = decision_label.as_deref() {
        vec![
            (label, Action::Submit),
            ("Cancel", Action::Cancel),
            ("Up", Action::Scroll(-8)),
            ("Down", Action::Scroll(8)),
            ("Copy", Action::Copy),
        ]
    } else if history_inspect {
        history_controls(app, &dialog)
    } else {
        controls(app, &dialog, position.is_some(), fields_overflow)
    };
    buttons(frame, app, actions, &controls, true);
    app.dialog = Some(dialog);
}

fn controls(
    app: &App,
    dialog: &Dialog,
    has_position: bool,
    fields_overflow: bool,
) -> Vec<(&'static str, Action)> {
    if let DialogKind::Inspect { section, .. } = dialog.kind {
        let mut controls = vec![
            ("Summary", Action::EvidenceOpen(3)),
            ("Reviews", Action::EvidenceOpen(4)),
            ("Failures", Action::EvidenceOpen(5)),
            ("Results", Action::EvidenceOpen(1)),
            ("Output", Action::EvidenceOpen(0)),
            ("Transcripts", Action::EvidenceOpen(2)),
            ("Prev attempt", Action::PreviousAttempt),
            ("Next attempt", Action::NextAttempt),
        ];
        match section {
            0 => controls.extend([
                ("Older", Action::EvidencePage(1)),
                ("Newer", Action::EvidencePage(-1)),
                ("Chunk -", Action::EvidenceChunk(-1)),
                ("Chunk +", Action::EvidenceChunk(1)),
                ("Find", Action::FindEvidence),
                ("Refresh", Action::RefreshEvidence),
            ]),
            2 => controls.extend([
                ("Check -", Action::EvidenceArtifact(-1)),
                ("Check +", Action::EvidenceArtifact(1)),
                ("Older", Action::EvidencePage(1)),
                ("Newer", Action::EvidencePage(-1)),
                ("Find", Action::FindEvidence),
            ]),
            4 | 5 => controls.extend([
                ("Prev step", Action::EvidenceStep(-1)),
                ("Next step", Action::EvidenceStep(1)),
            ]),
            1 => controls.push(("Find", Action::FindEvidence)),
            _ => {}
        }
        controls.extend([
            ("Up", Action::Scroll(-8)),
            ("Down", Action::Scroll(8)),
            ("Close", Action::Cancel),
            ("Copy", Action::Copy),
        ]);
        return controls;
    }
    if matches!(dialog.kind, DialogKind::Readiness) {
        return readiness_controls(app);
    }
    if let DialogKind::FixView { running, .. } = dialog.kind {
        let mut controls = vec![("Copy", Action::Copy)];
        if running {
            controls.push(("s Stop", Action::FixStop));
        }
        controls.extend([
            ("Older", Action::FixStep(1)),
            ("Newer", Action::FixStep(-1)),
            ("b Fixes", Action::Fix),
            ("Up", Action::Scroll(-8)),
            ("Down", Action::Scroll(8)),
            ("Close", Action::Cancel),
        ]);
        return controls;
    }
    if let DialogKind::Report {
        running, finished, ..
    } = dialog.kind
    {
        let mut controls = vec![("Copy", Action::Copy)];
        if running {
            controls.push(("s Stop", Action::ReportStop));
        }
        if finished {
            controls.push(("f Fix", Action::Fix));
        }
        controls.extend([
            ("Older", Action::ReportStep(1)),
            ("Newer", Action::ReportStep(-1)),
            ("b Reports", Action::Investigate),
            ("Up", Action::Scroll(-8)),
            ("Down", Action::Scroll(8)),
            ("Close", Action::Cancel),
        ]);
        return controls;
    }
    let mut controls = form_controls(dialog);
    controls.insert(0, ("Copy", Action::Copy));
    if dialog.task_settings.is_some() && dialog.editing_lines() {
        controls.extend([
            ("Up", Action::EditorPage(false)),
            ("Down", Action::EditorPage(true)),
        ]);
    } else if dialog.task_settings.is_none() || dialog.max_scroll > 0 {
        controls.extend([("Up", Action::Scroll(-8)), ("Down", Action::Scroll(8))]);
    }
    if fields_overflow {
        controls.extend([
            ("Fields -", Action::Fields(-1)),
            ("Fields +", Action::Fields(1)),
        ]);
    }
    if has_position {
        controls.extend([
            ("Earlier", Action::Position(-1)),
            ("Later", Action::Position(1)),
        ]);
    }
    if dialog.task_settings.is_some() {
        controls.insert(
            0,
            (
                if dialog.settings_open() {
                    "Back"
                } else {
                    "Task settings"
                },
                Action::TaskSettings,
            ),
        );
    }
    controls
}

fn form_controls(dialog: &Dialog) -> Vec<(&'static str, Action)> {
    use Action::{Cancel, Submit};
    use DialogKind::*;
    if dialog.settings_open() {
        return vec![("Apply", Submit)];
    }
    let submit = match dialog.kind {
        Discussion { .. } => return vec![("Open", Submit), ("Close", Cancel)],
        BreakdownPending | QueueReviewPending => return vec![("Cancel", Cancel)],
        _ if dialog.read_only() => return vec![("Close", Cancel)],
        DiscussionEdit { .. } => "Save",
        Knowledge(ref session) => session.submit_label(),
        StorageConfirm(_) => "Delete evidence",
        BuildCacheConfirm(_) => "Confirm",
        FixConfirm(_) => "Start fix",
        RaiseLimit(_) | RaiseStorage(_) => "Raise and resume",
        _ => "Apply",
    };
    vec![(submit, Submit), ("Cancel", Cancel)]
}

fn history_hint(app: &App, dialog: &Dialog) -> String {
    let DialogKind::Inspect {
        id,
        attempt,
        section,
        ..
    } = dialog.kind
    else {
        return String::new();
    };
    let mut keys = Vec::new();
    if EvidenceSection::HISTORY.into_iter().any(|candidate| {
        candidate.index() != section && app.history_section_available(id, attempt, candidate)
    }) {
        keys.push("←/→ section");
    }
    if app.task(id).is_some_and(|task| task.attempts.len() > 1) {
        keys.push("[ ] attempt");
    }
    if !dialog.fields.is_empty() {
        keys.push("/ find");
    }
    if section == EvidenceSection::Overview.index() && app.backend.history_pr_available(id) {
        keys.push("u check PR");
    }
    keys.extend(["PgUp/PgDn scroll", "Esc close"]);
    keys.join(" · ")
}

fn history_controls(app: &App, dialog: &Dialog) -> Vec<(&'static str, Action)> {
    let DialogKind::Inspect {
        id,
        attempt,
        section,
        page,
        chunk,
        artifact,
        step,
        watermark,
        ..
    } = dialog.kind
    else {
        return Vec::new();
    };
    let current = EvidenceSection::from_index(section);
    let labels = [
        "Overview",
        "Summary",
        "Reviews",
        "Failures",
        "Results",
        "Output",
        "Transcripts",
    ];
    let mut controls = labels
        .into_iter()
        .zip(EvidenceSection::HISTORY)
        .filter(|&(_, candidate)| {
            candidate != current && app.history_section_available(id, attempt, candidate)
        })
        .map(|(label, candidate)| (label, Action::EvidenceOpen(candidate.index())))
        .collect::<Vec<_>>();
    if current == EvidenceSection::Overview && app.backend.history_pr_available(id) {
        controls.push(("Check PR", Action::CheckHistoryPr));
    }
    if let Some(task) = app.task(id)
        && let Some(record) = task.attempts.get(attempt)
    {
        if attempt > 0 {
            controls.push(("Prev attempt", Action::PreviousAttempt));
        }
        if attempt + 1 < task.attempts.len() {
            controls.push(("Next attempt", Action::NextAttempt));
        }
        let at = EvidenceAt {
            task: id,
            index: attempt,
            attempt: record.id.unwrap_or(attempt as i64),
            watermark,
        };
        let backend = &app.backend;
        let screen = &app.screen;
        if matches!(
            current,
            EvidenceSection::Output | EvidenceSection::Transcripts
        ) {
            let count = backend
                .page_count(screen, at, current, artifact)
                .unwrap_or_default();
            if page + 1 < count {
                controls.push(("Older", Action::EvidencePage(1)));
            }
            if page > 0 {
                controls.push(("Newer", Action::EvidencePage(-1)));
            }
        }
        if current == EvidenceSection::Output {
            if chunk > 0 {
                controls.push(("Chunk -", Action::EvidenceChunk(-1)));
            }
            if chunk + 1 < backend.chunk_count(at, page).unwrap_or_default() {
                controls.push(("Chunk +", Action::EvidenceChunk(1)));
            }
        }
        if current == EvidenceSection::Transcripts {
            if artifact > 0 {
                controls.push(("Check -", Action::EvidenceArtifact(-1)));
            }
            if artifact + 1 < backend.artifact_count(at.attempt).unwrap_or_default() {
                controls.push(("Check +", Action::EvidenceArtifact(1)));
            }
        }
        if matches!(
            current,
            EvidenceSection::Reviews | EvidenceSection::Failures
        ) {
            if step > 0 {
                controls.push(("Prev step", Action::EvidenceStep(-1)));
            }
            if step + 1
                < backend
                    .step_count(screen, at, current == EvidenceSection::Reviews)
                    .unwrap_or_default()
            {
                controls.push(("Next step", Action::EvidenceStep(1)));
            }
        }
    }
    if !dialog.fields.is_empty() {
        controls.push(("Find", Action::FindEvidence));
    }
    if dialog.scroll > 0 {
        controls.push(("Up", Action::Scroll(-8)));
    }
    if dialog.scroll < dialog.max_scroll {
        controls.push(("Down", Action::Scroll(8)));
    }
    controls.extend([("Close", Action::Cancel), ("Copy", Action::Copy)]);
    controls
}

fn position_dialog(dialog: &mut Dialog, text: &str, lines: &[String], height: usize, width: usize) {
    dialog.max_scroll = lines.len().saturating_sub(height);
    if let DialogKind::Inspect {
        match_sequence: Some(sequence),
        jump_to_match: true,
        ..
    } = &mut dialog.kind
    {
        let marker = format!("#{sequence} [");
        let excerpt = format!("Match in #{sequence}: ");
        let content = text
            .find("Match: ")
            .map(|start| start + "Match: ".len())
            .or_else(|| text.find(&excerpt).map(|start| start + excerpt.len()))
            .or_else(|| {
                text.find(&marker)
                    .and_then(|start| text[start..].find("] ").map(|end| start + end + 2))
            });
        let query = dialog
            .fields
            .first()
            .map(|field| field.value.trim())
            .unwrap_or("");
        let found = content.and_then(|start| {
            text[start..]
                .to_ascii_lowercase()
                .find(&query.to_ascii_lowercase())
                .map(|offset| start + offset)
        });
        let index = found
            .and_then(|at| {
                let mut marked = text.to_owned();
                marked.insert(at, '\u{0001}');
                wrapped(&marked, width)
                    .iter()
                    .position(|line| line.contains('\u{0001}'))
            })
            .or_else(|| lines.iter().position(|line| line.contains(&marker)));
        if let Some(index) = index {
            dialog.scroll = index.min(dialog.max_scroll);
        }
        if let DialogKind::Inspect { jump_to_match, .. } = &mut dialog.kind {
            *jump_to_match = false;
        }
    }
    dialog.scroll = dialog.scroll.min(dialog.max_scroll);
}

fn readiness_controls(app: &App) -> Vec<(&'static str, Action)> {
    let mut controls = vec![("c Checks", Action::ProjectChecks)];
    if app.current().is_none() {
        controls.push(("d Defaults", Action::ProjectModels));
    }
    for (label, action) in [
        ("m Models", Action::Models),
        ("v Approve", Action::Approve),
        ("n Reject", Action::Reject),
        ("p Pause", Action::Pause),
        (run_label(app), Action::Run),
    ] {
        if app.enabled(action) {
            controls.push((label, action));
        }
    }
    controls.extend([("u Refresh", Action::Readiness), ("Close", Action::Cancel)]);
    controls
}

fn draw_fields(
    frame: &mut Frame,
    app: &mut App,
    dialog: &mut Dialog,
    area: Rect,
    shown: Range<usize>,
    editor_height: usize,
) {
    let rejection_effect = match dialog.kind {
        DialogKind::RevisionDecision {
            approve: false,
            has_ready: true,
            remaining_draft: Some(revision),
            ..
        } => Cow::Owned(format!(
            " · Keeps the ready revision. Draft {revision} needs approval."
        )),
        DialogKind::RevisionDecision {
            approve: false,
            has_ready: true,
            ..
        } => Cow::Borrowed(" · Rejecting keeps the ready revision."),
        DialogKind::RevisionDecision {
            approve: false,
            has_ready: false,
            ..
        } => Cow::Borrowed(" · Rejecting cancels the task and moves it to History."),
        _ => Cow::Borrowed(""),
    };
    let mut y = area.y;
    for index in shown {
        let field = &mut dialog.fields[index];
        let focused = index == dialog.focus;
        let height = field_height(field, editor_height) - 1;
        let rect = Rect::new(area.x, y, area.width, height as u16 + 1);
        let style = Style::new()
            .fg(if focused { ACCENT } else { TEXT })
            .bg(if focused { Color::Rgb(35, 50, 64) } else { BG });
        let value = if field.editor.is_none() {
            vec![Line::styled(
                field_display(field, rect.width as usize, focused),
                style,
            )]
        } else {
            editor_lines(field, rect.width as usize, height, focused)
                .into_iter()
                .map(|line| Line::styled(line, style))
                .collect()
        };
        let mut label = field.label.clone();
        if label == crate::forms::CHECK {
            label.push_str(&format!(" · {}", field.criterion_lines().len()));
        }
        label.push_str(&rejection_effect);
        if let Some(editor) = &field.editor {
            if editor.offset > 0 {
                label.push_str(" ↑");
            }
            if editor.offset + height < editor.rows.len() {
                label.push_str(" ↓");
            }
        }
        let label = Line::styled(label, Style::new().fg(MUTED));
        frame.render_widget(
            Paragraph::new(std::iter::once(label).chain(value).collect::<Vec<_>>()),
            rect,
        );
        app.hits.push((rect, Action::Field(index)));
        app.selection
            .zone(Rect::new(rect.x, rect.y + 1, rect.width, height as u16));
        if let Some(editor) = &field.editor {
            for (offset, row) in (editor.offset..editor.rows.len()).take(height).enumerate() {
                let rect = Rect::new(rect.x, rect.y + 1 + offset as u16, rect.width, 1);
                app.hits.push((rect, Action::EditorRow(index, row)));
            }
        }
        y += rect.height;
    }
}

fn editor_lines(field: &mut Field, width: usize, height: usize, focused: bool) -> Vec<String> {
    let editor = field.editor.as_mut().expect("multiline field");
    editor.rows = wrap_rows(&field.value, width.saturating_sub(1));
    editor.height = height;
    let cursor_row = editor.row_at(field.cursor);
    if focused {
        editor.offset = editor
            .offset
            .clamp((cursor_row + 1).saturating_sub(height), cursor_row);
    }
    editor.offset = editor.offset.min(editor.rows.len().saturating_sub(height));
    editor
        .rows
        .iter()
        .enumerate()
        .skip(editor.offset)
        .take(height)
        .map(|(index, row)| {
            let mut text = row.text.clone();
            if focused && index == cursor_row {
                let byte = text
                    .char_indices()
                    .nth(field.cursor - row.start)
                    .map_or(text.len(), |(i, _)| i);
                text.insert(byte, '▏');
            }
            text
        })
        .collect()
}

fn field_display(field: &Field, width: usize, focused: bool) -> String {
    if !field.choices.is_empty() {
        return clip(
            &format!("< {} >   click / Space to change", field.value),
            width,
        );
    }
    if !focused {
        return clip(&field.value, width);
    }
    let before: String = field.value.chars().take(field.cursor).collect();
    let after: String = field.value.chars().skip(field.cursor).collect();
    let before = tail(&before, width.saturating_sub(1));
    clip(&format!("{before}▏{after}"), width)
}
