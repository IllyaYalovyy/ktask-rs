//! Queue and History: a filtered list of tasks beside the selected task's details.
use super::{
    ACCENT, WARN, buttons, content, panel, status_color,
    text::{shortened, width},
};
use crate::{
    app::{Action, App, View},
    application::{discussion, situation::Situation},
    backend::Column,
    presentation::{Kind, Revision, Status, Task, executor_model, model_summary},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{List, ListItem, Paragraph, Wrap},
};

const QUEUE_SPLIT_MIN_WIDTH: u16 = 100;
const QUEUE_TITLE_MIN_WIDTH: usize = 44;
// Space for the toolbar's labels, brackets and gaps, including Details and Move.
const TOOLBAR_CONTROL_WIDTH: usize = 56;
const DISCUSSION_WIDTH: usize = 8;

const MODEL: &[Column] = &[Column {
    name: "Model",
    left: true,
}];

/// One task as a list row shows it.
pub(super) struct Entry<'a> {
    pub id: usize,
    status: &'a str,
    status_color: Color,
    remediated: bool,
    pub title: String,
    /// Cells right of the title, one per column.
    pub cells: Vec<String>,
    discussion: DiscussionCell,
}

/// A laid-out row with a styled status and optional marker, then the padded title and cells.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub prefix: String,
    marker: &'static str,
    gap: String,
    pub title: String,
    pub cells: String,
    new_messages: String,
}

#[derive(Default)]
struct DiscussionCell {
    total: String,
    new: String,
}

impl DiscussionCell {
    fn from_counts(counts: discussion::Counts) -> Self {
        if counts.total == 0 {
            return Self::default();
        }
        let mut cell = Self {
            total: counts.total.to_string(),
            new: if counts.new == 0 {
                String::new()
            } else {
                format!(" +{}", counts.new)
            },
        };
        // The Details pane has the exact counts when both numbers cannot fit here.
        if cell.width() > DISCUSSION_WIDTH {
            cell.total = "1k+".into();
        }
        if cell.width() > DISCUSSION_WIDTH {
            cell.new = " +1k+".into();
        }
        cell
    }

    fn width(&self) -> usize {
        self.total.len() + self.new.len()
    }
}

/// Rows for `entries` in `width` cells. IDs and statuses take at least "#123 Pending ";
/// columns align left or right as `columns` says.
pub(super) fn rows(entries: &[Entry<'_>], columns: &[Column], width: usize) -> Vec<Row> {
    let id_width = entries
        .iter()
        .map(|entry| entry.id.to_string().len())
        .max()
        .unwrap_or(0)
        .max(3);
    let status_width = entries
        .iter()
        .map(|entry| entry.status.len() + usize::from(entry.remediated))
        .max()
        .unwrap_or(0)
        .max(8);
    let cell_widths: Vec<usize> = (0..columns.len())
        .map(|index| {
            entries
                .iter()
                .map(|entry| self::width(&entry.cells[index]))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let discussion_width = entries
        .iter()
        .map(|entry| entry.discussion.width())
        .max()
        .unwrap_or(0);
    entries
        .iter()
        .map(|entry| {
            let status = entry.status;
            let prefix = format!("#{:<id_width$} {status}", entry.id);
            let marker = if entry.remediated { "!" } else { "" };
            let gap = " ".repeat(status_width + 1 - status.len() - marker.len());
            let mut cells: String = entry
                .cells
                .iter()
                .zip(columns.iter().zip(&cell_widths))
                .map(|(cell, (column, &cell_width))| {
                    let pad = " ".repeat(cell_width - self::width(cell));
                    if column.left {
                        format!(" {cell}{pad}")
                    } else {
                        format!(" {pad}{cell}")
                    }
                })
                .collect();
            let new_messages = entry.discussion.new.clone();
            if discussion_width > 0 {
                let pad = " ".repeat(1 + discussion_width - entry.discussion.width());
                cells.push_str(&pad);
                cells.push_str(&entry.discussion.total);
            }
            let title_width = width.saturating_sub(
                prefix.len() + marker.len() + gap.len() + self::width(&cells) + new_messages.len(),
            );
            let title = shortened(&entry.title, title_width);
            let title_pad = " ".repeat(title_width.saturating_sub(self::width(&title)));
            Row {
                prefix,
                marker,
                gap,
                title: title + &title_pad,
                cells,
                new_messages,
            }
        })
        .collect()
}

/// AI is the default kind; every other kind is tagged so the row shows it.
fn tagged(task: &Task, revision: &Revision) -> String {
    let mut title = match revision.kind {
        Kind::Ai => revision.title.clone(),
        kind => format!("[{}] {}", kind.label(), revision.title),
    };
    if revision.number > 1 && revision.state == crate::presentation::RevisionState::Draft {
        title = format!("Rev {} · {title}", revision.number);
    };
    if task.stop_after_completion {
        format!("[Stop after] {title}")
    } else {
        title
    }
}

fn queue_situation<'a>(app: &'a App, task: &Task) -> Option<&'a Situation> {
    if app.view != View::Queue || app.supervisor_alive.is_none() {
        return None;
    }
    if app.current().is_some_and(|current| current.id == task.id) {
        app.current_situation.as_ref()
    } else {
        (task.status() == Status::Pending).then_some(&Situation::Queued)
    }
}

fn row_status<'a>(app: &'a App, task: &Task) -> (&'a str, Color) {
    if let Some(situation @ Situation::SupervisorMissing) = queue_situation(app, task) {
        (situation.label(), WARN)
    } else {
        let status = task.status();
        (status.label(), status_color(status))
    }
}

