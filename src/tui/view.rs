//! Draws the screens. Whatever can be clicked is noted in `hits` while it is drawn.
use super::{Action, App, Dialog, SCREENS, Screen};
use crate::{
    db::{Message, Missed, StepRow, Summary, Task, Worked, now},
    files::{Checks, Origin},
    stats,
    text::{amount, brief, duration, limits, when},
    workflow::{Check, Step, Workflow},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const ACCENT: Color = Color::Cyan;
const QUIET: Color = Color::DarkGray;

fn state_style(state: &str) -> (&'static str, Color) {
    match state {
        "active" | "running" => ("▶", Color::Cyan),
        "ready" => ("○", Color::Gray),
        "incoming" => ("+", Color::Gray),
        "blocked" => ("?", Color::Yellow),
        "failed" | "error" => ("✗", Color::Red),
        "done" | "passed" => ("✓", Color::Green),
        "waiting" => ("◷", Color::Yellow),
        "interrupted" | "paused" => ("‖", Color::Yellow),
        "stopped" => ("!", Color::Red),
        _ => ("–", QUIET),
    }
}

pub fn draw(app: &mut App, frame: &mut Frame) {
    app.hits.clear();
    app.list_area = Rect::default();
    app.detail_area = Rect::default();
    let buttons = button_lines(app, frame.area().width);
    let problems = problem_lines(app, frame.area().width);
    let notices = notice_lines(app, frame.area().width);
    let places = tab_places(app, frame.area().width);
    let tab_rows = places.last().map_or(1, |(place, ..)| place.y + 1);
    let [header, tabs, why, body, notice, bar] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(tab_rows),
        Constraint::Length(problems.len() as u16),
        Constraint::Min(5),
        Constraint::Length(notices.len() as u16),
        Constraint::Length(buttons.len() as u16),
    ])
    .areas(frame.area());
    draw_header(app, frame, header);
    draw_tabs(app, frame, tabs, places);
    frame.render_widget(Paragraph::new(problems), why);
    if app.viewer.is_some() {
        draw_viewer(app, frame, body);
    } else {
        match app.screen {
            Screen::Current => draw_current(app, frame, body),
            Screen::Queue | Screen::Incoming | Screen::History => draw_tasks(app, frame, body),
            Screen::Discussion => draw_discussion(app, frame, body),
            Screen::Prompts => draw_files(app, frame, body),
            Screen::Projects => draw_projects(app, frame, body),
        }
    }
    frame.render_widget(Paragraph::new(notices), notice);
    for (row, line) in buttons.into_iter().enumerate() {
        let mut x = bar.x;
        for (label, action) in line {
            let width = label.width() as u16;
            let area = Rect::new(x, bar.y + row as u16, width, 1).intersection(bar);
            let key = label.chars().take(2).collect::<String>();
            let rest = label[key.len()..].to_owned();
            let spans = Line::from(vec![Span::styled(key, ACCENT).bold(), Span::raw(rest)]);
            frame.render_widget(Paragraph::new(spans), area);
            app.hits.push((area, action));
            x += width + 1;
        }
    }
    if app.help {
        draw_help(frame);
    }
    if app.dialog.is_some() || app.reading_index().is_some() {
        draw_dialog(app, frame);
    }
}

/// Why the open project stopped, for every screen: each offers Run, and the queue can stop while
/// any of them is watched.
fn stopped_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    // These say it in their own text, unless a log lies over it.
    let told = app.viewer.is_none()
        && match app.screen {
            Screen::Projects => true,
            Screen::Current => app.looked_at.is_none(),
            _ => false,
        };
    let card = app.open.and_then(|i| app.cards.get(i));
    match card.filter(|card| card.stopped() && !told) {
        Some(card) => wrap(&card.situation, width, Style::new().fg(Color::Red)),
        None => Vec::new(),
    }
}

/// What stands in the way, above every screen: the projects that cannot be opened, and why the
/// open one stopped.
fn problem_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let red = Style::new().fg(Color::Red);
    let unusable = app.unusable.iter().flat_map(|why| wrap(why, width, red));
    unusable.chain(stopped_lines(app, width)).collect()
}

/// What the last action had to say, in full, or else where to get help.
fn notice_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let style = Style::new().fg(Color::Yellow);
    let mut lines: Vec<_> = app
        .delivery_notices()
        .flat_map(|text| wrap(&text, width, style))
        .collect();
    if !app.delivery_result.is_empty() {
        lines.extend(wrap(&app.delivery_result, width, style));
    }
    if app.dialog.is_none() && !app.notice.is_empty() {
        lines.extend(wrap(&app.notice, width, style));
    }
    if lines.is_empty() {
        lines.push(Line::styled("? help   q quit", QUIET));
    }
    lines
}

/// The buttons, wrapped so that none is ever hidden.
fn button_lines(app: &App, width: u16) -> Vec<Vec<(String, Action)>> {
    let mut lines: Vec<Vec<(String, Action)>> = vec![Vec::new()];
    let mut used = 0;
    for (key, name, action) in app.actions() {
        let label = format!("[{key} {name}]");
        let needed = label.width() + 1;
        if used + needed > width as usize + 1 && used > 0 {
            lines.push(Vec::new());
            used = 0;
        }
        used += needed;
        if let Some(line) = lines.last_mut() {
            line.push((label, action));
        }
    }
    lines
}

/// The product and its version, as every screen shows it.
const PRODUCT: &str = concat!("ktask-mk4 ", env!("CARGO_PKG_VERSION"), " ");

