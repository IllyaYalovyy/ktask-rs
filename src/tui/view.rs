//! Draws the screens. Whatever can be clicked is noted in `hits` while it is drawn.
use super::{Action, App, Dialog, SCREENS, Screen, data::worked};
use crate::{
    db::{StepRow, Task, now},
    files::Origin,
    stats,
    text::{brief, duration, when},
    workflow::Workflow,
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
        "interrupted" => ("‖", Color::Yellow),
        _ => ("–", QUIET),
    }
}

pub fn draw(app: &mut App, frame: &mut Frame) {
    app.hits.clear();
    app.detail_area = Rect::default();
    let buttons = button_lines(app, frame.area().width);
    let [header, tabs, body, notice, bar] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(1),
        Constraint::Length(buttons.len() as u16),
    ])
    .areas(frame.area());
    draw_header(app, frame, header);
    draw_tabs(app, frame, tabs);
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
    let text = if app.notice.is_empty() {
        Span::styled("? help   q quit", QUIET)
    } else {
        Span::styled(app.notice.clone(), Color::Yellow)
    };
    frame.render_widget(Paragraph::new(text), notice);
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
    if app.dialog.is_some() {
        draw_dialog(app, frame);
    }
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

fn draw_header(app: &App, frame: &mut Frame, area: Rect) {
    let Some(card) = app.open.and_then(|i| app.cards.get(i)) else {
        frame.render_widget(Paragraph::new(" mk4".bold()), area);
        return;
    };
    let mut spans = vec![Span::styled(
        format!(" {} ", card.project.name),
        Style::new().fg(ACCENT).bold(),
    )];
    if let Some(task) = &card.current {
        let state = match (task.state.as_str(), card.running) {
            ("active", false) => "interrupted",
            (state, _) => state,
        };
        let (glyph, color) = state_style(state);
        spans.push(Span::styled(format!(" {glyph} "), color));
        spans.push(Span::raw(format!("#{} {}", task.id, task.title)));
    } else {
        spans.push(Span::styled(format!("  {}", card.situation), QUIET));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_tabs(app: &mut App, frame: &mut Frame, area: Rect) {
    let mut x = area.x;
    let card = app.open.and_then(|i| app.cards.get(i));
    let counts = card.map(|c| (c.queued, c.incoming, c.unread));
    let full: usize = SCREENS.iter().map(|s| s.1.width() + 8).sum();
    let short = full > area.width as usize;
    for (key, name, screen) in SCREENS {
        let count = match (screen, counts) {
            (Screen::Queue, Some((n, ..))) if n > 0 => format!(" {n}"),
            (Screen::Incoming, Some((_, n, _))) if n > 0 => format!(" {n}"),
            (Screen::Discussion, Some((.., n))) if n > 0 => format!(" {n} new"),
            _ => String::new(),
        };
        let name = if short {
            name.split(' ').next().unwrap_or(name)
        } else {
            name
        };
        let name = if short && name == "Discussion" {
            "Talk"
        } else {
            name
        };
        let label = format!(" {key} {name}{count} ");
        let place = Rect::new(x, area.y, label.width() as u16, 1).intersection(area);
        let style = if screen == app.screen {
            Style::new().fg(Color::Black).bg(ACCENT).bold()
        } else if screen == Screen::Discussion && !count.is_empty() {
            Style::new().fg(Color::Yellow)
        } else {
            Style::new().fg(Color::Gray)
        };
        frame.render_widget(Paragraph::new(label.clone()).style(style), place);
        app.hits.push((place, Action::Go(screen)));
        x += label.width() as u16;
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
    rows: Vec<Line<'static>>,
) {
    let filter = app.list().filter.clone();
    let title = if filter.is_empty() {
        title.to_owned()
    } else {
        format!("{title} · “{filter}”")
    };
    let frame_block = block(&title, !app.on_messages);
    let inner = frame_block.inner(area);
    frame.render_widget(frame_block, area);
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
    if highest > 0 {
        let more = if top < highest {
            " PgDn for more "
        } else {
            " end "
        };
        let width = more.width() as u16;
        let place = Rect::new(
            area.right().saturating_sub(width + 2),
            area.bottom() - 1,
            width,
            1,
        );
        frame.render_widget(Paragraph::new(more).style(QUIET), place);
    }
    app.detail_area = area;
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

/// The workflow with what became of each step in this attempt, and how often it failed.
fn diagram(workflow: &Workflow, task: &Task, steps: &[StepRow], width: u16) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    let mut used = 0;
    for step in &workflow.steps {
        let mut runs = steps
            .iter()
            .filter(|s| s.run == task.run && s.step == step.id);
        let failures = runs.clone().filter(|s| s.state == "failed").count();
        let last = runs.next();
        let aside = step.repair || workflow.exhausted == step.id;
        if aside && last.is_none() {
            continue;
        }
        let waits = task.cursor.as_deref() == Some(&step.id);
        let state = match last {
            Some(last) => last.state.as_str(),
            None if waits && task.state == "active" => "running",
            None => "",
        };
        let (glyph, color) = match state {
            "" => ("○", QUIET),
            state => state_style(state),
        };
        let mut label = format!("{glyph} {}", step.id);
        if failures > 0 {
            label.push_str(&format!(" ✗{failures}"));
        }
        if let Some(last) = last.filter(|_| state == "running") {
            label.push_str(&format!(" {}", took(last)));
        }
        let arrow = if used == 0 { "" } else { "  →  " };
        if used + arrow.width() + label.width() > width as usize && used > 0 {
            lines.push(Line::default());
            used = 0;
        }
        let arrow = if used == 0 { "" } else { arrow };
        used += arrow.width() + label.width();
        let mut style = Style::new().fg(color);
        if state == "running" {
            style = style.bold();
        }
        if let Some(line) = lines.last_mut() {
            line.push_span(Span::styled(arrow, QUIET));
            line.push_span(Span::styled(label, style));
        }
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
        _ => outcome(&task),
    };
    let (_, color) = state_style(
        match (task.state.as_str(), app.card().is_some_and(|c| c.running)) {
            ("active", false) => "interrupted",
            (state, _) => state,
        },
    );
    top.extend(
        wrap(&situation, width, Style::new().fg(color).bold())
            .into_iter()
            .take(4),
    );
    if let Some(workflow) = &app.data.workflow {
        top.extend(diagram(workflow, &task, &steps, width));
        if task.round > 0 {
            let text = format!(
                "Attempt {} · repair {} of {}",
                task.run, task.round, workflow.repair_limit
            );
            top.push(Line::styled(text, Color::Yellow));
        }
    }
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
    let rows = steps
        .iter()
        .map(|step| {
            let (glyph, color) = state_style(&step.state);
            let mut spans = vec![
                Span::styled(format!("{} ", when(step.started)), QUIET),
                Span::styled(format!("{glyph} "), color),
                Span::raw(format!("{:<10}", step.step)),
                Span::styled(format!("{:>8}  ", took(step)), QUIET),
            ];
            if step.round > 0 {
                spans.push(Span::styled(
                    format!("repair {} ", step.round),
                    Color::Yellow,
                ));
            }
            spans.push(Span::raw(step.sentence.clone()));
            Line::from(spans)
        })
        .collect();
    draw_list(
        app,
        frame,
        left,
        "What happened, newest first",
        "Nothing yet. Press r to run.",
        rows,
    );
    let mut text = brief(&task);
    if let Some(step) = steps
        .get(app.list().selected)
        .filter(|s| !s.sentence.is_empty())
    {
        text = format!(
            "**Selected step: {}**\n{}\n\n{text}",
            step.step, step.sentence
        );
    }
    if !task.summary.is_empty() {
        text = format!(
            "**Result**\n{}\n\n**Demonstration**\n{}\n\n{text}",
            task.summary, task.demo
        );
    }
    text.push_str(&facts(app, &task, &steps));
    app.data.steps = steps;
    draw_detail(app, frame, right, "Task", &text);
}

/// The state and why, as a sentence.
fn outcome(task: &Task) -> String {
    let state = match task.state.as_str() {
        "done" if task.manual => "Closed",
        "done" => "Delivered",
        "ready" => "Ready",
        "active" => "Active",
        "blocked" => "Blocked",
        "failed" => "Failed",
        "incoming" => "Incoming",
        _ => "Canceled",
    };
    format!("{state}. {}", task.sentence)
}

/// Models, time, cost and messages.
fn facts(app: &App, task: &Task, steps: &[StepRow]) -> String {
    let mut models: Vec<String> = Vec::new();
    for step in steps.iter().filter(|s| !s.model.is_empty()) {
        let line = format!("{}: {}", step.kind, step.model);
        if !models.contains(&line) {
            models.push(line);
        }
    }
    let spent: f64 = steps.iter().filter_map(|s| s.cost).sum();
    let unpriced = steps
        .iter()
        .filter(|s| !s.model.is_empty() && s.cost.is_none())
        .count();
    let mut cost = format!("${spent:.2}");
    if unpriced > 0 {
        cost.push_str(&format!(" + {unpriced} turns without a price"));
    }
    let time = worked(steps).map_or("none".into(), duration);
    let (total, unread) = app.data.talk;
    format!(
        "\n\n**Facts**\nComplexity {} · workflow {}\nWorking time {time} · cost {cost}\nMessages {total}, {unread} unread\n{}",
        task.complexity,
        task.workflow,
        models.join("\n")
    )
}

fn draw_tasks(app: &mut App, frame: &mut Frame, area: Rect) {
    let [left, right] = halves(area, 55);
    let tasks = std::mem::take(&mut app.data.tasks);
    let history = app.screen == Screen::History;
    let rows = tasks
        .iter()
        .map(|task| {
            let (glyph, color) = state_style(&task.state);
            let mut spans = vec![
                Span::styled(format!("{glyph} "), color),
                Span::raw(format!("#{:<4} ", task.id)),
            ];
            if task.stop_after {
                spans.push(Span::styled("■ ", Color::Yellow));
            }
            match task.verdict.as_str() {
                "accepted" => spans.push(Span::styled("♥ ", Color::Green)),
                "rejected" => spans.push(Span::styled("✗ ", Color::Red)),
                _ => {}
            }
            spans.push(Span::styled(format!("{:<2} ", task.complexity), QUIET));
            if history {
                let closed = task.closed.map_or(String::new(), when);
                spans.push(Span::styled(format!("{closed:<13}"), QUIET));
            }
            spans.push(Span::raw(task.title.clone()));
            if !task.needs.is_empty() && !history {
                let needs: Vec<String> = task.needs.iter().map(|id| format!("#{id}")).collect();
                spans.push(Span::styled(format!("  needs {}", needs.join(", ")), QUIET));
            }
            Line::from(spans)
        })
        .collect();
    let (title, empty) = match app.screen {
        Screen::Queue => (
            "Queue, in order",
            "The queue is empty. Press a to add a task.",
        ),
        Screen::Incoming => (
            "Incoming: nothing here runs until you or the Lead approve it",
            "Nothing new. Follow-ups that the Lead suggests appear here.",
        ),
        _ => ("History, newest first", "Nothing is finished yet."),
    };
    draw_list(app, frame, left, title, empty, rows);
    let text = tasks
        .get(app.list().selected)
        .map_or(String::new(), |task| {
            let mut text = format!("# {}\n", task.title);
            if !task.sentence.is_empty() {
                text.push_str(&format!("{}\n", outcome(task)));
            }
            if !task.summary.is_empty() {
                text.push_str(&format!("\n**Result**\n{}\n", task.summary));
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
            text.push_str("\n\nEnter shows every step.");
            text
        });
    app.data.tasks = tasks;
    draw_detail(app, frame, right, "Details", &text);
}

fn draw_discussion(app: &mut App, frame: &mut Frame, area: Rect) {
    let [left, right] = halves(area, 35);
    let rows = app
        .data
        .topics
        .iter()
        .map(|topic| {
            let mut spans = Vec::new();
            if topic.unread > 0 {
                spans.push(Span::styled(
                    format!("{} new ", topic.unread),
                    Color::Yellow,
                ));
            }
            if let Some(task) = topic.task {
                spans.push(Span::styled(format!("#{task} "), ACCENT));
            }
            spans.push(Span::raw(topic.title.clone()));
            spans.push(Span::styled(format!("  {}", topic.total), QUIET));
            Line::from(spans)
        })
        .collect();
    draw_list(
        app,
        frame,
        left,
        "Topics",
        "No discussion yet. Press n to start one with the Lead.",
        rows,
    );
    let title = app.topic().map_or(String::new(), |t| t.title.clone());
    let frame_block = block(&title, app.on_messages);
    let inner = frame_block.inner(right);
    frame.render_widget(frame_block, right);
    let mut lines: Vec<(usize, Line)> = Vec::new();
    for (index, message) in app.data.messages.iter().enumerate() {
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
        let chosen = app.on_messages && index == app.message;
        let mark = if chosen { "▌" } else { " " };
        lines.push((
            index,
            Line::from(vec![
                Span::styled(mark, ACCENT),
                Span::styled(name.to_owned(), Style::new().fg(color).bold()),
                Span::styled(format!("  {}{edited}", when(message.created)), QUIET),
            ]),
        ));
        for line in wrap(&message.body, inner.width.saturating_sub(3), Style::new()) {
            let mut spans = vec![Span::styled(format!("{mark} "), ACCENT)];
            spans.extend(line.spans.into_iter().map(|s| s.patch_style(line.style)));
            lines.push((index, Line::from(spans)));
        }
        lines.push((index, Line::default()));
    }
    // Keep the selected message in view; the newest is selected at first.
    let height = inner.height as usize;
    let end = lines
        .iter()
        .rposition(|l| l.0 == app.message)
        .map_or(0, |i| i + 1);
    let start = lines.iter().position(|l| l.0 == app.message).unwrap_or(0);
    let top = end.saturating_sub(height).min(start);
    for (row, (index, line)) in lines.into_iter().skip(top).take(height).enumerate() {
        let place = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
        frame.render_widget(Paragraph::new(line), place);
        app.hits.push((place, Action::SelectMessage(index)));
    }
    if app.data.messages.is_empty() && !app.data.topics.is_empty() {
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
                Origin::Project if file.name == "project.yaml" => ("", QUIET),
                Origin::Project => ("this project", Color::Yellow),
            };
            Line::from(vec![
                Span::raw(format!("{:<32}", file.name)),
                Span::styled(format!(" {state}"), color),
            ])
        })
        .collect();
    draw_list(
        app,
        frame,
        left,
        "Every text that steers the work",
        "",
        rows,
    );
    let mut text = app.data.file_text.clone();
    let name = app
        .data
        .files
        .get(app.list().selected)
        .map_or(String::new(), |f| f.name.clone());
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
    let [left, right] = halves(area, 55);
    let rows = app
        .cards
        .iter()
        .map(|card| {
            let state = match &card.current {
                _ if card.attention > 0 => "blocked",
                Some(_) if card.running => "active",
                Some(task) if task.state == "active" => "interrupted",
                _ => "ready",
            };
            let (glyph, color) = state_style(state);
            let mut spans = vec![
                Span::styled(format!("{glyph} "), color),
                Span::raw(format!("{:<16} ", card.project.name)).bold(),
                Span::styled(
                    format!("{:>3} queued {:>4} done ", card.queued, card.history),
                    QUIET,
                ),
            ];
            if card.unread > 0 {
                spans.push(Span::styled(format!("{} new ", card.unread), Color::Yellow));
            }
            if let Some(seconds) = card.elapsed() {
                spans.push(Span::styled(format!("{} ", duration(seconds)), QUIET));
            }
            if let Some(task) = &card.current {
                spans.push(Span::raw(task.title.clone()));
            }
            Line::from(spans)
        })
        .collect();
    draw_list(
        app,
        frame,
        left,
        "Projects",
        "No projects. Press a to add a Git repository.",
        rows,
    );
    let mut text = String::new();
    if let Some(card) = app.card() {
        text = format!(
            "# {}\n{}\n{}\n\n**Results by {}**\n",
            card.project.name,
            card.project.settings.root.display(),
            card.situation,
            stats::GROUPS[app.compare]
        );
        if card.groups.is_empty() {
            text.push_str("Nothing is delivered yet.");
        }
        for group in &card.groups {
            text.push_str(&format!("\n**{}**\n", group.name));
            for (name, value) in group.metrics() {
                text.push_str(&format!("{name:<22}{value}\n"));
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
    let Some(dialog) = &app.dialog else { return };
    let confirms = dialog.confirms();
    let width = (frame.area().width * 4 / 5).clamp(30, 100);
    let title = wrap(&dialog.title, width - 4, Style::new().bold());
    let (lines, cursor) = typed(dialog, width - 5);
    let room = if confirms { 0 } else { 8 };
    let height = title.len() as u16 + room + 4 + u16::from(!app.notice.is_empty());
    let area = centered(frame, width, height);
    frame.render_widget(Clear, area);
    let frame_block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(ACCENT);
    let inner = frame_block
        .inner(area)
        .inner(ratatui::layout::Margin::new(1, 0));
    frame.render_widget(frame_block, area);
    let [head, body, error, bar] = Layout::vertical([
        Constraint::Length(title.len() as u16),
        Constraint::Min(0),
        Constraint::Length(u16::from(!app.notice.is_empty())),
        Constraint::Length(1),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(title), head);
    if !confirms {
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
        frame.set_cursor_position(Position::new(
            body.x + cursor.1 as u16,
            body.y + (cursor.0 - top) as u16,
        ));
    }
    frame.render_widget(
        Paragraph::new(app.notice.clone()).style(Color::Yellow),
        error,
    );
    let mut x = bar.x;
    for (label, action) in [
        ("[Enter OK]", Action::Confirm),
        ("[Esc Cancel]", Action::Dismiss),
    ] {
        let place = Rect::new(x, bar.y, label.width() as u16, 1);
        frame.render_widget(Paragraph::new(label).style(ACCENT), place);
        app.hits.push((place, action));
        x += place.width + 1;
    }
    if !confirms && bar.right() > x + 22 {
        let place = Rect::new(x, bar.y, 22, 1);
        frame.render_widget(Paragraph::new("Alt+Enter: new line").style(QUIET), place);
    }
}

fn draw_help(frame: &mut Frame) {
    let text = "\
1–6, 0        change the screen
↑ ↓ or wheel  move in a list
PgUp PgDn     scroll the details
Enter, click  open what is selected
Esc           go back, clear a search
Tab           topics or messages
q             close, quit

Every action is a button at the bottom, with its key.
Work goes on when you quit.

A task goes through the steps of its workflow. The Lead
prepares it, decides on the result and answers you in
Discussion. Suggestions wait in Incoming.

Prompts & settings shows every text that models get, and
the Lead's memory. All of it can be changed.";
    let area = centered(frame, 62, text.lines().count() as u16 + 2);
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(text).block(block("Help", true)), area);
}
