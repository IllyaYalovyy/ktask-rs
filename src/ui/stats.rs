//! Stats: where time and money go, one page at a time beside the selected row's figures.
use super::{
    ACCENT, BAD, BG, MUTED, content, panel,
    text::{shortened, width},
};
use crate::{
    app::{Action, App},
    application::stats::Page,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{List, ListItem, Paragraph, Wrap},
};

const SCOPES: [(&str, bool); 2] = [("This project", false), ("All projects", true)];

/// A label drawn as a button: reversed when it is the choice, and clickable.
fn choice(
    app: &mut App,
    x: &mut u16,
    y: u16,
    label: &str,
    chosen: bool,
    action: Action,
) -> [Span<'static>; 2] {
    let rect = Rect::new(*x, y, width(label) as u16, 1);
    // One space joins the labels; the choice is shown by colour alone, as the tabs are.
    *x = rect.right() + 1;
    app.hits.push((rect, action));
    let style = if chosen {
        Style::new().fg(BG).bg(ACCENT).bold()
    } else {
        Style::new().fg(MUTED)
    };
    [Span::styled(label.to_owned(), style), Span::raw(" ")]
}

pub(super) fn draw(frame: &mut Frame, app: &mut App, toolbar: Rect, area: Rect) {
    let mut x = toolbar.x;
    let mut scope = vec![Span::styled(" Scope: ", Style::new().fg(ACCENT))];
    x += 8;
    let all = app.stats.all;
    for (label, is_all) in SCOPES {
        scope.extend(choice(
            app,
            &mut x,
            toolbar.y,
            label,
            all == is_all,
            Action::StatsScope(is_all),
        ));
    }
    let read = match (&app.stats.report, &app.stats.error) {
        (_, Some(error)) => Span::styled(format!(" Read failed: {error}"), Style::new().fg(BAD)),
        (Some(report), None) => Span::styled(
            format!(
                " {} · {} delivered",
                shortened(&report.scope, 24),
                report.summary.delivered
            ),
            Style::new().fg(MUTED),
        ),
        (None, None) => Span::styled(" Reading…", Style::new().fg(MUTED)),
    };
    scope.push(read);
    let mut x = toolbar.x + 1;
    let mut pages = vec![Span::raw(" ")];
    for (index, page) in Page::ALL.into_iter().enumerate() {
        pages.extend(choice(
            app,
            &mut x,
            toolbar.y + 1,
            page.label(),
            index == app.stats.page,
            Action::StatsPage(index),
        ));
    }
    // One space joins the labels: the label's own padding is the gap.
    frame.render_widget(
        Paragraph::new(vec![Line::from(scope), Line::from(pages)]),
        toolbar,
    );

    let [list, detail] =
        Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(area);
    app.page_size = list.height.saturating_sub(2) as usize;
    app.list_rect = list;
    let entries = app.stats.entries();
    let page = app.stats.page;
    let selected = app.stats.selected().min(entries.len().saturating_sub(1));
    let row_width = list.width.saturating_sub(4) as usize;
    let widest = |text: fn(&crate::application::stats::Entry) -> &str| {
        entries
            .iter()
            .map(|entry| width(text(entry)))
            .max()
            .unwrap_or(0)
    };
    // The summary keeps its width; the title takes the rest, so a long key shows most of itself.
    let summary_width = widest(|entry| &entry.summary).min(row_width / 2);
    let title_width = widest(|entry| &entry.title).min(row_width.saturating_sub(summary_width + 1));
    let items: Vec<_> = entries
        .iter()
        .map(|entry| {
            let title = shortened(&entry.title, title_width);
            let pad = " ".repeat(title_width.saturating_sub(width(&title)) + 1);
            let room = row_width.saturating_sub(title_width + 1);
            ListItem::new(Line::from(vec![
                Span::raw(format!("{title}{pad}")),
                Span::styled(shortened(&entry.summary, room), Style::new().fg(MUTED)),
            ]))
        })
        .collect();
    let title = format!(
        " {} · {} / {}{} ",
        Page::ALL[page].label(),
        selected + usize::from(!entries.is_empty()),
        entries.len(),
        if matches!(Page::ALL[page], Page::By(_)) {
            " · $/task"
        } else {
            ""
        }
    );
    let state = &mut app.stats.lists[page];
    state.select((!entries.is_empty()).then_some(selected));
    frame.render_stateful_widget(
        List::new(items)
            .block(panel(title).border_style(Style::new().fg(ACCENT)))
            .highlight_symbol("› ")
            .highlight_style(Style::new().bg(Color::Rgb(35, 67, 78)).bold()),
        list,
        state,
    );
    let offset = state.offset();
    for line in 0..entries.len().saturating_sub(offset).min(app.page_size) {
        let y = list.y + 1 + line as u16;
        app.hits.push((
            Rect::new(list.x + 1, y, list.width.saturating_sub(2), 1),
            Action::StatsRow(offset + line),
        ));
        app.selection
            .zone(Rect::new(list.x + 3, y, list.width.saturating_sub(4), 1));
    }
    let text = entries.get(selected).map_or_else(
        || {
            if app.stats.report.is_none() {
                "Nothing read yet · r reads the records.".to_owned()
            } else {
                "Nothing recorded for this page.".to_owned()
            }
        },
        |entry| entry.detail.join("\n"),
    );
    // The list cuts a long title; the panel names the whole of it.
    let heading = entries.get(selected).map_or_else(
        || " Figures ".to_owned(),
        |entry| {
            format!(
                " {} ",
                shortened(entry.title.trim(), detail.width.saturating_sub(4) as usize)
            )
        },
    );
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .block(panel(heading)),
        detail,
    );
    app.selection.zone(content(detail));
}