fn draw_header(app: &App, frame: &mut Frame, area: Rect) {
    let version = Paragraph::new(Span::styled(PRODUCT, QUIET)).right_aligned();
    frame.render_widget(version, area);
    let area = Rect::new(
        area.x,
        area.y,
        area.width.saturating_sub(PRODUCT.len() as u16 + 1),
        1,
    );
    let Some(card) = app.open.and_then(|i| app.cards.get(i)) else {
        frame.render_widget(Paragraph::new(" No project yet".fg(QUIET)), area);
        return;
    };
    let mut spans = vec![Span::styled(
        format!(" {} ", card.project.name),
        Style::new().fg(ACCENT).bold(),
    )];
    if let Some(task) = &card.current {
        let (glyph, color) = state_style(card.standing(task));
        spans.push(Span::styled(format!(" {glyph} "), color));
        spans.push(Span::raw(format!("#{} {}", task.id, task.title)));
    } else {
        spans.push(Span::styled(format!("  {}", card.situation), QUIET));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Where each tab goes below the header, and what it says: the full names when they fit in one
/// line, else the short ones, on as many lines as it takes for none to be hidden.
fn tab_places(app: &App, width: u16) -> Vec<(Rect, Screen, String)> {
    let full = wrap_tabs(app, width, false);
    if full.last().is_some_and(|(place, ..)| place.y > 0) {
        wrap_tabs(app, width, true)
    } else {
        full
    }
}

fn wrap_tabs(app: &App, width: u16, short: bool) -> Vec<(Rect, Screen, String)> {
    // Settings and Projects stand apart from the screens of the daily work.
    const GAP: u16 = 3;
    let card = app.card();
    let (queued, incoming, history, unread) = card.map_or((0, 0, 0, 0), |c| {
        (c.queued, c.incoming, c.history, c.unread)
    });
    let (mut x, mut y) = (0, 0);
    let place = |(key, name, screen): (char, &str, Screen)| {
        let name = match screen {
            Screen::Discussion if short => "Talk",
            _ => name,
        };
        let count = match screen {
            Screen::Queue if queued > 0 => format!(" ({queued})"),
            Screen::Incoming if incoming > 0 => format!(" ({incoming})"),
            Screen::History if history > 0 => format!(" ({history})"),
            Screen::Discussion if unread > 0 => format!(" {unread} new"),
            _ => String::new(),
        };
        let label = format!(" {key} {name}{count} ");
        let wide = label.width() as u16;
        if screen == Screen::Prompts {
            x += GAP;
        }
        if x > 0 && x + wide > width {
            (x, y) = (0, y + 1);
        }
        let place = Rect::new(x, y, wide, 1);
        x += wide;
        (place, screen, label)
    };
    SCREENS.into_iter().map(place).collect()
}

fn draw_tabs(app: &mut App, frame: &mut Frame, area: Rect, tabs: Vec<(Rect, Screen, String)>) {
    let news = app.card().is_some_and(|c| c.unread > 0);
    for (place, screen, label) in tabs {
        let place = Rect::new(area.x + place.x, area.y + place.y, place.width, 1);
        let place = place.intersection(area);
        let style = if screen == app.screen {
            Style::new().fg(Color::Black).bg(ACCENT).bold()
        } else if screen == Screen::Discussion && news {
            Style::new().fg(Color::Yellow)
        } else {
            Style::new().fg(Color::Gray)
        };
        frame.render_widget(Paragraph::new(label).style(style), place);
        app.hits.push((place, Action::Go(screen)));
    }
}

fn block(title: &str, active: bool) -> Block<'_> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if active { ACCENT } else { QUIET })
        .title(Span::styled(
            format!(" {title} "),
            Style::new().fg(Color::White).bold(),
        ))
}

/// Side by side, or one above the other when the terminal is narrow.
fn halves(area: Rect, left: u16) -> [Rect; 2] {
    if area.width >= 100 {
        Layout::horizontal([
            Constraint::Percentage(left),
            Constraint::Percentage(100 - left),
        ])
        .areas(area)
    } else {
        Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(area)
    }
}

/// A list with its selection. Rows are drawn only when visible, so length costs nothing.
fn draw_list(
    app: &mut App,
    frame: &mut Frame,
    area: Rect,
    title: &str,
    empty: &str,
    (header, rows): (&str, Vec<Line<'static>>),
) {
    let filter = app.list().filter.clone();
    let title = if filter.is_empty() {
        title.to_owned()
    } else {
        format!("{title} · “{filter}”")
    };
    let frame_block = block(
        &title,
        app.screen != Screen::Discussion || !app.discussion.on_messages(),
    );
    let mut inner = frame_block.inner(area);
    frame.render_widget(frame_block, area);
    app.list_area = area;
    if !header.is_empty() && !rows.is_empty() && inner.height > 1 {
        let place = Rect::new(inner.x, inner.y, inner.width, 1);
        frame.render_widget(Paragraph::new(header.to_owned()).style(QUIET), place);
        inner.y += 1;
        inner.height -= 1;
    }
    if rows.is_empty() {
        let text = if filter.is_empty() {
            empty
        } else {
            "Nothing matches. Esc clears the search."
        };
        let lines = wrap(text, inner.width, Style::new().fg(QUIET));
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }
    let height = inner.height as usize;
    let count = rows.len();
    let list = app.list_mut();
    list.selected = list.selected.min(count - 1);
    list.top = list
        .top
        .min(list.selected)
        .max((list.selected + 1).saturating_sub(height));
    list.top = list.top.min(count.saturating_sub(height));
    let (top, selected) = (list.top, list.selected);
    for (index, mut row) in rows.into_iter().enumerate().skip(top).take(height) {
        let place = Rect::new(inner.x, inner.y + (index - top) as u16, inner.width, 1);
        if index == selected {
            row = row.style(
                Style::new()
                    .bg(Color::Rgb(40, 60, 80))
                    .add_modifier(Modifier::BOLD),
            );
        }
        frame.render_widget(Paragraph::new(row), place);
        app.hits.push((place, Action::Select(index)));
    }
    if count > height {
        let more = format!(" {}/{count} ", selected + 1);
        let width = more.width() as u16;
        let place = Rect::new(
            (area.right()).saturating_sub(width + 2),
            area.bottom() - 1,
            width,
            1,
        );
        frame.render_widget(Paragraph::new(more).style(QUIET), place);
    }
}

/// Text that scrolls, beside a list.
fn draw_detail(app: &mut App, frame: &mut Frame, area: Rect, title: &str, text: &str) {
    let frame_block = block(title, false);
    let inner = frame_block.inner(area);
    frame.render_widget(frame_block, area);
    let lines = document(text, inner.width);
    let highest = lines.len().saturating_sub(inner.height as usize);
    let list = app.list_mut();
    list.detail = list.detail.min(highest);
    let top = list.detail;
    let visible: Vec<Line> = lines
        .into_iter()
        .skip(top)
        .take(inner.height as usize)
        .collect();
    frame.render_widget(Paragraph::new(visible), inner);
    scroll_hint(frame, area, top, highest);
    app.detail_area = area;
}

/// Says on the frame of `area` that there is more to read below, or that this is the end.
fn scroll_hint(frame: &mut Frame, area: Rect, top: usize, highest: usize) {
    if highest == 0 {
        return;
    }
    let more = if top < highest {
        " PgDn for more "
    } else {
        " end "
    };
    let width = more.width() as u16;
    let place = Rect::new(
        area.right().saturating_sub(width + 2),
        area.bottom().saturating_sub(1),
        width,
        1,
    );
    frame.render_widget(Paragraph::new(more).style(QUIET), place.intersection(area));
}

/// Wraps at words and breaks only words that are longer than the line.
fn wrap(text: &str, width: u16, style: Style) -> Vec<Line<'static>> {
    let width = width.max(1) as usize;
    let mut lines = Vec::new();
    for source in text.lines() {
        let source = source.replace('\t', "    ");
        let (mut line, mut used) = (String::new(), 0);
        for word in source.split_inclusive(' ') {
            if used + word.trim_end().width() > width && used > 0 {
                lines.push(Line::styled(std::mem::take(&mut line), style));
                used = 0;
            }
            for c in word.chars() {
                let size = c.width().unwrap_or(0);
                if used + size > width {
                    if c == ' ' {
                        continue;
                    }
                    lines.push(Line::styled(std::mem::take(&mut line), style));
                    used = 0;
                }
                line.push(c);
                used += size;
            }
        }
        lines.push(Line::styled(line, style));
    }
    lines
}

/// Headings, written as `# …` or `**…**`, stand out; everything else is plain text.
fn document(text: &str, width: u16) -> Vec<Line<'static>> {
    text.lines()
        .flat_map(|line| {
            let bold = line.strip_prefix("**").and_then(|l| l.strip_suffix("**"));
            if let Some(heading) = bold {
                wrap(heading, width, Style::new().fg(ACCENT).bold())
            } else if line.starts_with('#') {
                wrap(line, width, Style::new().fg(ACCENT).bold())
            } else if line.is_empty() {
                vec![Line::default()]
            } else {
                wrap(line, width, Style::new())
            }
        })
        .collect()
}

