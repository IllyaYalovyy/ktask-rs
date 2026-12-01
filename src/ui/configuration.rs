use super::{ACCENT, BG, MUTED, PANEL, TEXT, WARN, buttons, panel, shortened, text::wrapped};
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

pub(super) fn draw(frame: &mut Frame, app: &mut App, toolbar: Rect, area: Rect) {
    let Some(rows) = app.backend.settings(&app.screen, app.configuration.scope) else {
        super::draw_information(frame, app, toolbar, area);
        return;
    };
    app.configuration.rows = rows;
    let scope = app.configuration.scope;
    let mut x = toolbar.x;
    for (index, label) in SCOPES.into_iter().enumerate() {
        let rect = Rect::new(x, toolbar.y, label.len() as u16 + 2, 1);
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
    let warning_count = browser
        .rows
        .iter()
        .filter(|row| row.warning.is_some())
        .count();
    let selected = browser.selected();
    let warning = selected
        .and_then(|row| row.warning.as_deref())
        .map(|warning| wrapped(&format!("Limit warning: {warning}"), inner.width.into()))
        .unwrap_or_default()
        .join("\n");
    let warning_rows = if warning.is_empty() {
        0
    } else {
        warning.lines().count() as u16
    };
    let has_note = selected.is_some_and(|row| row.note.is_some());
    let [list, detail, note, warning_area, summary] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(3),
        Constraint::Length(u16::from(has_note)),
        Constraint::Length(warning_rows),
        Constraint::Length(u16::from(warning_count > 0)),
    ])
    .areas(inner);
    if warning_rows > 0 {
        frame.render_widget(
            Paragraph::new(warning).style(Style::new().fg(WARN)),
            warning_area,
        );
        app.screen.selection.zone(warning_area);
    }
    if warning_count > 0 {
        frame.render_widget(
            Paragraph::new(format!(
                "Limit warnings: {warning_count} · Select a marked limit for details"
            ))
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
    if let Some(setting) = browser.selected() {
        frame.render_widget(
            Paragraph::new(format!("{}\n{}", setting.name, setting.value))
                .wrap(Wrap { trim: true })
                .style(Style::new().fg(TEXT)),
            detail,
        );
        app.screen.selection.zone(detail);
        if let Some(text) = setting.note {
            frame.render_widget(Paragraph::new(text).style(Style::new().fg(MUTED)), note);
        }
    }
}
