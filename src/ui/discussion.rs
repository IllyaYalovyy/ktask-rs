//! Full-screen topic list, selected conversation, and inline message editor.
use super::{
    ACCENT, MUTED, PANEL, TEXT, WARN, buttons,
    dialog::draw_fields,
    panel,
    text::{shortened, wrapped},
};
use crate::{
    app::{Action, App},
    application::{discussion::Topic, now_ms},
    clock::format_local,
    discussion_ui::{Workspace, heading, visible},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::Paragraph,
};

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let mut dialog = app.dialog.take().expect("open discussion");
    let state = dialog.discussion.as_mut().expect("discussion workspace");
    let [header, content, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(dialog.title.as_str()).style(Style::new().fg(ACCENT).bold()),
        header,
    );
    if state.expanded_brief {
        full_brief(frame, app, content, footer, state);
    } else {
        let summary = wrapped(
            dialog.pinned.trim_end(),
            area.width.saturating_sub(2).into(),
        );
        let summary_height = summary.len().min(usize::from(area.height / 5));
        let error = wrapped(&dialog.error, area.width as usize);
        let error_height = if dialog.error.is_empty() {
            0
        } else {
            error.len().min(3) as u16
        };
        let [brief, main, status] = Layout::vertical([
            Constraint::Length(summary_height as u16 + 2),
            Constraint::Min(1),
            Constraint::Length(error_height),
        ])
        .areas(content);
        let block = panel(" Executive summary ");
        let inner = block.inner(brief);
        frame.render_widget(block, brief);
        frame.render_widget(
            Paragraph::new(
                summary
                    .into_iter()
                    .take(summary_height)
                    .map(Line::raw)
                    .collect::<Vec<_>>(),
            ),
            inner,
        );
        app.selection.zone(inner);
        let [sidebar, thread] = Layout::horizontal([
            Constraint::Length((area.width / 3).clamp(27, 48)),
            Constraint::Min(1),
        ])
        .areas(main);
        let now = now_ms();
        topics(frame, app, sidebar, state, now);
        let new_topic = state.selected.is_none();
        let editor_height = if area.height < 26 { 2 } else { 3 };
        let field_rows = editor_height + 1 + if new_topic { 2 } else { 0 };
        let [conversation, composer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(field_rows as u16 + 2),
        ])
        .areas(thread);
        let title = state.current().map_or_else(
            || "New topic".into(),
            |topic| visible(&topic.title).replace('\n', " "),
        );
        let title = format!(
            " {} ",
            shortened(&title, conversation.width.saturating_sub(4).into())
        );
        let mut block = panel(title.clone());
        let inner = block.inner(conversation);
        state.page_rows = i32::from(inner.height.max(1));
        if let Some(topic) = state.topics.iter().find(|t| Some(t.id) == state.selected) {
            state.rendered.prepare(topic, inner.width, now);
            let lines = &state.rendered.rows;
            dialog.max_scroll = lines.len().saturating_sub(inner.height.into());
            dialog.scroll = dialog.scroll.min(dialog.max_scroll);
            if let Some(byline) = state.rendered.continued_byline(dialog.scroll) {
                block = panel(format!(" {} ", shortened(byline, inner.width.into())))
                    .title_bottom(title);
            }
            frame.render_widget(block, conversation);
            frame.render_widget(
                Paragraph::new(
                    lines
                        .iter()
                        .skip(dialog.scroll)
                        .take(inner.height.into())
                        .cloned()
                        .collect::<Vec<_>>(),
                ),
                inner,
            );
        } else {
            frame.render_widget(block, conversation);
            frame.render_widget(
                Paragraph::new("Start a discussion with a title and a message."),
                inner,
            );
        }
        app.selection.zone(inner);
        let block = panel(if new_topic {
            " New topic message "
        } else {
            " Your reply "
        });
        let inner = block.inner(composer);
        frame.render_widget(block, composer);
        let count = dialog.fields.len();
        draw_fields(frame, app, &mut dialog, inner, 0..count, editor_height);
        frame.render_widget(
            Paragraph::new(error.into_iter().map(Line::raw).collect::<Vec<_>>())
                .style(Style::new().fg(WARN)),
            status,
        );
        buttons(
            frame,
            app,
            footer,
            &[
                ("Send", Action::Submit),
                ("New topic", Action::DiscussionTopic(None)),
                ("Full brief", Action::DiscussionBrief),
                ("Close", Action::Cancel),
                ("Copy", Action::Copy),
            ],
            true,
        );
        let hint = if header.width >= 100 {
            "Alt-↑↓ topics · Ctrl-N new · Ctrl-B brief · PgUp/Dn scroll · Ctrl-S send"
        } else {
            "Alt-↑↓ topics · ^N new · ^B brief · ^S send"
        };
        frame.render_widget(
            Paragraph::new(hint)
                .right_aligned()
                .style(Style::new().fg(MUTED)),
            Rect::new(
                header.x + dialog.title.len() as u16 + 1,
                header.y,
                header.width.saturating_sub(dialog.title.len() as u16 + 1),
                1,
            ),
        );
    }
    app.dialog = Some(dialog);
}