fn took(step: &StepRow) -> String {
    duration(step.finished.unwrap_or_else(now) - step.started)
}

/// A task's working time, with `mark` before it if it may count a wait.
fn total(worked: Worked, mark: &str) -> String {
    let mark = if worked.approximate { mark } else { "" };
    format!("{mark}{}", duration(worked.seconds))
}

/// Puts labelled marks side by side, on as many lines as they need.
fn flow(parts: Vec<(String, Style)>, between: &str, width: u16) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    let mut used = 0;
    for (label, style) in parts {
        if used > 0 && used + between.width() + label.width() > width as usize {
            lines.push(Line::default());
            used = 0;
        }
        let Some(line) = lines.last_mut() else {
            continue;
        };
        if used > 0 {
            line.push_span(Span::styled(between.to_owned(), QUIET));
            used += between.width();
        }
        used += label.width();
        line.push_span(Span::styled(label, style));
    }
    lines
}

/// The way through the workflow in this attempt: what is done, what runs and what is still to
/// come. Steps that only repair follow on a line of their own, once they were needed.
fn diagram(
    workflow: &Workflow,
    task: &Task,
    standing: &str,
    steps: &[StepRow],
    checks: &Checks,
    width: u16,
) -> Vec<Line<'static>> {
    // Newest first, as the steps are listed.
    let runs = |id: &str| -> Vec<&StepRow> {
        let of_step = |s: &&StepRow| s.run == task.run && s.step == id;
        steps.iter().filter(of_step).collect()
    };
    let repairs = |step: &Step| step.limit.is_some() || workflow.exhausted == step.id;
    let unused = |step: &Step| {
        let no_command = match step.check {
            Some(Check::Focused) => checks.focused.is_none(),
            Some(Check::Full) => checks.full.is_none(),
            None => false,
        };
        no_command || !step.applies(&task.complexity)
    };
    let way: Vec<&Step> = workflow
        .steps
        .iter()
        .filter(|s| !repairs(s) && !unused(s))
        .collect();
    // Where the work stands. From a repair it comes back to the step that follows the repair.
    let cursor = workflow
        .steps
        .iter()
        .find(|s| task.open() && task.cursor.as_deref() == Some(&s.id));
    let back_at = cursor.map(|step| match repairs(step) {
        true => workflow.after(step),
        false => step.id.clone(),
    });
    let at = back_at
        .and_then(|id| way.iter().position(|s| s.id == id))
        .unwrap_or(way.len());
    let open = |state: &str| matches!(state, "running" | "waiting");
    let mark = |state: &str, running: Option<&StepRow>| {
        let (glyph, color) = match state {
            "" => ("○", QUIET),
            state => state_style(state),
        };
        let time = running.map_or(String::new(), |row| format!(" {}", took(row)));
        let mut style = Style::new().fg(color);
        if open(state) {
            style = style.bold();
        }
        (glyph, time, style)
    };
    let mut main = Vec::new();
    for (index, step) in way.iter().enumerate() {
        let rows = runs(&step.id);
        let here = cursor.is_some_and(|c| c.id == step.id);
        let state = match rows.first() {
            // What an earlier round found there is to be done again.
            _ if index > at => "",
            // Where the work was when it stopped, whatever the step had come to.
            _ if here && standing == "stopped" => standing,
            Some(row) if index < at || row.round == task.round => row.state.as_str(),
            // It was passed by without running, or it is newer than this task.
            None if index < at => "skipped",
            _ if here && standing == "active" => "running",
            _ if here && matches!(standing, "waiting" | "paused") => standing,
            _ => "",
        };
        let running = rows.first().filter(|_| open(state));
        let (glyph, time, style) = mark(state, running.copied());
        let mut label = format!("{glyph} {}", step.id);
        let together = step.prompt.as_ref().map_or(1, |p| p.names().len());
        if together > 1 {
            label.push_str(&format!(" ×{together}"));
        }
        // For a check or a delivery a failure is a fault; for a decision it is an answer.
        let failures = rows.iter().filter(|s| s.state == "failed").count();
        if failures > 0 && step.agent.is_none() {
            label.push_str(&format!(" ✗{failures}"));
        }
        label.push_str(&time);
        main.push((label, style));
    }
    let mut lines = flow(main, "  →  ", width);
    let mut again = Vec::new();
    for step in workflow.steps.iter().filter(|s| repairs(s)) {
        let rows = runs(&step.id);
        let Some(last) = rows.first() else {
            continue;
        };
        let times = rows.iter().filter(|s| s.state != "interrupted").count();
        let running = Some(*last).filter(|s| open(&s.state));
        let (glyph, time, style) = mark(&last.state, running);
        let of = step
            .limit
            .map_or(String::new(), |limit| format!(" of {limit}"));
        let label = format!("{glyph} {} {}{of}{time}", step.id, times.max(1));
        again.push((label, style));
    }
    if !again.is_empty() {
        again.insert(0, ("Went back:".into(), Style::new().fg(QUIET)));
        lines.extend(flow(again, "  ", width));
    }
    lines
}

