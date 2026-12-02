//! The main action bar and its overflow menu share the same eligible commands.
use super::{
    ACCENT, BG, MUTED, PANEL, TEXT, current, panel, run_label, stop_after_label, text::width,
};
use crate::{
    app::{Action, App, EvidenceSection as Section, View as ScreenView},
    application::situation::Situation,
    presentation::Status,
};
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::{Constraint, Layout, Rect},
    style::Style,
    widgets::{Clear, List, ListItem, ListState, Paragraph},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Control {
    label: &'static str,
    action: Action,
    task: Option<usize>,
}

impl Control {
    fn button(self) -> String {
        format!("[{}]", self.label)
    }

    fn text(self) -> String {
        match self.task {
            Some(id) => format!("#{id} {}", self.button()),
            None => self.button(),
        }
    }
}

const MORE: Control = Control {
    label: "F8 More",
    action: Action::MoreActions,
    task: None,
};
const COPY: Control = Control {
    label: "Copy",
    action: Action::Copy,
    task: None,
};

fn project_navigation(app: &App) -> Vec<Control> {
    if app.view != ScreenView::Projects || app.hub.rows.len() <= 1 {
        return Vec::new();
    }
    [
        ("↑ Select", Action::BrowseProjects(KeyCode::Up)),
        ("↓ Select", Action::BrowseProjects(KeyCode::Down)),
    ]
    .into_iter()
    .map(|(label, action)| Control {
        label,
        action,
        task: None,
    })
    .collect()
}

fn queue_controls(app: &App) -> Vec<(&'static str, Action)> {
    use Action::*;
    let details = ("Enter Details", Inspect);
    let edit = ("e Edit", Edit);
    let stop = ("s Stop", Stop);
    let selected = app.selected_task();
    let mut commands = if offered(app, Approve) {
        vec![("v Approve", Approve), ("n Reject", Reject), edit, details]
    } else if selected.is_some_and(|task| task.status() == Status::Running) {
        vec![details, stop]
    } else {
        vec![
            details,
            edit,
            ("m Move", Move),
            ("x Cancel", CancelTask),
            stop,
        ]
    };
    commands.push(("a Add", Add));
    if raise_is_preferred(app) {
        commands.push(("+ Raise and resume", RaiseResume));
        if app.launch_storage_pause.is_some() {
            commands.push((run_label(app), Run));
        }
    } else {
        commands.push((run_label(app), Run));
    }
    if shows_readiness(app) {
        commands.push(("u Readiness", Readiness));
    }
    commands.extend([
        ("D Mark done", MarkDone),
        (stop_after_label(app), SetStopAfter),
        ("i Insert", Insert),
        ("c Models", Models),
        ("b Break down", Breakdown),
        ("T Restart", Restart),
        ("R Supersede", Supersede),
        ("/ Search", Search),
        ("f Filter", Filter),
        ("Esc Clear", Clear),
        ("o Import", Import),
        ("E Export", Export),
        ("S Stats", Stats),
        ("w Review queue", QueueReview),
    ]);
    commands
}

fn available(app: &App) -> Vec<Control> {
    use Action::*;
    let mut commands = match app.view {
        ScreenView::Current => {
            let mut commands = current::controls(app);
            if raise_is_preferred(app) {
                let launch_wait = app.launch_storage_pause.is_some();
                commands.retain(|&(_, action)| action != Run && (launch_wait || action != Pause));
                commands.insert(0, ("+ Raise and resume", RaiseResume));
                // Launch storage can become available from ordinary cleanup or an external
                // limit change. Run rechecks that capacity without raising the limit.
                if launch_wait {
                    commands.push((run_label(app), Run));
                }
            } else if shows_readiness(app) {
                commands.retain(|&(_, action)| action != Readiness);
                commands.insert(0, ("u Readiness", Readiness));
            }
            commands
        }
        ScreenView::Queue => queue_controls(app),
        ScreenView::History => vec![
            ("Enter Details", Inspect),
            ("C Copy to queue", CopyToQueue),
            ("V Reviews", InspectSection(Section::Reviews.index())),
            ("F Failures", InspectSection(Section::Failures.index())),
            ("/ Search", Search),
            ("f Filter", Filter),
            ("Esc Clear", Clear),
            ("E Export", Export),
            ("S Stats", Stats),
        ],
        ScreenView::Config => {
            let mut commands = app.backend.config_controls();
            if app.configuration.selected().is_some() {
                commands.insert(0, ("Enter Edit", ConfigOpen));
            }
            commands
        }
        ScreenView::About => vec![("Esc Back", Back)],
        ScreenView::Projects => app.project_controls(),
    };
    commands.push(("d Discussion", Discussion));
    if app.view != ScreenView::Projects {
        commands.push(("l Events", Events));
    }
    commands.extend([("? Help", Help), ("q Quit", Quit)]);
    commands
        .into_iter()
        .filter(|&(_, action)| offered(app, action))
        .map(|(label, action)| {
            let task = match action {
                Run | Answer | Pause | RaiseResume | Readiness | Output | Follow
                | DeclineDependency => app.current(),
                Approve | Reject | MarkDone | SetStopAfter | CancelTask | Supersede | Models
                | Edit | Move | Breakdown | Discussion | Inspect | InspectSection(_)
                | CopyToQueue | Stop | Restart | Workflow => app.target(action),
                _ => None,
            };
            Control {
                label,
                action,
                task: task.map(|t| t.id),
            }
        })
        .collect()
}