fn full_brief(
    frame: &mut Frame,
    app: &mut App,
    content: Rect,
    footer: Rect,
    state: &mut Workspace,
) {
    let block = panel(" Executive summary · as sent to agents ");
    let inner = block.inner(content);
    frame.render_widget(block, content);
    state.page_rows = i32::from(inner.height.max(1));
    let lines = wrapped(state.agent_brief.trim(), inner.width.into());
    state.max_brief_scroll = lines.len().saturating_sub(inner.height.into());
    state.brief_scroll = state.brief_scroll.min(state.max_brief_scroll);
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(state.brief_scroll)
                .take(inner.height.into())
                .map(Line::raw)
                .collect::<Vec<_>>(),
        ),
        inner,
    );
    app.selection.zone(inner);
    buttons(
        frame,
        app,
        footer,
        &[
            ("Back", Action::DiscussionBrief),
            ("Up", Action::Scroll(-state.page_rows)),
            ("Down", Action::Scroll(state.page_rows)),
            ("Copy", Action::Copy),
        ],
        true,
    );
}

fn topics(frame: &mut Frame, app: &mut App, area: Rect, state: &mut Workspace, now: i64) {
    let block = panel(format!(" Topics ({}) ", state.topics.len()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.list_rect = inner;
    if state.topics.is_empty() {
        frame.render_widget(Paragraph::new("No topics yet."), inner);
        return;
    }
    let capacity = (usize::from(inner.height) / 3).max(1);
    if let Some(index) = state
        .topics
        .iter()
        .position(|t| Some(t.id) == state.selected)
    {
        state.topic_offset = state
            .topic_offset
            .clamp((index + 1).saturating_sub(capacity), index);
    }
    for (row, topic) in state
        .topics
        .iter()
        .skip(state.topic_offset)
        .take(capacity)
        .enumerate()
    {
        let selected = Some(topic.id) == state.selected;
        let (marker, color) = if selected {
            ("› ", ACCENT)
        } else if topic.unread {
            ("● ", WARN)
        } else {
            ("  ", TEXT)
        };
        let title = shortened(
            &visible(&topic.title).replace('\n', " "),
            inner.width.saturating_sub(2).into(),
        );
        let mut lines = vec![Line::styled(
            format!("{marker}{title}"),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        )];
        for (label, message) in [
            ("Created", topic.messages.first()),
            ("Latest ", topic.messages.last()),
        ] {
            if let Some(message) = message {
                lines.push(Line::styled(
                    format!("{label} {}", format_local(message.created_at_ms, now)),
                    Style::new().fg(MUTED),
                ));
            }
        }
        let rect = Rect::new(inner.x, inner.y + row as u16 * 3, inner.width, 3);
        frame.render_widget(
            Paragraph::new(lines).style(if selected {
                Style::new().bg(PANEL)
            } else {
                Style::new()
            }),
            rect,
        );
        app.hits
            .push((rect, Action::DiscussionTopic(Some(topic.id))));
    }
}

/// Messages are append-only. Reuse the wrapped conversation while typing or scrolling.
#[derive(Default)]
pub(crate) struct DiscussionThread {
    key: Option<(i64, Option<i64>, u16, i32)>,
    rows: Vec<Line<'static>>,
    authors: Vec<(std::ops::Range<usize>, String)>,
}

impl DiscussionThread {
    fn prepare(&mut self, topic: &Topic, width: u16, now: i64) {
        let key = (
            topic.id,
            topic.messages.last().map(|m| m.id),
            width,
            crate::clock::local_date(now).0,
        );
        if self.key == Some(key) {
            return;
        }
        self.key = Some(key);
        self.rows.clear();
        self.authors.clear();
        for (index, message) in topic.messages.iter().enumerate() {
            if index > 0 {
                self.rows.push(Line::raw(""));
            }
            let color = if message.role == "owner" {
                ACCENT
            } else {
                WARN
            };
            let first = self.rows.len();
            let label = format!(
                "{} {}",
                if index == 0 { "◆" } else { "↳" },
                heading(message, now)
            );
            self.rows.extend(
                wrapped(&label, width.into())
                    .into_iter()
                    .map(|line| Line::styled(line, Style::new().fg(color).bold())),
            );
            self.rows.extend(
                wrapped(&visible(&message.body), width.into())
                    .into_iter()
                    .map(Line::raw),
            );
            self.authors.push((
                first + 1..self.rows.len(),
                format!("#{} · {}", message.id, visible(&message.byline())),
            ));
        }
    }
    /// The author of the first visible line when its own heading has scrolled away.
    fn continued_byline(&self, top: usize) -> Option<&str> {
        let index = self.authors.partition_point(|(range, _)| range.end <= top);
        self.authors
            .get(index)
            .and_then(|(range, byline)| range.contains(&top).then_some(byline.as_str()))
    }
}