fn draw_current(app: &mut App, frame: &mut Frame, area: Rect) {
    let Some(task) = app.data.shown.clone() else {
        let card = app.card();
        let situation = card.map_or(String::new(), |c| c.situation.clone());
        let incoming = card.map_or(0, |c| c.incoming);
        let mut text = format!("{situation}\n\nPress a to add a task.");
        if incoming > 0 {
            text.push_str(&format!(
                "\n{incoming} in Incoming: press 3 to look at them, or r to let the Lead choose."
            ));
        }
        draw_detail(app, frame, area, "Current", &text);
        return;
    };
    let steps = std::mem::take(&mut app.data.steps);
    let width = area.width.saturating_sub(4);
    let mut top: Vec<Line> = Vec::new();
    let situation = match (&app.looked_at, app.card()) {
        (None, Some(card)) if task.open() => card.situation.clone(),
        _ => outcome(&task, app.card().map_or("", |c| c.standing(&task))),
    };
    let standing = app.card().map_or("", |c| c.standing(&task));
    let (_, color) = state_style(standing);
    top.extend(wrap(&situation, width, Style::new().fg(color).bold()));
    if let Some(workflow) = &app.data.workflow {
        let checks = app.card().map(|c| c.project.settings.checks.clone());
        let checks = checks.unwrap_or_default();
        top.extend(diagram(workflow, &task, standing, &steps, &checks, width));
    }
    let mut about = format!("{} · {}", task.complexity, task.workflow);
    if task.run > 0 {
        about.push_str(&format!(" · attempt {}", task.run));
    }
    if task.round > 0 {
        about.push_str(&format!(" · repair {}", task.round));
    }
    if !app.data.developer.trim().is_empty() {
        about.push_str(&format!(" · developer {}", app.data.developer.trim()));
    }
    let mut about = vec![Span::styled(about, QUIET)];
    // First, so that no width cuts it off.
    if let Some(worked) = app.data.worked.get(&task.id) {
        let time = format!("Working time {}", total(*worked, "about "));
        about.splice(0..0, [Span::raw(time).bold(), Span::styled(" · ", QUIET)]);
    }
    top.push(Line::from(about));
    let [upper, lower] =
        Layout::vertical([Constraint::Length(top.len() as u16 + 2), Constraint::Min(4)])
            .areas(area);
    let title = format!("#{} {}", task.id, task.title);
    frame.render_widget(
        Paragraph::new(top)
            .block(block(&title, false).padding(ratatui::widgets::Padding::horizontal(1))),
        upper,
    );
    let [left, right] = halves(lower, 60);
    // The whole sentence of the selected step, when there is room for it under the table.
    let below = if left.height >= 14 { 6 } else { 0 };
    let [table, selected] =
        Layout::vertical([Constraint::Min(4), Constraint::Length(below)]).areas(left);
    let rows = steps
        .iter()
        .map(|step| {
            let (glyph, color) = state_style(&step.state);
            let repair = match step.round {
                0 => String::new(),
                round => format!("{round}"),
            };
            Line::from(vec![
                Span::styled(format!("{} ", when(step.started)), QUIET),
                Span::styled(format!("{glyph} "), color),
                Span::raw(format!("{:<11}", clip(&step.step, 10))),
                Span::styled(format!("{repair:<7}"), Color::Yellow),
                Span::styled(format!("{:>7}  ", took(step)), QUIET),
                Span::raw(step.sentence.clone()),
            ])
        })
        .collect();
    let header = format!(
        "{:<13}{:<13}{:<7}{:>7}  What happened",
        "Started", "Step", "Repair", "Took"
    );
    draw_list(
        app,
        frame,
        table,
        "Activity, newest first",
        "Nothing yet. Press r to run.",
        (&header, rows),
    );
    if let Some(step) = steps.get(app.list().selected).filter(|_| below > 0) {
        let mut facts = vec![step.kind.clone()];
        if !step.model.is_empty() {
            facts.push(step.model.clone());
        }
        if let Some(prompt) = &step.prompt {
            facts.push(format!("prompt {prompt}"));
        }
        facts.push(took(step));
        if step.input.is_some() || step.output.is_some() {
            let tokens = |count: Option<i64>| amount(count.unwrap_or(0));
            facts.push(format!(
                "tokens {} new, {} reread, {} written",
                tokens(step.input),
                tokens(step.cached),
                tokens(step.output)
            ));
        }
        let title = format!("Selected step: {}", step.step);
        let frame_block = block(&title, false);
        let inner = frame_block.inner(selected);
        frame.render_widget(frame_block, selected);
        let mut lines = wrap(&facts.join(" · "), inner.width, Style::new().fg(QUIET));
        lines.extend(wrap(&step.sentence, inner.width, Style::new()));
        frame.render_widget(Paragraph::new(lines), inner);
    }
    // What was asked for comes first, until there is a result to show.
    let mut text = brief(&task);
    if text.is_empty() {
        text = "**Goal**\nNo description: the title is the whole task.".into();
    }
    if !task.summary.is_empty() {
        text = format!(
            "**Result**\n{}\n\n{}**Demonstration**\n{}\n\n{text}",
            task.summary,
            known_limits(&task),
            task.demo
        );
    }
    text.push_str(&facts(app, &task, &steps));
    app.data.steps = steps;
    draw_detail(app, frame, right, "Task", &text);
}

/// The known limits of a delivered task under their heading, ending in an empty line, or nothing.
fn known_limits(task: &Task) -> String {
    match limits(task) {
        list if list.is_empty() => list,
        list => format!("**Known limits**\n{list}\n\n"),
    }
}