/// A repeat or a launch reserve can be resolved by raising the limit.
fn raise_is_preferred(app: &App) -> bool {
    app.enabled(Action::RaiseResume)
        && app.current().is_some_and(|task| {
            match app
                .launch_storage_pause
                .as_ref()
                .filter(|pause| pause.task == task.id as i64)
            {
                Some(pause) => pause.can_raise(),
                None => task
                    .attempts
                    .last()
                    .and_then(|attempt| attempt.resource.as_ref())
                    .is_some_and(|pause| pause.repeats() && pause.proposal.is_some()),
            }
        })
}

fn shows_readiness(app: &App) -> bool {
    app.needs_initial_setup()
        || matches!(app.current_situation, Some(Situation::Setup(_)))
        || app.current().is_some()
            && app
                .readiness
                .as_ref()
                .is_some_and(|report| report.refresh_failed)
}

/// Keep shortcuts' refusal messages, but omit commands that cannot act on this screen.
pub(super) fn offered(app: &App, action: Action) -> bool {
    app.enabled(action)
        && match action {
            Action::Clear => app.catalog().filter != 0 || !app.catalog().query.is_empty(),
            Action::Answer => !app.enabled(Action::Run),
            Action::Run if app.view == ScreenView::Queue => !app.enabled(Action::Pause),
            Action::Pause => app.view == ScreenView::Current,
            Action::Follow => app.enabled(Action::Output) && !app.follow,
            Action::OpenProject => app
                .hub
                .selected_row()
                .is_some_and(|row| row.project.root.is_dir()),
            Action::MoveProject => app.hub.selected_row().is_some_and(|row| !row.runner_alive),
            Action::DeleteProject => app
                .hub
                .selected_row()
                .is_some_and(|row| !row.runner_alive && Some(row.project.id) != app.hub.active),
            _ => true,
        }
}

/// The bar and popup use the same partition, measured in terminal cells.
struct Bar {
    visible: Vec<Control>,
    overflow: Vec<Control>,
}

impl Control {
    fn new_task(self, shown: &[usize]) -> Option<usize> {
        self.task.filter(|id| !shown.contains(id))
    }

    fn cells(self, new_task: Option<usize>) -> usize {
        let prefix = new_task.map_or(0, |id| format!("#{id} ").len());
        // Include one space after each button. The caller budgets one extra cell for the last one.
        prefix + width(self.label) + 3
    }
}

fn bar(app: &App, columns: u16) -> Bar {
    let commands = available(app);
    let mut pinned = project_navigation(app);
    if app.dialog.is_none() && app.selection.text().is_some() {
        pinned.push(COPY);
    }
    let mut tasks = Vec::new();
    let pinned_width: usize = pinned.iter().map(|c| c.cells(None)).sum();
    let all_width: usize = commands
        .iter()
        .map(|&control| {
            let task = control.new_task(&tasks);
            tasks.extend(task);
            control.cells(task)
        })
        .sum();
    let mut remaining = usize::from(columns) + 1;
    let mut overflow = Vec::new();
    let mut visible = Vec::new();
    if all_width + pinned_width <= remaining {
        visible = commands;
    } else {
        tasks.clear();
        remaining = remaining.saturating_sub(pinned_width + MORE.cells(None));
        for control in commands {
            let task = control.new_task(&tasks);
            let cells = control.cells(task);
            if cells <= remaining {
                visible.push(control);
                tasks.extend(task);
                remaining -= cells;
            } else {
                overflow.push(control);
            }
        }
    }

    if app.view == ScreenView::Queue {
        // Keep the chosen row commands together. Add and the current task's
        // run control get space before less common commands for the selected row.
        visible.sort_by_key(|control| match control.action {
            Action::Run | Action::RaiseResume | Action::Readiness => 2,
            _ if control.task.is_some() => 0,
            Action::Add => 1,
            _ => 3,
        });
    }
    visible.extend(pinned);
    if !overflow.is_empty() {
        visible.push(MORE);
    }
    Bar { visible, overflow }
}

