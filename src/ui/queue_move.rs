//! Preview a task's destination among all unfinished tasks before updating the queue.
use super::{
    ACCENT, MUTED, WARN, buttons, panel,
    text::{shortened, width},
};
use crate::{
    app::{Action, App},
    dialog::QueueMove,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::Line,
    widgets::{Clear, List, ListItem, Paragraph},
};

pub(super) fn draw(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    proposal: &mut QueueMove,
    error: &str,
) {
    let popup = Rect::new(area.x, area.y + 4, area.width, area.height - 6);
    frame.render_widget(Clear, popup);
    let block =
        panel(" Move pending task · execution order ").border_style(Style::new().fg(ACCENT));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let [context, list, hint, controls] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let label = |task: &(usize, String)| format!("#{} {}", task.0, task.1);
    let neighbor = |index: Option<usize>, edge: &str| {
        index
            .and_then(|index| proposal.tasks.get(index))
            .map_or_else(|| edge.to_owned(), label)
    };
    let room = usize::from(inner.width);
    let position = format!(
        " · position {} / {}",
        proposal.position + 1,
        proposal.tasks.len() + 1
    );
    let moving = shortened(
        &format!("Moving {}", label(&proposal.task)),
        room.saturating_sub(width(&position)),
    );
    let after = neighbor(proposal.position.checked_sub(1), "Start of Queue");
    let before = neighbor(Some(proposal.position), "End of Queue");
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(moving + &position, Style::new().fg(ACCENT).bold()),
            Line::raw(shortened(&format!("After:  {after}"), room)),
            Line::raw(shortened(&format!("Before: {before}"), room)),
        ]),
        context,
    );
    app.selection.zone(context);
    let entries = proposal
        .tasks
        .iter()
        .enumerate()
        .map(|(index, task)| {
            let name = if index < proposal.first {
                format!("#{} Running · {}", task.0, task.1)
            } else {
                label(task)
            };
            ListItem::new(shortened(&name, room.saturating_sub(2)))
        })
        .chain([ListItem::new("End of Queue")]);
    proposal.page = usize::from(list.height);
    proposal.list.select(Some(proposal.position));
    frame.render_stateful_widget(
        List::new(entries)
            .highlight_symbol("› ")
            .highlight_style(Style::new().bg(Color::Rgb(35, 67, 78)).bold()),
        list,
        &mut proposal.list,
    );
    for (line, position) in (proposal.list.offset()..=proposal.tasks.len())
        .take(proposal.page)
        .enumerate()
    {
        let row = Rect::new(list.x, list.y + line as u16, list.width, 1);
        if position >= proposal.first {
            app.hits.push((row, Action::MoveDestination(position)));
        }
        app.selection
            .zone(Rect::new(row.x + 2, row.y, row.width - 2, 1));
    }
    let (message, color) = if error.is_empty() {
        (
            "↑↓ or wheel moves the proposal · click a row to place before it",
            MUTED,
        )
    } else {
        (error, WARN)
    };
    frame.render_widget(
        Paragraph::new(shortened(message, room)).style(Style::new().fg(color)),
        hint,
    );
    buttons(
        frame,
        app,
        controls,
        &[
            ("Enter Apply move", Action::Submit),
            ("Esc Cancel", Action::Cancel),
            ("↑ Earlier", Action::Scroll(-1)),
            ("↓ Later", Action::Scroll(1)),
            ("Top", Action::MoveDestination(proposal.first)),
            ("End", Action::MoveDestination(proposal.tasks.len())),
        ],
        true,
    );
}
