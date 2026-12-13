//! Frame chrome: header, tabs, run status, toolbar, buttons and footer around each screen.
pub(crate) mod actions;
mod catalog;
mod configuration;
pub(crate) mod current;
mod dialog;
mod discussion;
mod projects;
mod queue_move;
mod stats;
mod text;
pub(crate) mod workflow;

pub(crate) use discussion::DiscussionThread;
pub(crate) use text::OutputCache;

use crate::{
    app::{Action, App, View},
    application::situation::Situation,
    presentation::{Kind, Status, Task},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect, Size},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};
use text::{shortened, tail};

const BG: Color = Color::Rgb(16, 21, 30);
const PANEL: Color = Color::Rgb(22, 30, 42);
const TEXT: Color = Color::Rgb(222, 230, 241);
const MUTED: Color = Color::Rgb(144, 160, 180);
const ACCENT: Color = Color::Rgb(94, 218, 210);
const WARN: Color = Color::Rgb(255, 199, 105);
const OK: Color = Color::Rgb(126, 211, 141);
const BAD: Color = Color::Rgb(255, 128, 128);

fn status_color(status: Status) -> Color {
    match status {
        Status::Running => ACCENT,
        Status::Done => OK,
        Status::Failed | Status::Cancelled => BAD,
        Status::NeedsApproval | Status::Paused => WARN,
        Status::Pending | Status::Superseded => MUTED,
    }
}

pub fn fits(size: Size) -> bool {
    size.width >= 70 && size.height >= 22
}

pub(crate) fn loading_quit(area: Rect) -> Rect {
    Rect::new(
        area.x,
        area.bottom().saturating_sub(1),
        area.width.min(8),
        area.height.min(1),
    )
}