pub fn draw_bar(frame: &mut Frame, app: &mut App, area: Rect) {
    if app.action_bar.width != area.width {
        app.screen.action_menu = None;
    }
    app.screen.action_bar = area;
    let mut tasks = Vec::new();
    let mut x = area.x;
    for control in bar(app, area.width).visible {
        let task = control.new_task(&tasks);
        tasks.extend(task);
        let cells = control.cells(task) as u16 - 1;
        let button_width = (control.cells(None) - 1) as u16;
        let label = if task.is_some() {
            control.text()
        } else {
            control.button()
        };
        let rect = Rect::new(x, area.y, cells, 1);
        debug_assert!(rect.right() <= area.right());
        frame.render_widget(
            Paragraph::new(label).style(Style::new().fg(ACCENT).bg(PANEL)),
            rect,
        );
        app.hits.push((
            Rect::new(rect.right() - button_width, rect.y, button_width, 1),
            control.action,
        ));
        x = rect.right() + 1;
    }
}

fn selected_project(app: &App) -> Option<i64> {
    if app.view == ScreenView::Projects {
        app.hub.selected
    } else {
        None
    }
}

pub(crate) struct ActionMenu {
    controls: Vec<Control>,
    selected_project: Option<i64>,
    list: ListState,
    page: usize,
    pub pressed: Option<Action>,
}

impl ActionMenu {
    pub fn open(app: &App) -> Option<Self> {
        let controls = bar(app, app.action_bar.width).overflow;
        (!controls.is_empty()).then_some(Self {
            controls,
            selected_project: selected_project(app),
            list: ListState::default().with_selected(Some(0)),
            page: 1,
            pressed: None,
        })
    }

    pub fn is_current(&self, app: &App) -> bool {
        self.selected_project == selected_project(app)
            && self.controls == bar(app, app.action_bar.width).overflow
    }

    pub fn navigate(&mut self, delta: isize) {
        let position = self
            .list
            .selected()
            .unwrap_or(0)
            .saturating_add_signed(delta)
            .min(self.controls.len().saturating_sub(1));
        self.list.select(Some(position));
    }

    pub fn scroll(&mut self, delta: isize) {
        let offset = self.list.offset();
        let next = offset
            .saturating_add_signed(delta)
            .min(self.controls.len().saturating_sub(self.page));
        let position = self.list.selected().unwrap_or(offset);
        self.list.select(Some(
            position.clamp(next, next + self.page.saturating_sub(1)),
        ));
        *self.list.offset_mut() = next;
    }

    pub fn key(&mut self, key: KeyCode) -> Option<Action> {
        match key {
            KeyCode::Down | KeyCode::Char('j') => self.navigate(1),
            KeyCode::Up | KeyCode::Char('k') => self.navigate(-1),
            KeyCode::PageDown => self.navigate(self.page as isize),
            KeyCode::PageUp => self.navigate(-(self.page as isize)),
            KeyCode::Home => self.navigate(isize::MIN),
            KeyCode::End => self.navigate(isize::MAX),
            KeyCode::Enter => return self.list.selected().map(|i| self.controls[i].action),
            KeyCode::Esc | KeyCode::F(8) => return Some(Action::Cancel),
            _ => {}
        }
        None
    }
}

pub fn draw_menu(frame: &mut Frame, app: &mut App, area: Rect) {
    // The action bar remains visible. The popup owns input until closed.
    app.hits
        .retain(|(_, action)| *action == Action::MoreActions);
    app.hits.insert(0, (frame.area(), Action::Cancel));
    let menu = app.screen.action_menu.as_mut().expect("menu is open");
    frame.render_widget(Clear, area);
    let block = panel(" More actions ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [list, hint] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    menu.page = list.height as usize;
    let entries = menu
        .controls
        .iter()
        .map(|control| ListItem::new(control.text()));
    frame.render_stateful_widget(
        List::new(entries)
            .style(Style::new().fg(TEXT).bg(PANEL))
            .highlight_symbol("› ")
            .highlight_style(Style::new().fg(BG).bg(ACCENT).bold()),
        list,
        &mut menu.list,
    );
    let end = (menu.list.offset() + menu.page).min(menu.controls.len());
    for (row, control) in menu.controls[menu.list.offset()..end].iter().enumerate() {
        app.screen.hits.push((
            Rect::new(list.x, list.y + row as u16, list.width, 1),
            control.action,
        ));
    }
    frame.render_widget(
        Paragraph::new(format!(
            " ↑↓ or scroll · Enter choose · Esc close   {}–{} of {}",
            menu.list.offset() + 1,
            end,
            menu.controls.len()
        ))
        .style(Style::new().fg(MUTED).bg(PANEL)),
        hint,
    );
}