/// At most `width` characters, with a mark when something is cut.
fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let kept: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// What the task is really doing and why, as a sentence.
fn outcome(task: &Task, standing: &str) -> String {
    let state = match standing {
        "done" if task.manual && task.delivered_commit.is_some() => "Delivered by you",
        "done" if task.manual => "Closed",
        "done" => "Delivered",
        "ready" => "Ready",
        "active" => "Active",
        "waiting" => "Waiting",
        "paused" => "Paused",
        "stopped" => "Stopped",
        "blocked" => "Blocked",
        "failed" => "Failed",
        "incoming" => "Incoming",
        _ => "Canceled",
    };
    format!("{state}. {}", task.sentence)
}

/// Models, time, tokens and messages.
fn facts(app: &App, task: &Task, steps: &[StepRow]) -> String {
    let mut models: Vec<String> = Vec::new();
    for step in steps.iter().filter(|s| !s.model.is_empty()) {
        let line = format!("{}: {}", step.kind, step.model);
        if !models.contains(&line) {
            models.push(line);
        }
    }
    let sum = |count: fn(&StepRow) -> Option<i64>| amount(steps.iter().filter_map(count).sum());
    let tokens = format!(
        "{} new, {} reread, {} written",
        sum(|s| s.input),
        sum(|s| s.cached),
        sum(|s| s.output)
    );
    let time = app.data.worked.get(&task.id);
    let time = time.map_or("none".into(), |worked| total(*worked, "about "));
    let (messages, unread) = app.data.talk;
    format!(
        "\n\n**Facts**\nComplexity {} · workflow {}\nWorking time {time}\nTokens {tokens}\nMessages {messages}, {unread} unread\n{}",
        task.complexity,
        task.workflow,
        models.join("\n")
    )
}

fn draw_tasks(app: &mut App, frame: &mut Frame, area: Rect) {
    let history = app.screen == Screen::History;
    // The finished tasks are a table and need the whole width.
    let [left, right] = if history {
        Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(area)
    } else {
        halves(area, 55)
    };
    let tasks = std::mem::take(&mut app.data.tasks);
    let card = app.card();
    let rows = tasks
        .iter()
        .map(|task| {
            let (glyph, color) = state_style(card.map_or("", |c| c.standing(task)));
            let mut spans = vec![
                Span::styled(format!("{glyph} "), color),
                Span::raw(format!("#{:<4} ", task.id)),
            ];
            if task.stop_after {
                spans.push(Span::styled("■ ", Color::Yellow));
            }
            let (verdict, color) = match task.verdict.as_str() {
                "accepted" => ("♥ ", Color::Green),
                "rejected" => ("✗ ", Color::Red),
                _ if history => ("  ", QUIET),
                _ => ("", QUIET),
            };
            spans.push(Span::styled(verdict, color));
            spans.push(Span::styled(format!("{:<2} ", task.complexity), QUIET));
            if history {
                let closed = task.closed.map_or(String::new(), when);
                let effort = app.data.efforts.get(&task.id).cloned().unwrap_or_default();
                let took = app.data.worked.get(&task.id);
                let took = took.map_or(String::new(), |worked| total(*worked, "~"));
                let lead = match effort.escalations {
                    0 => String::new(),
                    times => format!("⚑{times}"),
                };
                spans.push(Span::styled(format!("{closed:<13}{took:>8} "), QUIET));
                spans.push(Span::raw(format!("{:>4}{:>4}  ", task.run, effort.repairs)));
                spans.push(Span::styled(format!("{lead:<5}"), Color::Yellow));
                spans.push(Span::styled(
                    format!("{:<23}", clip(&effort.model, 22)),
                    QUIET,
                ));
            }
            spans.push(Span::raw(task.title.clone()));
            if !task.needs.is_empty() && !history {
                let needs: Vec<String> = task.needs.iter().map(|id| format!("#{id}")).collect();
                spans.push(Span::styled(format!("  needs {}", needs.join(", ")), QUIET));
            }
            Line::from(spans)
        })
        .collect();
    let header = if history {
        format!(
            "{:<8}{:<2}{:<3}{:<13}{:>8} {:>4}{:>4}  {:<5}{:<23}Title",
            "  Task", "♥", "Sz", "Finished", "Took", "Att", "Rep", "Lead", "Developer"
        )
    } else {
        String::new()
    };
    let (title, empty) = match app.screen {
        Screen::Queue => (
            "Queue, in order",
            "The queue is empty. Press a to add a task.",
        ),
        Screen::Incoming => (
            "Incoming: nothing here runs until you or the Lead approve it",
            "Nothing new. Follow-ups that the Lead suggests appear here.",
        ),
        _ => (
            "History, newest first · ♥ your verdict · Att attempts · Rep repairs · Lead ⚑ had to step in",
            "Nothing is finished yet.",
        ),
    };
    draw_list(app, frame, left, title, empty, (&header, rows));
    let text = tasks
        .get(app.list().selected)
        .map_or(String::new(), |task| {
            let mut text = format!("# {}\n", task.title);
            if !task.sentence.is_empty() {
                let standing = app.card().map_or("", |c| c.standing(task));
                text.push_str(&format!("{}\n", outcome(task, standing)));
            }
            if !task.summary.is_empty() {
                text.push_str(&format!("\n**Result**\n{}\n", task.summary));
            }
            let limits = known_limits(task);
            if !limits.is_empty() {
                text.push_str(&format!("\n{}\n", limits.trim_end()));
            }
            if !task.demo.is_empty() && history {
                text.push_str(&format!("\n**Demonstration**\n{}\n", task.demo));
            }
            text.push_str(&format!(
                "\n{}\n\n**Facts**\nComplexity {} · workflow {}",
                brief(task),
                task.complexity,
                task.workflow
            ));
            if let Some(source) = task.source_task {
                text.push_str(&format!("\nSuggested by the Lead after #{source}"));
            }
            if let (Some(start), Some(end)) = (task.started, task.closed) {
                text.push_str(&format!("\nFrom start to end {}", duration(end - start)));
            }
            if let Some(commit) = &task.delivered_commit {
                text.push_str(&format!("\nCommit {}", &commit[..10.min(commit.len())]));
            }
            text.push_str("\n\nEnter or Open shows every step.");
            text
        });
    app.data.tasks = tasks;
    draw_detail(app, frame, right, "Details", &text);
}

