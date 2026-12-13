//! The main action bar and its overflow menu share the same eligible commands.
use super::{ACCENT, BG, PANEL, TEXT, current, panel, run_label, stop_after_label, text::width};
use crate::{
    app::{Action, App, EvidenceSection as Section, View as ScreenView},
    application::situation::Situation,
    presentation::Status,
};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::Rect,
    style::Style,
    widgets::{Clear, List, ListItem, Paragraph},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Control {
    label: &'static str,
    action: Action,
    task: Option<usize>,
}

impl Control {
    fn drawn_label(self, new_task: Option<usize>) -> String {
        let button = format!("[{}]", self.label);
        match new_task {
            Some(id) => format!("#{id} {button}"),
            None => button,
        }
    }

    fn bar_task(self, view: ScreenView, shown: &[usize]) -> Option<usize> {
        self.task
            .filter(|id| view != ScreenView::Current && !shown.contains(id))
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
    let add = ("a Add", Add);
    let move_task = ("m Move", Move);
    let selected = app.selected_task();
    let mut commands = if offered(app, Approve) {
        vec![
            ("v Approve", Approve),
            ("n Reject", Reject),
            edit,
            details,
            add,
            move_task,
        ]
    } else if selected.is_some_and(|task| task.status() == Status::Running) {
        vec![details, stop, add]
    } else {
        vec![
            details,
            edit,
            move_task,
            ("x Cancel", CancelTask),
            stop,
            add,
        ]
    };
    let RunControls {
        leading: run,
        alternate,
        ..
    } = run_controls(app);
    // Keep the asking task's reply visible beside its draft controls at narrow widths.
    if run.1 == Reply {
        commands.insert(0, run);
    } else {
        commands.push(run);
    }
    commands.extend(alternate);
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
        ("d Discussion", Discussion),
    ]);
    commands
}