fn details(app: &App, task: &Task) -> String {
    let revision = app.catalog_revision(task);
    let links = format!(
        "{}{}",
        task.origin
            .map_or(String::new(), |(source, attempt)| format!(
                "\nFollow-up from task #{source}, attempt #{attempt}"
            )),
        task.follow_ups
            .iter()
            .map(|(id, title)| format!("\nFollow-up #{id}: {title}"))
            .collect::<String>()
    );
    let truncated = task
        .attempts
        .last()
        .and_then(|attempt| attempt.truncated.as_ref())
        .map_or_else(String::new, |evidence| format!("\n{}", evidence.label()));
    let status = queue_situation(app, task).map_or_else(
        || {
            let outcome = (app.view == View::History)
                .then(|| {
                    app.backend
                        .stored_task(task.id)
                        .and_then(|stored| stored.history_outcome())
                })
                .flatten();
            outcome.unwrap_or_else(|| task.status().label()).to_owned()
        },
        |state| {
            if let Some(detail) = state.detail() {
                format!("{} · {detail}", state.label())
            } else {
                state.label().to_owned()
            }
        },
    );
    let marker = if task.stop_after_completion {
        "Stop after completion\n"
    } else {
        ""
    };
    // The question this task waits on, as Current asks it.
    let question = match &task.escalation {
        Some(question) if app.view == View::Queue => format!("\n\nAsks you: {question}"),
        _ => String::new(),
    };
    let discussion = if app.view == View::Queue && task.discussion.total > 0 {
        format!(
            "\n\nDiscussion: {} total · {} new",
            task.discussion.total, task.discussion.new
        )
    } else {
        String::new()
    };
    let summaries: String = app
        .summarized(task.id)
        .iter()
        .map(|(source, sentence, _)| format!("\n\n{source}: {sentence} (ops summary)"))
        .collect();
    format!(
        "{marker}{}\n#{} · {} · {}{}{question}{discussion}{summaries}\n\nGoal: {}\n\nCheck: {}\n\nAttempts: {} · {}{truncated}{}\n\n{}{}",
        revision.title,
        task.id,
        status,
        revision.kind.label(),
        task.closed_at_ms.map_or(String::new(), |at| format!(
            " · finished {}",
            crate::presentation::finished_label(Some(at), crate::application::now_ms())
        )),
        revision.goal,
        revision.check,
        task.attempts.len(),
        app.backend.task_cost(task),
        links,
        executor_model(&revision.settings),
        app.backend.attempt_lines(task),
    )
}