/// What the owner reads about a topic's summary: why the newest try left none, if it did,
/// and what agents read instead of the earlier messages, if anything.
fn summary_text(summary: &Summary, messages: &[Message]) -> String {
    let mut parts = Vec::new();
    let instead = match summary.upto {
        0 => "the messages",
        _ => "the older summary below and the messages after it",
    };
    match &summary.missed {
        Some(Missed::Refused(line)) => parts.push(format!(
            "**The last summary was not kept**\nThe operator gave this line as your words, but it \
             is not an exact quote of one of your messages with that message's date and number:\n\n\
             {line}\n\nAgents read {instead}. The operator tries again after the Lead's next reply; \
             you need not do anything."
        )),
        Some(Missed::Failed(reason)) => parts.push(format!(
            "**The last summary could not be written**\n{reason}\n\nAgents read {instead}. The \
             operator tries again after the Lead's next reply. If it keeps failing, check the \
             operator's model in config.yaml under Settings."
        )),
        None => {}
    }
    if summary.upto > 0 {
        let covered = messages.iter().filter(|m| m.id <= summary.upto).count();
        let or_nothing = |text: &'_ str| match text {
            "" => "(Nothing recorded)".to_owned(),
            text => text.to_owned(),
        };
        parts.push(format!(
            "Covers the first {covered} of {} messages.\n\n**What you asked for**\n{}\n\n\
             **What else was said**\n{}",
            messages.len(),
            or_nothing(&summary.asked),
            or_nothing(&summary.summary)
        ));
    }
    parts.join("\n\n")
}

fn draw_discussion(app: &mut App, frame: &mut Frame, area: Rect) {
    let [left, right] = halves(area, 45);
    let rows = app
        .discussion
        .topics
        .iter()
        .map(|topic| {
            let about = topic.task.map_or("project".into(), |id| format!("#{id}"));
            let (mark, style) = match topic.unread {
                0 => ("  ", Style::new()),
                _ => ("● ", Style::new().fg(Color::Yellow).bold()),
            };
            Line::from(vec![
                Span::styled(mark, Color::Yellow),
                Span::styled(format!("{about:<8}"), ACCENT),
                Span::styled(format!("{} ", when(topic.created)), QUIET),
                Span::styled(format!("{:>4}  ", topic.total), QUIET),
                Span::styled(topic.title.clone(), style),
            ])
        })
        .collect();
    let header = format!("  {:<8}{:<13}{:>4}  Topic", "About", "Started", "Msgs");
    let (title, empty) = match app.discussion.narrowed() {
        Some(task) => (
            format!("Topics about #{task}, newest first · f shows all"),
            "No topic about this task yet. Press n to start one with the Lead.",
        ),
        None => (
            "All topics, newest first · ● has new messages".to_owned(),
            "No discussion yet. Press n to start one with the Lead.",
        ),
    };
    draw_list(app, frame, left, &title, empty, (&header, rows));
    let title = app.discussion.topic().map_or(String::new(), |topic| {
        let about = topic
            .task
            .map_or("the project".into(), |id| format!("task #{id}"));
        format!("{} · about {about}", topic.title)
    });
    if let Some(summary) = app.discussion.open_summary() {
        let text = summary_text(summary, &app.discussion.messages);
        draw_detail(app, frame, right, &format!("Summary · {title}"), &text);
        return;
    }
    let frame_block = block(&title, app.discussion.on_messages());
    let mut inner = frame_block.inner(right);
    frame.render_widget(frame_block, right);
    app.detail_area = right;
    let missed = app.discussion.summary().and_then(|s| s.missed.as_ref());
    let missed = missed.map(|missed| {
        match missed {
            Missed::Refused(_) => {
                "✗ The last summary was not kept: it did not quote you exactly. Press u to see \
                 the line."
            }
            Missed::Failed(_) => "✗ The last summary could not be written. Press u to see why.",
        }
        .to_owned()
    });
    let waits = app.discussion.reply_waits.as_ref();
    let waits = waits.map(|reason| format!("◷ The Lead's reply waits. {reason}"));
    let failed = app.discussion.reply_failed.as_ref();
    let failed = failed.map(|reason| format!("✗ {reason}"));
    for text in missed.into_iter().chain(waits).chain(failed) {
        let lines = wrap(&text, inner.width, Style::new().fg(Color::Yellow));
        let height = (lines.len() as u16).min(inner.height);
        inner.height -= height;
        let place = Rect::new(inner.x, inner.y + inner.height, inner.width, height);
        frame.render_widget(Paragraph::new(lines), place);
    }
    let mut lines: Vec<(usize, Line)> = Vec::new();
    let height = inner.height as usize;
    let mut limits = Vec::new();
    let selected = app.discussion.selected();
    for (index, message) in app.discussion.messages.iter().enumerate() {
        let start = lines.len();
        let color = match message.author.as_str() {
            "owner" => Color::Green,
            "lead" => ACCENT,
            _ => Color::Magenta,
        };
        let name = if message.author == "owner" {
            "you"
        } else {
            &message.author
        };
        let edited = if message.edited { " · edited" } else { "" };
        let open = if message.answered {
            ""
        } else {
            " · not answered yet"
        };
        let chosen = app.discussion.on_messages() && index == selected;
        let mark = if chosen { "▌" } else { " " };
        lines.push((
            index,
            Line::from(vec![
                Span::styled(mark, ACCENT),
                Span::styled(name.to_owned(), Style::new().fg(color).bold()),
                Span::styled(format!("  {}{edited}{open}", when(message.created)), QUIET),
            ]),
        ));
        for line in wrap(&message.body, inner.width.saturating_sub(3), Style::new()) {
            let mut spans = vec![Span::styled(format!("{mark} "), ACCENT)];
            spans.extend(line.spans.into_iter().map(|s| s.patch_style(line.style)));
            lines.push((index, Line::from(spans)));
        }
        limits.push((lines.len() - start).saturating_sub(height));
        lines.push((index, Line::default()));
    }
    // Keep the selected message in view.
    let end = lines
        .iter()
        .rposition(|l| l.0 == selected)
        .map_or(0, |i| i + 1);
    let start = lines.iter().position(|l| l.0 == selected).unwrap_or(0);
    let top = end.saturating_sub(height).min(start) + app.discussion.measured(limits);
    for (row, (index, line)) in lines.into_iter().skip(top).take(height).enumerate() {
        let place = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
        frame.render_widget(Paragraph::new(line), place);
        app.hits.push((place, Action::SelectMessage(index)));
    }
    if app.discussion.messages.is_empty() && !app.discussion.topics.is_empty() {
        frame.render_widget(
            Paragraph::new("No messages. Press w to write.".fg(QUIET)),
            inner,
        );
    }
}