fn available(app: &App) -> Vec<Control> {
    use Action::*;
    let mut commands = match app.view {
        ScreenView::Current => current::controls(app),
        ScreenView::Queue => queue_controls(app),
        ScreenView::History => vec![
            ("Enter Details", Inspect),
            ("! Full text", FullText),
            ("C Copy to queue", CopyToQueue),
            ("V Reviews", InspectSection(Section::Reviews.index())),
            ("F Failures", InspectSection(Section::Failures.index())),
            ("d Discussion", Discussion),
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
        ScreenView::Projects => app.project_controls(),
        ScreenView::Stats => vec![
            ("s Scope", StatsScope(!app.stats.all)),
            ("m Next page", StatsPage(app.stats.neighbour(1))),
            ("r Refresh", StatsRefresh),
            ("Esc Back", Back),
        ],
    };
    if app.view != ScreenView::Projects {
        commands.push(("l Events", Events));
    }
    commands.extend([("? Help", Help), ("q Quit", Quit)]);
    // Projects and Config place Stats after Help so it moves to More first.
    if matches!(app.view, ScreenView::Config | ScreenView::Projects) {
        commands.push(("S Stats", Stats));
    }
    if app.view == ScreenView::Projects {
        commands.push(("K Knowledge", ProjectKnowledge));
    }
    // Last, so it moves to More before any button the bar already showed.
    if app.view == ScreenView::Current {
        commands.push(("O Ask ops", AskOps));
    }
    commands
        .into_iter()
        .filter(|&(_, action)| {
            offered(app, action)
                && (app.view != ScreenView::Current || !current::has_panel_action(app, action))
        })
        .map(|(label, action)| {
            let task = match action {
                Run | Pause | RaiseResume | Readiness | Output | AskOps => app.current(),
                Reply => app.asking(),
                FullText if app.view == ScreenView::Current => app.target(action),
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

type Command = (&'static str, Action);

pub(super) struct RunControls {
    pub(super) leading: Command,
    pub(super) alternate: Option<Command>,
    /// The Pause candidate on Current, still subject to ordinary action eligibility.
    pub(super) pause: Option<Command>,
}

pub(super) fn run_controls(app: &App) -> RunControls {
    let pause = Some(("p Pause", Action::Pause));
    if app.run_shortcut() == Action::Reply {
        return RunControls {
            leading: ("r Answer", Action::Reply),
            alternate: None,
            pause,
        };
    }
    let run = (run_label(app), Action::Run);
    let raise = ("+ Raise and resume", Action::RaiseResume);
    let Some(task) = app.current().filter(|_| app.enabled(Action::RaiseResume)) else {
        return RunControls {
            leading: run,
            alternate: None,
            pause,
        };
    };
    if app
        .launch_storage_pause
        .as_ref()
        .is_some_and(|pause| pause.task == task.id as i64)
    {
        // Ordinary cleanup or an external limit change can clear a launch reserve.
        return RunControls {
            leading: raise,
            alternate: Some(run),
            pause,
        };
    }
    if task
        .attempts
        .last()
        .and_then(|attempt| attempt.resource.as_ref())
        .is_some_and(|pause| pause.repeats() && pause.proposal.is_some())
    {
        // A repeated breach with a proposed increase makes Raise and resume the only run control.
        RunControls {
            leading: raise,
            alternate: None,
            pause: None,
        }
    } else {
        RunControls {
            leading: run,
            alternate: Some(raise),
            pause,
        }
    }
}

pub(super) fn shows_readiness(app: &App) -> bool {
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
            Action::Pause => app.view == ScreenView::Current,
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

fn fit(commands: &[Control], view: ScreenView, mut remaining: usize, compact_raise: bool) -> Bar {
    // Reserve the Current output button before fitting the run controls in front of it.
    let mut output_width = commands
        .iter()
        .find(|control| control.action == Action::Output)
        .map_or(0, |control| width(&control.drawn_label(None)) + 1);
    let mut tasks = Vec::new();
    let mut visible = Vec::new();
    let mut overflow = Vec::new();
    for &control in commands {
        if control.action == Action::Output {
            output_width = 0;
        }
        let task = control.bar_task(view, &tasks);
        let button = if compact_raise && control.action == Action::RaiseResume {
            Control {
                label: "+ Raise",
                ..control
            }
        } else {
            control
        };
        let cells = width(&button.drawn_label(task)) + 1;
        if cells <= remaining.saturating_sub(output_width) {
            visible.push(button);
            tasks.extend(task);
            remaining -= cells;
        } else {
            overflow.push(control);
        }
    }
    Bar { visible, overflow }
}

fn bar(app: &App, columns: u16) -> Bar {
    let mut commands = available(app);
    let mut pinned = project_navigation(app);
    if app.view != ScreenView::Current && app.dialog.is_none() && app.selection.text().is_some() {
        pinned.push(COPY);
    }
    let pinned_width: usize = pinned.iter().map(|c| width(&c.drawn_label(None)) + 1).sum();
    // Each control budgets its trailing space, so allow one extra cell for the last one.
    let remaining = (usize::from(columns) + 1).saturating_sub(pinned_width);
    let mut partition = fit(&commands, app.view, remaining, false);
    if !partition.overflow.is_empty() {
        let remaining = remaining.saturating_sub(width(&MORE.drawn_label(None)) + 1);
        partition = fit(&commands, app.view, remaining, false);
        // Keep the capacity controls together when other Current actions compete for space.
        let capacity_controls = [
            Action::Run,
            Action::RaiseResume,
            Action::Pause,
            Action::Stop,
            Action::Output,
        ];
        let is_capacity_control = |control: &Control| capacity_controls.contains(&control.action);
        if app.view == ScreenView::Current
            && partition.overflow.iter().any(is_capacity_control)
            && capacity_controls
                .iter()
                .all(|action| commands.iter().any(|control| control.action == *action))
        {
            commands.sort_by_key(|control| !is_capacity_control(control));
            partition = fit(&commands, app.view, remaining, true);
        }
    }
    let Bar {
        mut visible,
        mut overflow,
    } = partition;

    if app.view == ScreenView::Current {
        // Current draws Details on its panel whenever it doesn't fit on the bar.
        overflow.retain(|control| control.action != Action::Inspect);
    }
    if app.view == ScreenView::Queue {
        // Keep the chosen row commands together. Add and the current task's
        // run control get space before less common commands for the selected row.
        visible.sort_by_key(|control| match control.action {
            Action::Run | Action::Reply | Action::RaiseResume | Action::Readiness => 2,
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

pub fn draw_bar(frame: &mut Frame, app: &mut App, area: Rect) -> bool {
    app.screen.action_bar = area;
    let mut details_on_bar = false;
    let mut tasks = Vec::new();
    let mut x = area.x;
    for control in bar(app, area.width).visible {
        details_on_bar |= control.action == Action::Inspect;
        let task = control.bar_task(app.view, &tasks);
        tasks.extend(task);
        let label = control.drawn_label(task);
        let cells = width(&label) as u16;
        let button_width = width(&control.drawn_label(None)) as u16;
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
    details_on_bar
}

fn selected_project(app: &App) -> Option<i64> {
    if app.view == ScreenView::Projects {
        app.hub.selected
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MenuGroup {
    Selected(usize),
    Current(usize),
    Screen,
    Ktask,
}

enum MenuRow {
    Heading(String),
    Entry {
        action: Action,
        shortcut: KeyCode,
        key_label: &'static str,
        label: &'static str,
    },
}

impl MenuRow {
    fn entry(control: Control) -> Self {
        let (key, label) = control.label.split_once(' ').expect("command has a key");
        // Enter and Esc belong to the popup itself. Use alternate keys for
        // commands that advertise them on the action bar.
        let (key_label, shortcut) = match key {
            "Enter" => ("Space", KeyCode::Char(' ')),
            "Esc" if control.action == Action::Clear => ("Del", KeyCode::Delete),
            "Esc" => ("←", KeyCode::Left),
            _ => (key, KeyCode::Char(key.chars().next().expect("shortcut"))),
        };
        Self::Entry {
            action: control.action,
            shortcut,
            key_label,
            label,
        }
    }

    fn action(&self) -> Option<Action> {
        match *self {
            Self::Entry { action, .. } => Some(action),
            Self::Heading(_) => None,
        }
    }
}

fn menu_rows(app: &App, controls: &[Control]) -> Vec<MenuRow> {
    let selected = app.selected_task().map(|task| task.id);
    let on_current = app.view == ScreenView::Current;
    let group = |control: &Control| match control.task {
        Some(id) if on_current && Some(id) == selected => MenuGroup::Current(id),
        Some(id) if on_current || Some(id) == selected => MenuGroup::Selected(id),
        Some(id) => MenuGroup::Current(id),
        None => match control.action {
            Action::Events if on_current => MenuGroup::Screen,
            Action::Stats | Action::Events | Action::Help | Action::Quit => MenuGroup::Ktask,
            _ => MenuGroup::Screen,
        },
    };
    let mut grouped = controls.to_vec();
    grouped.sort_by_key(group);
    let mut rows = Vec::new();
    for section in grouped.chunk_by(|a, b| group(a) == group(b)) {
        let heading = match group(&section[0]) {
            MenuGroup::Selected(id) => format!("Task #{id}"),
            MenuGroup::Current(id) => format!("Current #{id}"),
            MenuGroup::Screen if on_current => "Project".into(),
            MenuGroup::Screen => app.view.label().into(),
            MenuGroup::Ktask => "ktask".into(),
        };
        rows.push(MenuRow::Heading(heading));
        rows.extend(section.iter().copied().map(MenuRow::entry));
    }
    rows
}

pub(crate) struct ActionMenu {
    controls: Vec<Control>,
    selected_project: Option<i64>,
    rows: Vec<MenuRow>,
    selected: usize,
    offset: usize,
    key_column: usize,
    pub area: Rect,
    pub pressed: Option<Action>,
}

impl ActionMenu {
    pub fn open(app: &App) -> Option<Self> {
        let controls = Self::commands(app);
        if controls.is_empty() {
            return None;
        }
        let rows = menu_rows(app, &controls);
        let key_column = rows
            .iter()
            .filter_map(|row| match row {
                MenuRow::Entry { key_label, .. } => Some(width(key_label)),
                MenuRow::Heading(_) => None,
            })
            .max()
            .unwrap_or(1);
        Some(Self {
            controls,
            selected_project: selected_project(app),
            rows,
            selected: 1,
            offset: 0,
            key_column,
            area: Rect::default(),
            pressed: None,
        })
    }

    pub fn is_current(&self, app: &App) -> bool {
        self.selected_project == selected_project(app) && self.controls == Self::commands(app)
    }

    fn commands(app: &App) -> Vec<Control> {
        let bar = bar(app, app.action_bar.width);
        let mut controls = bar.overflow;
        if !controls.is_empty()
            && let Some(approve) = bar
                .visible
                .into_iter()
                .find(|c| c.action == Action::Approve)
        {
            controls.insert(0, approve);
        }
        controls
    }

    pub fn layout(&mut self, bounds: Rect) -> Rect {
        let cols = self
            .rows
            .iter()
            .map(|row| match row {
                MenuRow::Heading(title) => width(title) + 2,
                MenuRow::Entry { label, .. } => self.key_column + width(label) + 5,
            })
            .max()
            .unwrap_or(0)
            .max(width(" More actions "));
        let cols = (cols as u16 + 2).min(bounds.width);
        let height = (self.rows.len() as u16 + 2).min(bounds.height);
        self.area = Rect::new(
            bounds.right() - cols,
            bounds.bottom() - height,
            cols,
            height,
        );
        self.area
    }

    fn page(&self) -> usize {
        usize::from(self.area.height.saturating_sub(2)).max(1)
    }

    fn page_end(&self, start: usize) -> usize {
        // A page starting inside a group reserves one row for its heading.
        let pinned = usize::from(self.rows[start].action().is_some());
        (start + self.page() - pinned).min(self.rows.len())
    }

    fn page_start_for(&self, row: usize) -> usize {
        let start = (row + 1).saturating_sub(self.page());
        start + usize::from(row >= self.page_end(start))
    }

    fn last_page_start(&self) -> usize {
        self.page_start_for(self.rows.len() - 1)
    }

    fn reveal_selection(&mut self) {
        let previous = self.selected - 1;
        let top = if matches!(self.rows[previous], MenuRow::Heading(_)) {
            previous
        } else {
            self.selected
        };
        self.offset = self
            .offset
            .min(top)
            .max(self.page_start_for(self.selected))
            .min(self.last_page_start());
    }

    fn select_from(&mut self, row: usize, forward: bool) {
        // The first row is a heading. The next and last rows are always entries.
        let last = self.rows.len() - 1;
        let row = row.clamp(1, last);
        self.selected = if forward {
            (row..=last).find(|&i| self.rows[i].action().is_some())
        } else {
            (1..=row).rev().find(|&i| self.rows[i].action().is_some())
        }
        .expect("menu has an entry in this direction");
    }

    pub fn scroll(&mut self, delta: isize) {
        self.offset = self
            .offset
            .saturating_add_signed(delta)
            .min(self.last_page_start());
        let end = self.page_end(self.offset);
        if self.selected < self.offset {
            self.select_from(self.offset, true);
        } else if self.selected >= end {
            self.select_from(end - 1, false);
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if !KeyModifiers::SHIFT.contains(key.modifiers) {
            return None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::F(8) => return Some(Action::Cancel),
            KeyCode::Enter => return self.rows[self.selected].action(),
            _ => {}
        }
        for row in &self.rows {
            if let MenuRow::Entry {
                shortcut, action, ..
            } = *row
                && shortcut == key.code
            {
                return Some(action);
            }
        }
        let delta = match key.code {
            KeyCode::Down => 1,
            KeyCode::Up => -1,
            KeyCode::PageDown => self.page() as isize,
            KeyCode::PageUp => -(self.page() as isize),
            KeyCode::Home => isize::MIN,
            KeyCode::End => isize::MAX,
            _ => return None,
        };
        self.select_from(self.selected.saturating_add_signed(delta), delta > 0);
        None
    }
}

pub fn draw_menu(frame: &mut Frame, app: &mut App) {
    // A visible Queue row can also be clicked to select it and dismiss the popup.
    let queue = app.view == ScreenView::Queue;
    app.hits.retain(|(_, action)| {
        *action == Action::MoreActions || (queue && matches!(action, Action::Select(_)))
    });
    let screen = &mut app.screen;
    let menu = screen.action_menu.as_mut().expect("menu is open");
    menu.reveal_selection();
    let end = menu.page_end(menu.offset);
    let mut block = panel(" More actions ");
    if menu.page() < menu.rows.len() {
        let count_entries = |rows: &[MenuRow]| rows.iter().filter_map(MenuRow::action).count();
        let first = count_entries(&menu.rows[..menu.offset]) + 1;
        let last = count_entries(&menu.rows[..end]);
        block = block.title_bottom(format!(" {first}–{last} of {} ", menu.controls.len()));
    }
    frame.render_widget(Clear, menu.area);
    let list = block.inner(menu.area);
    frame.render_widget(block, menu.area);
    let heading = if matches!(menu.rows[menu.offset], MenuRow::Entry { .. }) {
        menu.rows[..menu.offset]
            .iter()
            .rposition(|row| matches!(row, MenuRow::Heading(_)))
    } else {
        None
    };
    let items = heading
        .into_iter()
        .chain(menu.offset..end)
        .enumerate()
        .map(|(index, row)| match menu.rows[row] {
            MenuRow::Heading(ref title) => {
                ListItem::new(format!(" {title}")).style(Style::new().fg(ACCENT).bold())
            }
            MenuRow::Entry {
                action,
                key_label,
                label,
                ..
            } => {
                screen.hits.push((
                    Rect::new(list.x, list.y + index as u16, list.width, 1),
                    action,
                ));
                let selected = row == menu.selected;
                let cursor = if selected { "› " } else { "  " };
                let mut item = ListItem::new(format!(
                    "{cursor}{key_label:<column$}  {label}",
                    column = menu.key_column
                ));
                if selected {
                    item = item.style(Style::new().fg(BG).bg(ACCENT).bold());
                }
                item
            }
        });
    frame.render_widget(
        List::new(items).style(Style::new().fg(TEXT).bg(PANEL)),
        list,
    );
}