pub(super) fn draw(
    frame: &mut Frame,
    app: &mut App,
    toolbar: Rect,
    area: Rect,
    menu: Option<Rect>,
) {
    let visible = app.reconcile();
    let catalog = app.catalog();
    frame.render_widget(
        Paragraph::new(Line::styled(
            format!(
                " {} · {} shown / {} total · {}",
                app.view.label(),
                visible.len(),
                app.source().len(),
                if app.view == View::Queue {
                    app.planner_review.as_deref().unwrap_or("execution order")
                } else {
                    app.backend.history_scope()
                }
            ),
            Style::new().fg(ACCENT),
        )),
        toolbar,
    );
    let filter = format!(
        "f Filter: {}",
        ["All", "AI", "Human", "Docs"][catalog.filter]
    );
    let query = if catalog.query.is_empty() {
        "type to find"
    } else {
        &catalog.query
    };
    let search = format!(
        "/ Search: {}",
        shortened(
            query,
            usize::from(toolbar.width).saturating_sub(TOOLBAR_CONTROL_WIDTH)
        )
    );
    let mut controls = vec![
        (filter.as_str(), Action::Filter),
        (search.as_str(), Action::Search),
    ];
    if app.enabled(Action::Inspect) {
        controls.push(("Enter Details", Action::Inspect));
    }
    if app.enabled(Action::Workflow) {
        controls.push(("g Path", Action::Workflow));
    }
    if app.enabled(Action::Move) {
        controls.push(("m Move", Action::Move));
    }
    buttons(
        frame,
        app,
        Rect::new(toolbar.x, toolbar.y + 1, toolbar.width, 1),
        &controls,
        false,
    );
    let compact = match app.view {
        View::Queue => area.width < QUEUE_SPLIT_MIN_WIDTH,
        _ => area.width < 90,
    };
    let [mut list, mut detail] = if compact {
        [area, Rect::default()]
    } else {
        let list_share = if app.view == View::History { 65 } else { 70 };
        Layout::horizontal([
            Constraint::Percentage(list_share),
            Constraint::Percentage(100 - list_share),
        ])
        .areas(area)
    };
    if let Some(menu) = menu {
        let beside_menu = menu.x.saturating_sub(list.x);
        if app.view == View::Queue && !compact {
            list.width = beside_menu;
            detail = Rect::default();
        } else {
            list.width = list.width.min(beside_menu.saturating_sub(1));
            if menu.x < detail.right() {
                detail.height = detail.height.min(menu.y.saturating_sub(detail.y));
            }
        }
    }
    let position = visible
        .iter()
        .position(|&i| Some(app.source()[i].id) == app.catalog().selected);
    app.page_size = list.height.saturating_sub(2) as usize;
    app.list_rect = list;
    // Bound the model column. The discussion cell takes its space from the title.
    let row_width = usize::from(list.width.saturating_sub(4));
    let id_width = visible
        .iter()
        .map(|&i| app.source()[i].id)
        .max()
        .map_or(3, |id| id.to_string().len().max(3));
    let status_width = app
        .source()
        .iter()
        .map(|task| row_status(app, task).0.len())
        .max()
        .unwrap_or(0)
        .max(8);
    let model_width = row_width
        .saturating_sub(id_width + status_width + 3 + QUEUE_TITLE_MIN_WIDTH + 1)
        .min(row_width / 4);
    let columns = match app.view {
        // Keep the History title readable beside the popup at the minimum size.
        View::History if !compact || menu.is_none() => app.backend.history_columns(),
        View::Queue if !compact && model_width >= 12 => MODEL,
        _ => &[],
    };
    let headings = if compact && app.view == View::Queue {
        app.selected_task()
            .and_then(|task| {
                queue_situation(app, task).filter(|state| state.label() != task.status().label())
            })
            .map_or_else(String::new, |state| format!(" · {}", state.label()))
    } else if columns.is_empty() {
        String::new()
    } else {
        let names: Vec<_> = columns.iter().map(|column| column.name).collect();
        format!(" · {}", names.join(" "))
    };
    let title = format!(
        " {} · {} / {}{headings} ",
        app.view.label(),
        position.map_or(0, |n| n + 1),
        visible.len(),
    );
    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(if app.source().is_empty() {
                "No tasks here."
            } else {
                "No matching tasks.\nClear search/filter to return."
            })
            .block(panel(title)),
            list,
        );
    } else {
        let entries: Vec<_> = visible
            .iter()
            .map(|&i| &app.source()[i])
            .map(|task| {
                let (status, status_color) = row_status(app, task);
                let revision = app.catalog_revision(task);
                Entry {
                    id: task.id,
                    status,
                    status_color,
                    remediated: app.view == View::History
                        && app
                            .backend
                            .stored_task(task.id)
                            .is_some_and(|task| task.remediated),
                    title: tagged(task, revision),
                    discussion: if app.view == View::Queue {
                        DiscussionCell::from_counts(task.discussion)
                    } else {
                        DiscussionCell::default()
                    },
                    cells: match app.view {
                        _ if columns.is_empty() => Vec::new(),
                        View::History => app.backend.history_cells(task),
                        _ => vec![shortened(&model_summary(&revision.settings), model_width)],
                    },
                }
            })
            .collect();
        let items: Vec<_> = rows(&entries, columns, row_width)
            .into_iter()
            .zip(&entries)
            .map(|(row, entry)| {
                ListItem::new(Line::from(vec![
                    Span::styled(row.prefix, Style::new().fg(entry.status_color)),
                    Span::styled(row.marker, Style::new().fg(WARN)),
                    Span::raw(row.gap),
                    Span::raw(row.title),
                    Span::raw(row.cells),
                    Span::styled(row.new_messages, Style::new().fg(WARN)),
                ]))
            })
            .collect();
        app.catalog_mut().state.select(position);
        frame.render_stateful_widget(
            List::new(items)
                .block(panel(title).border_style(Style::new().fg(ACCENT)))
                .highlight_symbol("› ")
                .highlight_style(Style::new().bg(Color::Rgb(35, 67, 78)).bold()),
            list,
            &mut app.catalog_mut().state,
        );
        let offset = app.catalog().state.offset();
        for (row, &i) in visible.iter().skip(offset).take(app.page_size).enumerate() {
            let id = app.source()[i].id;
            app.hits.push((
                Rect::new(list.x + 1, list.y + 1 + row as u16, list.width - 2, 1),
                Action::Select(id),
            ));
            app.selection.zone(Rect::new(
                list.x + 3,
                list.y + 1 + row as u16,
                list.width.saturating_sub(4),
                1,
            ));
        }
    }
    if detail.height <= 2 {
        return;
    }
    let text = app
        .selected_task()
        .map_or("Nothing selected.".into(), |task| details(app, task));
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .block(panel(" Details ")),
        detail,
    );
    app.selection.zone(content(detail));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: usize, status: Status, title: &str, cells: &[&str]) -> Entry<'static> {
        Entry {
            id,
            status: status.label(),
            status_color: status_color(status),
            remediated: false,
            title: title.into(),
            cells: cells.iter().map(|cell| (*cell).into()).collect(),
            discussion: DiscussionCell::default(),
        }
    }

    const HISTORY: &[Column] = &[
        Column {
            name: "Finished",
            left: true,
        },
        Column {
            name: "Attempts",
            left: false,
        },
        Column {
            name: "Usage",
            left: false,
        },
    ];

    #[test]
    fn columns_align_to_their_widest_cell_left_or_right() {
        let rows = rows(
            &[
                entry(7, Status::Done, "Short", &["Oct 26 23:32", "1", "$0.08"]),
                entry(
                    120,
                    Status::Cancelled,
                    "Longer title",
                    &["-", "12", "$12.34"],
                ),
            ],
            HISTORY,
            60,
        );
        assert_eq!(rows[0].prefix, "#7   Done");
        assert_eq!(rows[0].gap, "      ");
        assert_eq!(rows[1].prefix, "#120 Cancelled");
        assert_eq!(rows[1].gap, " ");
        assert_eq!(rows[0].cells, " Oct 26 23:32  1  $0.08");
        assert_eq!(rows[1].cells, " -            12 $12.34");
        for row in &rows {
            assert_eq!(
                width(&row.prefix)
                    + width(row.marker)
                    + row.gap.len()
                    + width(&row.title)
                    + width(&row.cells),
                60
            );
        }
    }

    #[test]
    fn prefixes_keep_a_minimum_width_and_titles_shorten_to_fit() {
        let rows = rows(
            &[entry(
                1,
                Status::Pending,
                "A title far too long for the row",
                &[],
            )],
            &[],
            24,
        );
        assert_eq!(rows[0].prefix, "#1   Pending");
        assert_eq!(rows[0].gap, "  ");
        assert_eq!(rows[0].title, "A title f…");
        assert_eq!(rows[0].cells, "");
    }

    #[test]
    fn a_row_narrower_than_its_cells_drops_the_title_not_the_cells() {
        let rows = rows(
            &[entry(3, Status::Running, "Title", &["codex/gpt high"])],
            MODEL,
            10,
        );
        assert_eq!(rows[0].title, "");
        assert_eq!(rows[0].cells, " codex/gpt high");
    }

    #[test]
    fn discussion_cell_with_large_counts_stays_within_eight_characters() {
        let cell = DiscussionCell::from_counts(discussion::Counts {
            total: i64::MAX,
            new: 1000,
        });
        assert_eq!(cell.width(), DISCUSSION_WIDTH);
        assert_eq!(cell.total + &cell.new, "1k+ +1k+");
    }
}