fn draw_files(app: &mut App, frame: &mut Frame, area: Rect) {
    let [left, right] = halves(area, 41);
    let rows = app
        .data
        .files
        .iter()
        .map(|file| {
            let (state, color) = match file.origin {
                _ if file.name == "memory.md" => ("Lead's memory", ACCENT),
                _ if file.fixed => ("fixed", QUIET),
                Origin::Default => ("", QUIET),
                Origin::Edited => ("edited", Color::Yellow),
                Origin::Imported => ("imported", Color::Yellow),
                Origin::Project if file.name == "project.yaml" => ("", QUIET),
                Origin::Project => ("this project", Color::Yellow),
            };
            let marker = match file.prompt_update {
                crate::files::PromptUpdate::Current => "",
                crate::files::PromptUpdate::Changed
                | crate::files::PromptUpdate::ChangedSinceObserved => "! ",
                crate::files::PromptUpdate::Unknown => "? ",
            };
            Line::from(vec![
                Span::styled(marker, Color::Yellow),
                Span::raw(format!("{:<32}", file.name)),
                Span::styled(format!(" {state}"), color),
            ])
        })
        .collect();
    let changed = app.data.files.iter().any(|file| {
        matches!(
            file.prompt_update,
            crate::files::PromptUpdate::Changed | crate::files::PromptUpdate::ChangedSinceObserved
        )
    });
    let unknown = app
        .data
        .files
        .iter()
        .any(|file| file.prompt_update == crate::files::PromptUpdate::Unknown);
    let legend = match (changed, unknown) {
        (true, true) => "! Built-in changed   ? Original unknown",
        (true, false) => "! Built-in changed",
        (false, true) => "? Original built-in unknown",
        _ => "",
    };
    draw_list(
        app,
        frame,
        left,
        "Every text that steers the work",
        "",
        (legend, rows),
    );
    let selected = app.data.files.get(app.list().selected);
    let name = selected.map_or(String::new(), |f| f.name.clone());
    if app.show_builtin.as_deref() == Some(name.as_str())
        && let Some(text) = &app.data.built_in
    {
        let text = text.clone();
        draw_detail(app, frame, right, &format!("Built-in · {name}"), &text);
        return;
    }
    let mut text = app.data.file_text.clone();
    if let Some(file) = selected {
        let notice = file.prompt_update.notice();
        if !notice.is_empty() {
            text = format!("**{notice}.**\n\n{text}");
        }
    }
    let prompt = name
        .strip_prefix("prompts/")
        .and_then(|n| n.strip_suffix(".md"));
    if let Some(Ok(values)) = prompt.map(crate::prompt::variables)
        && !values.is_empty()
    {
        text.push_str(&format!(
            "\n\n**Values this prompt can use**\n{}",
            values.join(", ")
        ));
    }
    draw_detail(app, frame, right, &name, &text);
}

fn draw_projects(app: &mut App, frame: &mut Frame, area: Rect) {
    let [left, right] = halves(area, 60);
    let rows = app
        .cards
        .iter()
        .map(|card| {
            let status = match &card.current {
                _ if card.stopped() => "stopped",
                Some(task) => card.standing(task),
                None if card.waits => "waiting",
                None if card.running() => "active",
                None => "idle",
            };
            let (glyph, color) = state_style(match status {
                "idle" => "",
                other => other,
            });
            let counts = format!("{}/{}/{}", card.incoming, card.queued, card.history);
            let task = card.current.as_ref();
            let id = task.map_or(String::new(), |t| format!("#{}", t.id));
            let time = card.elapsed();
            let time = time.map_or(String::new(), |worked| total(worked, "~"));
            let mut spans = vec![
                Span::styled(format!("{glyph} "), color),
                Span::raw(format!("{:<21}", clip(&card.project.name, 20))).bold(),
                Span::raw(format!("{counts:>13}  ")),
                Span::raw(format!("{id:<6}")),
                Span::styled(format!("{status:<9}"), color),
                Span::styled(format!("{time:>8}  "), QUIET),
                Span::raw(task.map_or(String::new(), |t| t.title.clone())),
            ];
            if card.unread > 0 {
                let new = format!("  ● {} new", card.unread);
                spans.push(Span::styled(new, Color::Yellow));
            }
            Line::from(spans)
        })
        .collect();
    let header = format!(
        "  {:<21}{:>13}  {:<6}{:<9}{:>8}  Title",
        "Project", "In/Queue/Done", "Task", "Status", "Time"
    );
    draw_list(
        app,
        frame,
        left,
        "Projects",
        "No projects. Press a to add a Git repository.",
        (&header, rows),
    );
    let mut text = String::new();
    if let Some(card) = app.card() {
        text = format!(
            "# {}\n{}\n{}\n\n**Health**\n{}\n\n**Results by {}**\n",
            card.project.name,
            card.project.settings.root.display(),
            card.situation,
            card.health,
            stats::GROUPS[app.compare]
        );
        if card.groups.is_empty() {
            text.push_str(stats::no_groups(stats::GROUPS[app.compare]));
        }
        for group in &card.groups {
            text.push_str(&format!("\n**{}**\n", group.name));
            for (name, value) in group.metrics() {
                text.push_str(&format!("{name:<24}{value}\n"));
            }
        }
    }
    draw_detail(app, frame, right, "Selected project", &text);
}

fn draw_viewer(app: &mut App, frame: &mut Frame, area: Rect) {
    let Some(viewer) = &mut app.viewer else {
        return;
    };
    let frame_block = block(&viewer.title, true);
    let inner = frame_block.inner(area);
    frame.render_widget(frame_block, area);
    let lines: Vec<Line> = viewer
        .text
        .lines()
        .flat_map(|line| {
            let style = if line.starts_with("── ") || line.starts_with('#') {
                Style::new().fg(ACCENT).bold()
            } else if line.starts_with("▸ ") {
                Style::new().fg(Color::Yellow)
            } else if line.starts_with("  ") {
                Style::new().fg(Color::Gray)
            } else {
                Style::new()
            };
            if line.is_empty() {
                vec![Line::default()]
            } else {
                wrap(line, inner.width, style)
            }
        })
        .collect();
    let highest = lines.len().saturating_sub(inner.height as usize);
    viewer.top = if viewer.follow {
        highest
    } else {
        viewer.top.min(highest)
    };
    let visible: Vec<Line> = lines
        .into_iter()
        .skip(viewer.top)
        .take(inner.height as usize)
        .collect();
    frame.render_widget(Paragraph::new(visible), inner);
    app.detail_area = area;
}

