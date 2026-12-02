//! The main action bar and its overflow menu share the same eligible commands.
use super::{
    ACCENT, BG, MUTED, PANEL, TEXT, button_layout, buttons, current, panel, run_label,
    stop_after_label,
};
use crate::{
    app::{Action, App, View as ScreenView},
    application::situation::Situation,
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
    fn text(self) -> String {
        match self.task {
            Some(id) => format!("#{id} [{}]", self.label),
            None => format!("[{}]", self.label),
        }
    }
}

fn available(app: &App) -> (Control, Option<Control>, Vec<Control>) {
    use Action::*;
    let [first, second] = task_completion_controls(app);
    let mut commands = match app.view {
        ScreenView::Current => current::controls(app),
        ScreenView::Queue => vec![
            (run_label(app), Run),
            ("p Pause", Pause),
            ("v Approve", Approve),
            first,
            second,
            ("a Add", Add),
            (stop_after_label(app), SetStopAfter),
            ("i Insert", Insert),
            ("e Edit", Edit),
            ("m Move", Move),
            ("b Break down", Breakdown),
            ("n Reject", Reject),
            ("c Models", Models),
            ("s Stop", Stop),
            ("T Restart", Restart),
            ("x Cancel", CancelTask),
            ("R Supersede", Supersede),
            ("o Import", Import),
            ("E Export", Export),
            ("f Filter", Filter),
            ("/ Search", Search),
            ("Esc Clear", Clear),
            ("S Stats", Stats),
            ("w Review queue", QueueReview),
        ],
        ScreenView::History => vec![
            ("p Pause", Pause),
            ("C Copy to queue", CopyToQueue),
            ("Enter Details", Inspect),
            ("V Reviews", InspectSection(4)),
            ("F Failures", InspectSection(5)),
            ("/ Search", Search),
            ("f Filter", Filter),
            ("Esc Clear", Clear),
            ("E Export", Export),
            ("S Stats", Stats),
        ],
        ScreenView::Config => {
            let mut commands = app.backend.config_controls();
            if !app.configuration.rows.is_empty() {
                commands.retain(|&(_, action)| action != Back);
                let after_recheck =
                    usize::from(commands.first().is_some_and(|&(_, action)| action == Run));
                commands.insert(after_recheck, ("Esc Back", Back));
            }
            commands.insert(0, ("p Pause", Pause));
            commands
        }
        ScreenView::About => vec![("p Pause", Pause), ("Esc Back", Back)],
        ScreenView::Projects => app.project_controls(),
    };
    if matches!(app.view, ScreenView::Current | ScreenView::Queue)
        && let Some(primary) = execution_priority(app)
    {
        commands.retain(|&(_, action)| action != primary.1);
        commands.insert(0, primary);
    }
    if app.view != ScreenView::Projects {
        commands.push(("l Events", Events));
    }
    commands.push(("d Discussion", Discussion));
    commands.extend([("? Help", Help), ("q Quit", Quit)]);
    let mut controls = commands
        .into_iter()
        .filter(|&(_, action)| offered(app, action))
        .map(|(label, action)| {
            let task = match action {
                Run | Answer | Pause | RaiseResume | Readiness | Output | Follow => app.current(),
                Approve | Reject | MarkDone | SetStopAfter | CancelTask | Supersede | Models
                | Edit | Move | Breakdown | Discussion | Inspect | InspectSection(_)
                | CopyToQueue | Stop | Restart => app.target(action),
                _ => None,
            };
            Control {
                label,
                action,
                task: task.map(|t| t.id),
            }
        });
    let primary = controls.next().expect("Help and Quit are always available");
    let mut overflow: Vec<_> = controls.collect();
    let decline = overflow
        .iter()
        .position(|control| control.action == DeclineDependency)
        .map(|position| overflow.remove(position));
    (primary, decline, overflow)
}

pub(super) fn task_completion_controls(app: &App) -> [(&'static str, Action); 2] {
    let done = ("D Mark done", Action::MarkDone);
    let details = ("Enter Details", Action::Inspect);
    if app
        .target(Action::MarkDone)
        .is_some_and(|task| !task.definition().kind.runs_ai())
    {
        [done, details]
    } else {
        [details, done]
    }
}

/// Prioritize the action that can make progress when execution needs intervention.
fn execution_priority(app: &App) -> Option<(&'static str, Action)> {
    if app.enabled(Action::RaiseResume)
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
    {
        return Some(("+ Raise and resume", Action::RaiseResume));
    }
    (app.needs_initial_setup()
        || matches!(app.current_situation, Some(Situation::Setup(_)))
        || app.current().is_some()
            && app
                .readiness
                .as_ref()
                .is_some_and(|report| report.refresh_failed))
    .then_some(("u Readiness", Action::Readiness))
}

/// Keep shortcuts' refusal messages, but omit commands that cannot act on this screen.
pub(super) fn offered(app: &App, action: Action) -> bool {
    app.enabled(action)
        && match action {
            Action::Clear => app.catalog().filter != 0 || !app.catalog().query.is_empty(),
            Action::Answer => !app.enabled(Action::Run),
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

pub fn draw_bar(frame: &mut Frame, app: &mut App, area: Rect) {
    let (primary, decline, _) = available(app);
    let more = Control {
        label: "F8 More actions",
        action: Action::MoreActions,
        task: None,
    };
    let copy = Control {
        label: "Copy",
        action: Action::Copy,
        task: None,
    };
    let copy = app.selection.text().is_some().then_some(copy);
    let controls = [primary]
        .into_iter()
        .chain(decline)
        .chain([more])
        .chain(copy);
    let mut x = area.x;
    for control in controls {
        let label = control.text();
        let rect = Rect::new(x, area.y, super::text::width(&label) as u16, 1);
        debug_assert!(rect.right() <= area.right());
        frame.render_widget(
            Paragraph::new(label).style(Style::new().fg(ACCENT).bg(PANEL)),
            rect,
        );
        let button_width = super::text::width(control.label) as u16 + 2;
        app.hits.push((
            Rect::new(rect.right() - button_width, rect.y, button_width, 1),
            control.action,
        ));
        x = rect.right() + 1;
    }
    if app.view == ScreenView::Projects && app.hub.rows.len() > 1 {
        let controls = [
            ("↑ Select", Action::BrowseProjects(KeyCode::Up)),
            ("↓ Select", Action::BrowseProjects(KeyCode::Down)),
        ];
        let (rects, _) = button_layout(&controls, area.width);
        let width = rects[1].right();
        let start = area.right() - width;
        debug_assert!(start >= x);
        buttons(
            frame,
            app,
            Rect::new(start, area.y, width, 1),
            &controls,
            false,
        );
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
    pub fn open(app: &App) -> Self {
        Self {
            controls: available(app).2,
            selected_project: selected_project(app),
            list: ListState::default().with_selected(Some(0)),
            page: 1,
            pressed: None,
        }
    }

    pub fn is_current(&self, app: &App) -> bool {
        self.selected_project == selected_project(app) && self.controls == available(app).2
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
