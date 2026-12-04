use super::{
    ACCENT, BG, MUTED, PANEL, TEXT, WARN, buttons, content, panel, shortened,
    text::{clip, wrapped},
};
use crate::{
    app::{Action, App},
    config_browser::SCOPES,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    widgets::{List, ListItem, Paragraph, Wrap},
};

fn visible_text(mut lines: Vec<String>, rows: u16, width: usize) -> String {
    if lines.len() > usize::from(rows) {
        lines.truncate(rows.into());
        if let Some(last) = lines.last_mut() {
            *last = format!("{}…", clip(last, width.saturating_sub(1)));
        }
    }
    lines.join("\n")
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, toolbar: Rect, area: Rect) {
    let [scopes, about] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(9)]).areas(Rect {
            height: 1,
            ..toolbar
        });
    buttons(frame, app, about, &[("h About", Action::About)], false);
    let Some(settings) = app.backend.settings(&app.screen, app.configuration.scope) else {
        frame.render_widget(
            Paragraph::new(app.backend.demo_configuration(&app.screen))
                .wrap(Wrap { trim: false })
                .block(panel(" Config ")),
            area,
        );
        app.selection.zone(content(area));
        return;
    };
    app.configuration.rows = settings.rows;
    let scope = app.configuration.scope;
    let mut x = scopes.x;
    for (index, label) in SCOPES.into_iter().enumerate() {
        let rect = Rect::new(x, scopes.y, label.len() as u16 + 2, 1);
        let style = if index == scope {
            Style::new().fg(BG).bg(ACCENT).bold()
        } else {
            Style::new().fg(ACCENT).bg(PANEL)
        };
        frame.render_widget(Paragraph::new(format!(" {label} ")).style(style), rect);
        app.hits.push((rect, Action::ConfigScope(index)));
        x = rect.right() + 1;
    }

    let [hint, open] = Layout::horizontal([Constraint::Min(0), Constraint::Length(12)])
        .areas(Rect::new(toolbar.x, toolbar.y + 1, toolbar.width, 1));
    let guidance = if app.enabled(Action::Run) {
        "Dependency setup required · r Recheck"
    } else {
        "← → Scope · ↑ ↓ Setting · PgUp/PgDn"
    };
    frame.render_widget(Paragraph::new(guidance).style(Style::new().fg(MUTED)), hint);
    buttons(
        frame,
        app,
        open,
        &[("Enter Edit", Action::ConfigOpen)],
        false,
    );

    let block = panel(format!(" Config · {} ", SCOPES[scope]));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let browser = &mut app.screen.configuration;
    if browser.list().selected().is_none() {
        browser.select(0);
    }
    let warning_count = settings.warning_count;
    let selected = browser.selected();
    let width = usize::from(inner.width);
    let detail_text = selected
        .map(|row| {
            wrapped(
                &format!(
                    "{}\n{}",
                    row.name,
                    row.detail.as_deref().unwrap_or(&row.value)
                ),
                width,
            )
        })
        .unwrap_or_default();
    let note_text = selected
        .and_then(|row| row.note)
        .map(|note| wrapped(note, width))
        .unwrap_or_default();
    let warning = selected
        .and_then(|row| row.warning.as_deref())
        .map(|warning| wrapped(&format!("Limit warning: {warning}"), width))
        .unwrap_or_default();
    let summary_rows = u16::from(warning_count > 0);
    let mut available = inner.height.saturating_sub(4 + summary_rows);
    let warning_rows = available.min(warning.len() as u16);
    available -= warning_rows;
    let note_rows = available.min(note_text.len() as u16);
    available -= note_rows;
    let detail_rows = if selected.is_some() {
        usize::from(available).min(detail_text.len().max(3)) as u16
    } else {
        0
    };
    let [list, detail, note, warning_area, summary] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(detail_rows),
        Constraint::Length(note_rows),
        Constraint::Length(warning_rows),
        Constraint::Length(summary_rows),
    ])
    .areas(inner);
    if warning_rows > 0 {
        frame.render_widget(
            Paragraph::new(visible_text(warning, warning_rows, width)).style(Style::new().fg(WARN)),
            warning_area,
        );
        app.screen.selection.zone(warning_area);
    }
    if warning_count > 0 {
        let guidance = if scope == 0 {
            "Select a marked limit for details"
        } else {
            "see This project"
        };
        frame.render_widget(
            Paragraph::new(format!("Limit warnings: {warning_count} · {guidance}"))
                .style(Style::new().fg(WARN)),
            summary,
        );
    }
    browser.page = list.height.into();
    let items: Vec<_> = browser
        .rows
        .iter()
        .map(|row| {
            let marker = if row.warning.is_some() { "! " } else { "" };
            let line = format!("{}: {marker}{}", row.name, row.value);
            let item = ListItem::new(shortened(&line, usize::from(list.width.saturating_sub(2))));
            if row.warning.is_some() {
                item.style(Style::new().fg(WARN))
            } else {
                item
            }
        })
        .collect();
    frame.render_stateful_widget(
        List::new(items)
            .style(Style::new().fg(TEXT).bg(PANEL))
            .highlight_spacing(ratatui::widgets::HighlightSpacing::Always)
            .highlight_symbol("› ")
            .highlight_style(Style::new().fg(BG).bg(ACCENT).bold()),
        list,
        browser.list(),
    );

    let offset = browser.list().offset();
    for (row, index) in (offset..(offset + browser.page).min(browser.rows.len())).enumerate() {
        app.screen.hits.push((
            Rect::new(list.x, list.y + row as u16, list.width, 1),
            Action::ConfigSelect(index),
        ));
    }
    app.screen.list_rect = list;
    if detail_rows > 0 {
        frame.render_widget(
            Paragraph::new(visible_text(detail_text, detail_rows, width))
                .style(Style::new().fg(TEXT)),
            detail,
        );
        app.screen.selection.zone(detail);
    }
    if note_rows > 0 {
        frame.render_widget(
            Paragraph::new(visible_text(note_text, note_rows, width)).style(Style::new().fg(MUTED)),
            note,
        );
    }
}