fn centered(frame: &Frame, width: u16, height: u16) -> Rect {
    let area = frame.area();
    let (width, height) = (width.min(area.width), height.min(area.height));
    Rect::new(
        (area.width - width) / 2,
        (area.height - height) / 2,
        width,
        height,
    )
}

/// The lines of the text being typed, and the cursor's place in them.
fn typed(dialog: &Dialog, width: u16) -> (Vec<String>, (usize, usize)) {
    let mut lines = vec![String::new()];
    let mut used = 0;
    let mut cursor = (0, 0);
    for (index, c) in dialog.text.char_indices() {
        if index == dialog.at {
            cursor = (lines.len() - 1, used);
        }
        let size = c.width().unwrap_or(0);
        if c == '\n' || used + size > width as usize {
            lines.push(String::new());
            used = 0;
        }
        if c != '\n' {
            used += size;
            if let Some(line) = lines.last_mut() {
                line.push(c);
            }
        }
    }
    if dialog.at == dialog.text.len() {
        cursor = (lines.len() - 1, used);
    }
    (lines, cursor)
}

fn draw_dialog(app: &mut App, frame: &mut Frame) {
    // The box that types, or the refusal that is read: that one shows the kept reason and takes
    // no clicks for what lies under it.
    let reading = app.dialog.is_none();
    let read = app.reading_index();
    let (dialog, notice) = match (&mut app.dialog, read) {
        (Some(dialog), _) => (dialog, app.notice.as_str()),
        (None, Some(at)) => {
            let refusal = &mut app.refused_deliveries[at];
            (&mut refusal.dialog, refusal.message.as_str())
        }
        (None, None) => return,
    };
    let confirms = dialog.confirms();
    let pane = frame.area().width;
    let width = (pane * 4 / 5).clamp(30, 100).min(pane);
    let text_width = width.saturating_sub(4);
    let title = wrap(&dialog.title, text_width, Style::new().bold());
    let refusal = wrap(notice, text_width, Style::new().fg(Color::Yellow));
    let (lines, cursor) = typed(dialog, text_width.saturating_sub(1));
    let room = if confirms { 0 } else { 8 };
    let height = (title.len() + refusal.len()) as u16 + room + 4;
    let area = centered(frame, width, height);
    if reading {
        app.hits.retain(|(place, _)| !place.intersects(area));
    }
    frame.render_widget(Clear, area);
    let frame_block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(ACCENT);
    let inner = frame_block
        .inner(area)
        .inner(ratatui::layout::Margin::new(1, 0));
    frame.render_widget(frame_block, area);
    // A small pane keeps the buttons and a row to type in. The title and the refusal share what
    // is left, and the rest of a long refusal can be scrolled to.
    let free = inner.height.saturating_sub(1 + u16::from(!confirms));
    let title_rows = (title.len() as u16).min(free.saturating_sub(u16::from(!refusal.is_empty())));
    let refusal_rows = (refusal.len() as u16).min(free - title_rows);
    let [head, body, error, bar] = Layout::vertical([
        Constraint::Length(title_rows),
        Constraint::Min(0),
        Constraint::Length(refusal_rows),
        Constraint::Length(1),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(title), head);
    if !confirms && !body.is_empty() {
        let top = (cursor.0 + 1).saturating_sub(body.height as usize);
        let visible: Vec<Line> = lines
            .into_iter()
            .skip(top)
            .take(body.height as usize)
            .map(Line::from)
            .collect();
        frame.render_widget(
            Paragraph::new(visible).style(Style::new().bg(Color::Rgb(30, 34, 42))),
            body,
        );
        if !reading {
            frame.set_cursor_position(Position::new(
                body.x + cursor.1 as u16,
                body.y + (cursor.0 - top) as u16,
            ));
        }
    }
    let highest = refusal.len() - usize::from(refusal_rows);
    dialog.page = usize::from(refusal_rows).max(1);
    dialog.scroll = dialog.scroll.min(highest);
    let in_sight: Vec<Line> = refusal.into_iter().skip(dialog.scroll).collect();
    frame.render_widget(Paragraph::new(in_sight), error);
    scroll_hint(frame, area, dialog.scroll, highest);
    let mut x = bar.x;
    let buttons = if reading {
        [
            ("[Enter Mark done again]", Action::Confirm),
            ("[m Change the reason]", Action::Done),
            ("[Esc Discard]", Action::Dismiss),
        ]
        .to_vec()
    } else {
        [
            ("[Enter OK]", Action::Confirm),
            ("[Esc Cancel]", Action::Dismiss),
        ]
        .to_vec()
    };
    for (label, action) in buttons {
        let place = Rect::new(x, bar.y, label.width() as u16, 1).intersection(bar);
        frame.render_widget(Paragraph::new(label).style(ACCENT), place);
        app.hits.push((place, action));
        x += label.width() as u16 + 1;
    }
    if !confirms && !reading && bar.right() > x + 22 {
        let place = Rect::new(x, bar.y, 22, 1);
        frame.render_widget(Paragraph::new("Alt+Enter: new line").style(QUIET), place);
    }
}

fn draw_help(frame: &mut Frame) {
    let text = "\
1–5, 9, 0     change the screen
↑ ↓ or wheel  move in a list · click to select a row
PgUp PgDn     scroll the details
Enter         open what is selected
Esc           go back, clear a search
Tab           topics or messages
q             close, quit

Every action is a button at the bottom, with its key.
Work goes on when you quit.

A task goes through the steps of its workflow. The Lead
decides on the findings and answers you in Discussion.
A topic there is about the project or about one task:
d on a task opens its topics. Suggestions wait in Incoming.

Settings shows every text that models get, and the Lead's
memory. All of it can be changed.";
    let area = centered(frame, 62, text.lines().count() as u16 + 2);
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(text).block(block("Help", true)), area);
}