pub(crate) fn draw_loading(
    frame: &mut Frame,
    instance: crate::instance::Instance,
    step: &str,
    waiting: bool,
) {
    let area = frame.area();
    frame.render_widget(Block::new().style(Style::new().bg(BG).fg(TEXT)), area);
    let mut lines = vec![
        Line::styled(
            format!(" {}", crate::PRODUCT),
            Style::new().fg(ACCENT).bold(),
        ),
        Line::raw(format!(" {step}…")),
    ];
    if waiting {
        lines.push(Line::styled(
            format!(" {}…", crate::startup::WAITING),
            Style::new().fg(MUTED),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
    let quit = loading_quit(area);
    frame.render_widget(
        Paragraph::new("[q Quit]").style(Style::new().fg(ACCENT)),
        quit,
    );
    let version = instance.version();
    if area.width as usize >= version.len() + quit.width as usize {
        frame.render_widget(
            Paragraph::new(version).style(Style::new().fg(MUTED)),
            Rect::new(
                area.right() - version.len() as u16,
                quit.y,
                version.len() as u16,
                quit.height,
            ),
        );
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    app.selection.begin_frame();
    app.hits.clear();
    app.list_rect = Rect::default();
    app.log_rect = Rect::default();
    frame.render_widget(Block::new().style(Style::new().bg(BG).fg(TEXT)), area);
    if !fits(area.as_size()) {
        app.screen.action_menu = None;
        app.screen.action_bar = Rect::default();
        frame.render_widget(
            Paragraph::new("Please resize to at least 70 x 22.\nq or Ctrl-C: quit"),
            area,
        );
        return;
    }
    if app.dialog.as_ref().is_some_and(|d| d.discussion.is_some()) {
        discussion::draw(frame, app, area);
        app.selection.finish_frame(frame.buffer_mut());
        return;
    }
    let notice_width = usize::from(area.width);
    let (notice, notice_height) = if app.wrap_notice {
        let mut lines = text::wrapped(&app.notice, notice_width);
        let limit = usize::from(area.height / 3);
        if lines.len() > limit {
            lines.truncate(limit);
            lines[limit - 1] = shortened(&format!("{} …", lines[limit - 1]), notice_width);
        }
        let height = lines.len() as u16;
        (
            Paragraph::new(lines.into_iter().map(Line::raw).collect::<Vec<_>>()),
            height,
        )
    } else {
        (Paragraph::new(shortened(&app.notice, notice_width)), 1)
    };
    let [header, tabs, toolbar, body, actions, notice_area, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(if app.view == View::Current { 0 } else { 2 }),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(notice_height),
        Constraint::Length(1),
    ])
    .areas(area);
    if app.action_bar.width != actions.width {
        app.screen.action_menu = None;
    }
    let menu_bounds = if area.width >= 100 && area.height >= 30 {
        header.union(body)
    } else {
        body
    };
    let menu_area = app
        .screen
        .action_menu
        .as_mut()
        .map(|menu| menu.layout(menu_bounds));
    draw_header(frame, app, header, tabs);
    match app.view {
        View::Current => {
            let details_on_bar = actions::draw_bar(frame, app, actions);
            current::draw(frame, app, body, details_on_bar);
        }
        View::Queue | View::History => catalog::draw(frame, app, toolbar, body, menu_area),
        View::Config => {
            let mut settings = body;
            if let Some(menu) = menu_area {
                settings.width = menu.x - body.x;
            }
            configuration::draw(frame, app, toolbar, settings);
        }
        View::Projects => projects::draw(frame, app, toolbar, body),
        View::Stats => stats::draw(frame, app, toolbar, body),
    }
    if app.view != View::Current {
        actions::draw_bar(frame, app, actions);
    }
    frame.render_widget(notice, notice_area);
    let version = app.instance.version();
    frame.render_widget(
        Paragraph::new(Line::styled(
            format!(
                "{:<width$}{version}",
                "F2 select · F6 copy · F7 mouse",
                width = (footer.width as usize).saturating_sub(version.len())
            ),
            Style::new().fg(MUTED),
        )),
        footer,
    );
    if app.view == View::Current && app.selection.text().is_some() {
        let copy = Rect::new(footer.x + 12, footer.y, 7, 1);
        app.hits.push((copy, Action::Copy));
    }
    if app.action_menu.is_some() {
        app.selection.finish_frame(frame.buffer_mut());
        actions::draw_menu(frame, app);
        return;
    }
    if app.search_before.is_some() {
        draw_search(frame, app, toolbar, actions);
    }
    if app.dialog.is_some() {
        dialog::draw(frame, app, area);
    }
    app.selection.finish_frame(frame.buffer_mut());
}

/// `asking`: a task has an open question, which an idle queue shows before its own state.
fn run_glyph(situation: Option<&Situation>, task: &Task, asking: bool) -> (&'static str, Color) {
    match situation {
        Some(Situation::Starting | Situation::Executing) => ("▶", ACCENT),
        Some(Situation::Provider(_)) => ("◷", ACCENT),
        _ if asking && task.status() != Status::Running => ("!", WARN),
        Some(Situation::Paused | Situation::SupervisorMissing) => ("‖", WARN),
        Some(
            Situation::Question | Situation::Approval | Situation::Setup(_) | Situation::Human,
        ) => ("!", WARN),
        Some(Situation::Capacity) if task.status() == Status::Pending => ("!", WARN),
        _ => match task.status() {
            Status::Running if task.waiting_for_limit() => ("◷", ACCENT),
            Status::Running => ("▶", ACCENT),
            Status::Paused => ("‖", WARN),
            Status::NeedsApproval => ("!", WARN),
            Status::Failed => ("✗", BAD),
            Status::Pending if task.definition().kind == Kind::Human => ("!", WARN),
            _ => ("○", MUTED),
        },
    }
}

fn draw_header(frame: &mut Frame, app: &mut App, identity: Rect, navigation: Rect) {
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(
            app.project_name.replace(['\r', '\n', '\t'], " "),
            Style::new().fg(ACCENT).bold(),
        ),
        Span::raw(" : "),
    ];
    let title = match app.current() {
        Some(task) => {
            let situation = if app.terminal_startup.is_some() {
                Some(&Situation::Starting)
            } else {
                app.current_situation.as_ref()
            };
            let (glyph, color) = run_glyph(situation, task, app.asking().is_some());
            spans.push(Span::styled(glyph, Style::new().fg(color).bold()));
            spans.push(Span::raw(format!(" #{} ", task.id)));
            task.definition().title.replace(['\r', '\n', '\t'], " ")
        }
        None => "No current task".into(),
    };
    let fixed: usize = spans.iter().skip(2).map(Span::width).sum::<usize>() + 1;
    let available = usize::from(identity.width).saturating_sub(fixed);
    // A long project name still leaves room for a recognizable start to the task title.
    let name_width = available.saturating_sub(text::width(&title).min(24));
    spans[1].content = shortened(&spans[1].content, name_width).into();
    spans.push(Span::raw(shortened(
        &title,
        available.saturating_sub(spans[1].width()),
    )));
    frame.render_widget(Paragraph::new(Line::from(spans)), identity);

    let labels = View::ALL.map(|view| format!(" {} {} ", view.digit(), view.label()));
    let right_width = (labels[3].len() + labels[4].len()) as u16;
    let mut x = navigation.x;
    for (view, label) in View::ALL.into_iter().zip(labels) {
        if view == View::Config {
            x = navigation.right() - right_width;
        }
        let rect = Rect::new(x, navigation.y, label.len() as u16, 1);
        let style = if view == app.view {
            Style::new().fg(BG).bg(ACCENT).bold()
        } else {
            Style::new().fg(MUTED)
        };
        frame.render_widget(Paragraph::new(label).style(style), rect);
        app.hits.push((rect, Action::View(view)));
        x = rect.right();
    }
}

fn content(rect: Rect) -> Rect {
    Rect::new(
        rect.x + 1,
        rect.y + 1,
        rect.width.saturating_sub(2),
        rect.height.saturating_sub(2),
    )
}

/// The message of a supervisor error recorded as the session's reason.
fn stop_error(reason: &str) -> Option<&str> {
    [
        "command conflict: ",
        "storage: ",
        "database: ",
        "incompatible database: ",
    ]
    .iter()
    .find_map(|prefix| reason.strip_prefix(prefix))
}

/// The forward move for the current task's state.
fn run_label(app: &App) -> &'static str {
    use crate::presentation::TaskAction;
    match app.forward_action() {
        Some(TaskAction::Resume) => "r Resume",
        Some(TaskAction::Retry) => "r Retry",
        _ => "r Run",
    }
}

fn stop_after_label(app: &App) -> &'static str {
    if app
        .selected_task()
        .is_some_and(|task| task.stop_after_completion)
    {
        "B Clear stop after"
    } else {
        "B Stop after"
    }
}

fn panel(title: impl Into<Line<'static>>) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .title(title)
        // Explicit text color: popups clear the root style, and a terminal's default
        // foreground may be dark.
        .style(Style::new().bg(PANEL).fg(TEXT))
        .border_style(Style::new().fg(MUTED))
}

/// Flows buttons left to right, wrapping at the area's right edge. Returns each button's
/// rectangle relative to the area's top-left corner and the rows used.
fn button_layout(controls: &[(&str, Action)], width: u16) -> (Vec<Rect>, u16) {
    let (mut x, mut y) = (0, 0);
    let mut rects = Vec::with_capacity(controls.len());
    for &(label, _) in controls {
        let button = Line::raw(label).width() as u16 + 2;
        if x > 0 && x + button > width {
            x = 0;
            y += 1;
        }
        rects.push(Rect::new(x, y, button, 1));
        x += button + 1;
    }
    (rects, y + 1)
}

fn buttons(frame: &mut Frame, app: &mut App, area: Rect, controls: &[(&str, Action)], modal: bool) {
    let (rects, rows) = button_layout(controls, area.width);
    // A control that does not fit is unreachable by mouse: size the area to its controls.
    debug_assert!(
        rows <= area.height,
        "{} button rows do not fit {} rows: {:?}",
        rows,
        area.height,
        controls.iter().map(|(label, _)| *label).collect::<Vec<_>>()
    );
    for (&(label, action), rel) in controls.iter().zip(rects) {
        let rect = Rect::new(area.x + rel.x, area.y + rel.y, rel.width, 1);
        if rect.bottom() > area.bottom() {
            continue;
        }
        let enabled = modal || app.enabled(action);
        frame.render_widget(
            Paragraph::new(format!("[{label}]")).style(
                Style::new()
                    .fg(if enabled { ACCENT } else { MUTED })
                    .bg(if enabled { PANEL } else { BG }),
            ),
            rect,
        );
        app.hits.push((rect, action));
    }
}

/// Put a button on the panel's title row and leave the rest of the panel selectable.
fn panel_button(frame: &mut Frame, app: &mut App, area: Rect, label: &str, action: Action) {
    let width = text::width(label) as u16 + 2;
    let rect = Rect::new(area.right() - width - 1, area.y, width, 1);
    buttons(frame, app, rect, &[(label, action)], false);
}

fn draw_search(frame: &mut Frame, app: &mut App, toolbar: Rect, actions: Rect) {
    // Search owns input until applied or cancelled, including mouse navigation.
    app.hits.clear();
    let rect = Rect::new(toolbar.x, toolbar.y + 1, toolbar.width, 1);
    frame.render_widget(Clear, rect);
    let query = format!("Search: {}▏", app.catalog().query);
    frame.render_widget(
        Paragraph::new(tail(&query, rect.width as usize)).style(Style::new().fg(ACCENT).bg(PANEL)),
        rect,
    );
    frame.render_widget(Clear, actions);
    buttons(
        frame,
        app,
        actions,
        &[
            ("Enter Apply search", Action::Submit),
            ("Esc Cancel search", Action::Cancel),
        ],
        true,
    );
}

#[cfg(test)]
mod tests {
    use super::{Action, button_layout};

    #[test]
    fn buttons_wrap_into_the_rows_they_need_and_never_overlap() {
        let controls = [
            ("aaaa", Action::Run),
            ("bbbb", Action::Add),
            ("cccc", Action::Quit),
        ];
        // Each button is its label plus two brackets; one column separates them.
        let (rects, rows) = button_layout(&controls, 19);
        assert_eq!((rows, rects[2].x, rects[2].y), (2, 0, 1));
        let (rects, rows) = button_layout(&controls, 20);
        assert_eq!((rows, rects[2].x, rects[2].y), (1, 14, 0));
        // A button wider than the area still takes a row instead of looping or vanishing.
        assert_eq!(button_layout(&controls, 3).1, 3);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "button rows do not fit")]
    fn dropping_a_control_for_lack_of_rows_is_a_debug_failure() {
        use ratatui::{Terminal, backend::TestBackend, layout::Rect};
        let mut app = crate::app::App::empty(crate::instance::Instance::Development);
        let mut terminal = Terminal::new(TestBackend::new(20, 3)).unwrap();
        terminal
            .draw(|frame| {
                super::buttons(
                    frame,
                    &mut app,
                    Rect::new(0, 0, 10, 1),
                    &[("aaaa", Action::Run), ("bbbb", Action::Add)],
                    true,
                );
            })
            .unwrap();
    }
}
