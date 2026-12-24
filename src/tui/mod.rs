//! The screens. Keys and mouse lead to the same `Action`, and every change goes through the
//! functions the command line uses.
mod data;
mod view;

use crate::{
    cli,
    db::{Db, Task},
    engine,
    files::{self, Home, Project},
    shutdown::{self, Entry},
    text, transfer,
};
use anyhow::{Context, Result, bail};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use data::{Card, Data, Viewer};
use ratatui::layout::{Position, Rect};
use std::{
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Current,
    Queue,
    Incoming,
    History,
    Discussion,
    Prompts,
    Projects,
}

pub const SCREENS: [(char, &str, Screen); 7] = [
    ('1', "Current", Screen::Current),
    ('2', "Queue", Screen::Queue),
    ('3', "Incoming", Screen::Incoming),
    ('4', "History", Screen::History),
    ('5', "Discussion", Screen::Discussion),
    ('9', "Settings", Screen::Prompts),
    ('0', "Projects", Screen::Projects),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Go(Screen),
    Select(usize),
    SelectMessage(usize),
    Open,
    Back,
    Run,
    CheckLimit,
    Pause,
    Stop,
    Add,
    AddPrepared,
    Edit,
    Promote,
    Demote,
    Cancel,
    Retry,
    ApproveChange,
    Earlier,
    Later,
    StopAfter,
    Done,
    Accept,
    Reject,
    Discuss,
    Write,
    NewTopic,
    /// Show only the topics of the selected topic's task, or all of them again.
    Narrow,
    EditMessage,
    DeleteMessage,
    MessageToTopic,
    RenameTopic,
    DeleteTopic,
    ShowSummary,
    DiscardSummary,
    Log,
    Sent,
    Follow,
    EditFile,
    EditHere,
    ResetFile,
    ShowBuiltIn,
    TakenIn,
    Search,
    Compare,
    AddProject,
    RemoveProject,
    ExportProject,
    ImportProject,
    Confirm,
    Dismiss,
    Help,
    Quit,
}

/// What the text in an input dialog is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Purpose {
    Message(i64),
    EditMessage(i64),
    NewTopic(Option<i64>),
    TopicFrom(i64),
    RenameTopic(i64),
    CancelTask(i64),
    MarkDone(i64),
    Search,
    AddProject,
    RemoveProject,
    ExportProject,
    ImportProject,
    /// The archive; the typed text is the repository's folder.
    ImportInto(String),
    DeleteTopic(i64),
    DeleteMessage(i64),
}

impl Purpose {
    /// The typed text is the owner's own words, not a name or a path to find something.
    fn is_writing(&self) -> bool {
        match self {
            Self::Message(_)
            | Self::EditMessage(_)
            | Self::NewTopic(_)
            | Self::TopicFrom(_)
            | Self::RenameTopic(_)
            | Self::CancelTask(_)
            | Self::MarkDone(_) => true,
            Self::Search
            | Self::AddProject
            | Self::RemoveProject
            | Self::ExportProject
            | Self::ImportProject
            | Self::ImportInto(_)
            | Self::DeleteTopic(_)
            | Self::DeleteMessage(_) => false,
        }
    }
}

#[derive(Clone)]
pub struct Dialog {
    pub title: String,
    pub text: String,
    /// The cursor's place in `text`, in bytes.
    pub at: usize,
    pub purpose: Purpose,
    /// The project that it was opened for, if it is about one.
    pub project: Option<String>,
    /// How far down a long refusal is read, and how many of its rows are in sight.
    pub scroll: usize,
    pub page: usize,
}

impl Dialog {
    /// Questions that need a yes, not a text.
    pub fn confirms(&self) -> bool {
        matches!(
            self.purpose,
            Purpose::DeleteTopic(_) | Purpose::DeleteMessage(_)
        )
    }

    fn insert(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.at, &text);
        self.at += text.len();
    }

    fn step(&mut self, forward: bool) {
        self.at = if forward {
            self.text[self.at..]
                .chars()
                .next()
                .map_or(self.at, |c| self.at + c.len_utf8())
        } else {
            self.text[..self.at]
                .chars()
                .next_back()
                .map_or(0, |c| self.at - c.len_utf8())
        };
    }
}

/// One list with its selection, first visible row and filter; each screen keeps its own.
#[derive(Clone, Debug, Default)]
pub struct List {
    pub selected: usize,
    pub top: usize,
    pub filter: String,
    /// How far the details beside the list are scrolled.
    pub detail: usize,
    /// In Settings, which has two texts for a file, the file and how far the one
    /// that is not shown is scrolled.
    pub other_detail: (String, usize),
}

/// A Mark done runs with its own database connection. The screen's shutdown entry
/// stays alive until this worker and the Git commands it uses have ended.
struct Delivery {
    project: String,
    task: i64,
    worker: JoinHandle<Result<Option<String>>>,
    dialog: Dialog,
    /// What the task was when Mark done was chosen.
    state: String,
}

/// Where a Mark done that is still running has got to.
enum Progress {
    Delivering,
    /// The changes are published; only the end of the work is left.
    Delivered,
    CleaningUp,
}

fn task_of(dialog: &Dialog) -> i64 {
    match dialog.purpose {
        Purpose::MarkDone(task) => task,
        _ => 0,
    }
}

/// A Mark done that was refused, from the refusal until it ends: when Mark done is tried again,
/// when the owner discards it, or when its task is no longer as it was.
struct Refusal {
    /// The reason that was typed, to try again with, and the refusal's scroll.
    dialog: Dialog,
    message: String,
    state: String,
    /// The owner has read it once.
    seen: bool,
}

impl Refusal {
    fn is_for(&self, project: &str, task: i64) -> bool {
        self.dialog.project.as_deref() == Some(project)
            && self.dialog.purpose == Purpose::MarkDone(task)
    }
}

impl Delivery {
    fn progress(&self, now: Progress) -> String {
        let what = match now {
            Progress::Delivering => "Marking done and delivering any changes…",
            Progress::Delivered => "Marked as done and its changes are delivered.",
            Progress::CleaningUp => "Marked as done and its changes are delivered. Cleaning up…",
        };
        format!("{} #{}: {what}", self.project, self.task)
    }

    fn finish(self) -> (String, Option<Refusal>) {
        let (what, refused) = match self.worker.join() {
            Ok(Ok(Some(commit))) => (
                format!("Marked as done. Changes delivered as {commit}."),
                false,
            ),
            Ok(Ok(None)) => ("Marked as done.".into(), false),
            Ok(Err(error)) => (format!("Mark done failed: {error:#}"), true),
            Err(_) => (
                "Mark done ended unexpectedly. Check the task before trying again.".into(),
                true,
            ),
        };
        let message = format!("{} #{}: {what}", self.project, self.task);
        let refusal = refused.then(|| Refusal {
            dialog: self.dialog,
            message: message.clone(),
            state: self.state,
            seen: false,
        });
        (message, refusal)
    }
}

pub struct App {
    pub home: Home,
    pub cards: Vec<Card>,
    pub open: Option<usize>,
    pub screen: Screen,
    lists: [List; SCREENS.len()],
    pub data: Data,
    /// A task opened from Queue or History, shown with the layout of Current.
    pub looked_at: Option<(i64, Screen)>,
    pub viewer: Option<Viewer>,
    pub message: usize,
    pub message_offset: usize,
    /// The last frame's scroll limit for each message, in wrapped lines.
    pub message_limits: Vec<usize>,
    pub on_messages: bool,
    pub show_summary: bool,
    pub show_builtin: Option<String>,
    /// Discussion shows only the topics of this task.
    pub talk_about: Option<i64>,
    /// The selected topic, so that the selection stays on it when topics are added.
    pub at_topic: Option<i64>,
    /// The topic Discussion showed at the last reload, with its newest message then.
    shown_topic: Option<(i64, Option<i64>)>,
    pub compare: usize,
    pub dialog: Option<Dialog>,
    pub help: bool,
    pub notice: String,
    deliveries: Vec<Delivery>,
    refused_deliveries: Vec<Refusal>,
    /// The refusal of this project's task that is being read, in a box that does not type.
    reading: Option<(String, i64)>,
    pub delivery_result: String,
    /// Why each project that is missing from the list cannot be opened.
    pub unusable: Vec<String>,
    /// A task document that could not be read, with the end of its file's name; the next
    /// edit continues with it.
    draft: Option<(Option<i64>, String, String)>,
    /// Where the last frame put things that can be clicked or scrolled.
    pub hits: Vec<(Rect, Action)>,
    pub list_area: Rect,
    pub detail_area: Rect,
    pub quit: bool,
    /// What the owner has to know after a shutdown closed the screens.
    parting: Vec<String>,
    /// Tells a shutdown which project is open here. The last one, so that it outlives `cards`.
    entry: Entry,
}

pub fn open(home: Home, project: Option<Project>, entry: Entry) -> Result<()> {
    let mut app = App::new(home, project, entry)?;
    let mut terminal = ratatui::init();
    crossterm::execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    let result = app.run(&mut terminal);
    crossterm::execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    )
    .ok();
    ratatui::restore();
    // A quit or terminal error must not abandon a delivery or its Git helpers.
    for delivery in std::mem::take(&mut app.deliveries) {
        println!("{}", app.progress(&delivery));
        let (message, refused) = delivery.finish();
        println!("{message}");
        app.refused_deliveries.extend(refused);
    }
    if shutdown::asked(&app.home) {
        println!("The screens were closed by `ktask-mk4 shutdown`.");
        app.keep_unsent();
        for text in &app.parting {
            println!("{text}");
        }
    }
    result
}

impl App {
    fn new(home: Home, project: Option<Project>, entry: Entry) -> Result<Self> {
        let mut app = Self {
            home,
            entry,
            parting: Vec::new(),
            cards: Vec::new(),
            open: None,
            screen: Screen::Projects,
            lists: Default::default(),
            data: Data::default(),
            looked_at: None,
            viewer: None,
            message: 0,
            message_offset: 0,
            message_limits: Vec::new(),
            on_messages: false,
            show_summary: false,
            show_builtin: None,
            talk_about: None,
            at_topic: None,
            shown_topic: None,
            compare: 0,
            dialog: None,
            help: false,
            notice: String::new(),
            deliveries: Vec::new(),
            refused_deliveries: Vec::new(),
            reading: None,
            delivery_result: String::new(),
            unusable: Vec::new(),
            draft: None,
            hits: Vec::new(),
            list_area: Rect::default(),
            detail_area: Rect::default(),
            quit: false,
        };
        app.load_projects()?;
        // The project of this folder, or else the one that was open last: every screen works
        // from the start.
        let last = std::fs::read_to_string(app.last_project()).unwrap_or_default();
        let named = |name: &str| app.cards.iter().position(|c| c.project.name == name);
        let here = project.and_then(|p| named(&p.name));
        if here.is_some() {
            app.screen = Screen::Current;
        }
        app.lists[6].selected = here.or(named(last.trim())).unwrap_or(0);
        app.open_selected();
        app.refresh(true)?;
        Ok(app)
    }

    fn run(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        let mut looked = Instant::now();
        let mut draw = true;
        while !self.quit && !shutdown::asked(&self.home) {
            if self.finish_deliveries() {
                self.refresh(true)?;
                draw = true;
            }
            if draw {
                // The terminal shows the frame at once, never half of it.
                crossterm::execute!(std::io::stdout(), BeginSynchronizedUpdate)?;
                terminal.draw(|frame| view::draw(self, frame))?;
                crossterm::execute!(std::io::stdout(), EndSynchronizedUpdate)?;
            }
            draw = false;
            if event::poll(Duration::from_millis(250))? {
                // Take everything that waits, so a burst of events costs one frame.
                loop {
                    self.handle(event::read()?, terminal);
                    if self.quit || !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
                self.refresh(true)?;
                draw = true;
            } else if looked.elapsed() >= Duration::from_millis(500) {
                looked = Instant::now();
                draw = self.refresh(false)?;
            }
        }
        Ok(())
    }

    fn handle(&mut self, event: Event, terminal: &mut ratatui::DefaultTerminal) {
        let action = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.key(key.code, key.modifiers)
            }
            Event::Paste(text) => {
                if let Some(dialog) = &mut self.dialog {
                    dialog.insert(&text);
                }
                None
            }
            Event::Mouse(mouse) => {
                let at = Position::new(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        // The last one drawn lies on top.
                        self.hits
                            .iter()
                            .rev()
                            .find(|(area, _)| area.contains(at))
                            .map(|h| h.1)
                    }
                    MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                        let down = mouse.kind == MouseEventKind::ScrollDown;
                        self.wheel(down, at);
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(action) = action {
            // A click beside a dialog must not act on what lies behind it or clear a refusal.
            if self.dialog.is_some() && !matches!(action, Action::Confirm | Action::Dismiss) {
                return;
            }
            self.notice.clear();
            if self.dialog.is_none() {
                self.delivery_result.clear();
            }
            if let Err(error) = self.act(action, terminal) {
                self.notice = format!("{error:#}");
                if shutdown::asked(&self.home) {
                    self.parting.push(self.notice.clone());
                }
            }
        }
    }

    /// Writes what the owner had typed but not sent, and a task that still has to be corrected,
    /// to files.
    fn keep_unsent(&mut self) {
        let dialogs = self
            .dialog
            .take()
            .into_iter()
            .chain(
                std::mem::take(&mut self.refused_deliveries)
                    .into_iter()
                    .map(|refusal| refusal.dialog),
            )
            .filter(|d| d.purpose.is_writing())
            .map(|d| (d.title, d.text, d.project));
        let draft = self.draft.take().map(|(id, _, text)| {
            let task = id.map_or("a new task".into(), |id| format!("#{id}"));
            (format!("Text of {task}"), text, None)
        });
        let dir = self
            .card()
            .map_or(self.home.0.clone(), |c| c.project.dir.clone());
        for (number, (title, text, project)) in dialogs.chain(draft).enumerate() {
            if text.trim().is_empty() {
                continue;
            }
            let folder = project
                .map(|name| self.home.0.join("projects").join(name))
                .filter(|folder| folder.is_dir())
                .unwrap_or_else(|| dir.clone());
            let file = folder.join(format!(
                "unsent-{}-{}-{number}.md",
                crate::db::now(),
                std::process::id()
            ));
            self.parting.push(match std::fs::write(&file, &text) {
                Ok(()) => format!("{title}: not sent or saved. It is in {}.", file.display()),
                Err(_) => format!("{title}: not sent or saved:\n{text}"),
            });
        }
    }

    fn last_project(&self) -> std::path::PathBuf {
        self.home.0.join("last-project")
    }

    /// Makes the project selected in the list of projects the one all screens show.
    fn open_selected(&mut self) {
        let selected = self.lists[6].selected;
        if selected >= self.cards.len() || self.open == Some(selected) {
            return;
        }
        self.open = Some(selected);
        for list in &mut self.lists[..6] {
            *list = List::default();
        }
        self.draft = None;
        self.talk_about = None;
        self.at_topic = None;
        let name = &self.cards[selected].project.name;
        self.entry.about(Some(name)).ok();
        // Only a convenience for the next start.
        std::fs::write(self.last_project(), name).ok();
    }

    pub fn list(&self) -> &List {
        &self.lists[self.index()]
    }

    pub fn list_mut(&mut self) -> &mut List {
        let index = self.index();
        &mut self.lists[index]
    }

    fn index(&self) -> usize {
        SCREENS.iter().position(|s| s.2 == self.screen).unwrap_or(0)
    }

    /// Changes between a file's text in use and the built-in one. Each keeps its own place.
    fn show_built_in(&mut self, file: Option<String>) {
        if self.show_builtin.is_some() != file.is_some() {
            let list = self.list_mut();
            std::mem::swap(&mut list.detail, &mut list.other_detail.1);
        }
        self.show_builtin = file;
    }

    /// The pane under the pointer moves; anywhere else, the one that has the focus.
    fn wheel(&mut self, down: bool, at: Position) {
        // A dialog lies over the lists: the wheel reads what it says.
        if let Some(at) = self.reading_index() {
            let refusal = &mut self.refused_deliveries[at].dialog;
            refusal.scroll = refusal
                .scroll
                .saturating_add_signed(if down { 1 } else { -1 });
            return;
        }
        if let Some(dialog) = &mut self.dialog {
            dialog.scroll = dialog
                .scroll
                .saturating_add_signed(if down { 1 } else { -1 });
            return;
        }
        let step = |value: &mut usize, by: usize| {
            *value = if down {
                value.saturating_add(by)
            } else {
                value.saturating_sub(by)
            }
        };
        let by = if down { 1 } else { -1 };
        if let Some(viewer) = &mut self.viewer {
            viewer.follow = false;
            step(&mut viewer.top, 3);
        } else if self.detail_area.contains(at) {
            // Beside the list are the messages in Discussion, elsewhere the details.
            if self.screen == Screen::Discussion && !self.show_summary {
                self.select_message_by(by);
            } else {
                step(&mut self.list_mut().detail, 3);
            }
        } else if self.list_area.contains(at) {
            self.select_row_by(by);
        } else {
            self.select_by(by);
        }
    }

    /// Moves in the pane that has the focus.
    fn select_by(&mut self, by: isize) {
        if self.screen == Screen::Discussion && self.show_summary && self.on_messages {
            let detail = &mut self.list_mut().detail;
            *detail = detail.saturating_add_signed(by);
        } else if self.screen == Screen::Discussion && self.on_messages {
            self.select_message_by(by);
        } else {
            self.select_row_by(by);
        }
    }

    fn select_message_by(&mut self, by: isize) {
        let limit = |index| self.message_limits.get(index).copied().unwrap_or(0);
        let end = limit(self.message);
        if by == 1 && self.message_offset < end {
            self.message_offset += 1;
        } else if by == -1 && self.message_offset > 0 {
            self.message_offset -= 1;
        } else {
            let last = self.data.messages.len().saturating_sub(1);
            let selected = self.message.saturating_add_signed(by).min(last);
            if selected != self.message || by != 1 && by != -1 {
                self.message = selected;
                // Moving back, and End, show the end of a long message; Home and moving on, its start.
                self.message_offset = if by == -1 || by == isize::MAX {
                    limit(selected)
                } else {
                    0
                };
            }
        }
    }

    fn select_row_by(&mut self, by: isize) {
        let last = self.rows().saturating_sub(1);
        let list = self.list_mut();
        let selected = list.selected.saturating_add_signed(by).min(last);
        if selected != list.selected {
            list.selected = selected;
            list.detail = 0;
            self.message = usize::MAX;
            self.message_offset = 0;
            self.at_topic = None;
        }
    }

    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<Action> {
        if let Some(dialog) = &mut self.dialog {
            match code {
                KeyCode::Esc => return Some(Action::Dismiss),
                KeyCode::Enter if modifiers.contains(KeyModifiers::ALT) && !dialog.confirms() => {
                    dialog.insert("\n")
                }
                KeyCode::Enter => return Some(Action::Confirm),
                KeyCode::PageUp => dialog.scroll = dialog.scroll.saturating_sub(dialog.page),
                KeyCode::PageDown => dialog.scroll += dialog.page,
                _ if dialog.confirms() => {}
                KeyCode::Backspace => {
                    let end = dialog.at;
                    dialog.step(false);
                    dialog.text.replace_range(dialog.at..end, "");
                }
                KeyCode::Delete if dialog.at < dialog.text.len() => {
                    dialog.text.remove(dialog.at);
                }
                KeyCode::Left => dialog.step(false),
                KeyCode::Right => dialog.step(true),
                KeyCode::Home => dialog.at = 0,
                KeyCode::End => dialog.at = dialog.text.len(),
                KeyCode::Char('j') if modifiers.contains(KeyModifiers::CONTROL) => {
                    dialog.insert("\n")
                }
                KeyCode::Char(c) if !modifiers.contains(KeyModifiers::CONTROL) => {
                    dialog.insert(&c.to_string())
                }
                _ => {}
            }
            return None;
        }
        if self.help {
            self.help = false;
            return None;
        }
        if code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL) {
            return Some(Action::Quit);
        }
        let page = self.detail_area.height.saturating_sub(2).max(1) as usize;
        if let Some(at) = self.reading_index() {
            // Nothing is typed here: the letters are the keys of the task.
            let refusal = &mut self.refused_deliveries[at].dialog;
            match code {
                KeyCode::Esc => return Some(Action::Dismiss),
                KeyCode::Enter => return Some(Action::Confirm),
                KeyCode::PageUp => refusal.scroll = refusal.scroll.saturating_sub(refusal.page),
                KeyCode::PageDown => refusal.scroll += refusal.page,
                KeyCode::Char(c) if !modifiers.contains(KeyModifiers::CONTROL) => {
                    return self.actions().into_iter().find(|a| a.0 == c).map(|a| a.2);
                }
                _ => {}
            }
            return None;
        }
        if let Some(viewer) = &mut self.viewer {
            let before = viewer.top;
            match code {
                KeyCode::Esc | KeyCode::Char('q') => return Some(Action::Back),
                KeyCode::Char('f') | KeyCode::End => return Some(Action::Follow),
                KeyCode::Char('o') => return Some(Action::Log),
                KeyCode::Char('x') => return Some(Action::Sent),
                KeyCode::Up => viewer.top = viewer.top.saturating_sub(1),
                KeyCode::Down => viewer.top += 1,
                KeyCode::PageUp => viewer.top = viewer.top.saturating_sub(page),
                KeyCode::PageDown => viewer.top += page,
                KeyCode::Home => viewer.top = 0,
                _ => return None,
            }
            viewer.follow &= viewer.top == before && code != KeyCode::Home;
            return None;
        }
        match code {
            KeyCode::Char('q') if self.looked_at.is_some() => return Some(Action::Back),
            KeyCode::Char('q') => return Some(Action::Quit),
            KeyCode::Char('?') => return Some(Action::Help),
            KeyCode::Esc => return Some(Action::Back),
            KeyCode::Enter => return Some(Action::Open),
            KeyCode::Up => self.select_by(-1),
            KeyCode::Down => self.select_by(1),
            KeyCode::Home => self.select_by(isize::MIN),
            KeyCode::End => self.select_by(isize::MAX),
            KeyCode::PageUp => {
                let list = self.list_mut();
                list.detail = list.detail.saturating_sub(page);
            }
            KeyCode::PageDown => {
                let list = self.list_mut();
                list.detail = list.detail.saturating_add(page);
            }
            KeyCode::Tab if self.screen == Screen::Discussion => {
                self.on_messages = !self.on_messages
            }
            KeyCode::Char(c) => {
                if let Some(screen) = SCREENS.iter().find(|s| s.0 == c) {
                    return Some(Action::Go(screen.2));
                }
                return self.actions().into_iter().find(|a| a.0 == c).map(|a| a.2);
            }
            _ => {}
        }
        None
    }

    fn finish_deliveries(&mut self) -> bool {
        let mut finished = Vec::new();
        let mut pending = Vec::new();
        let mut changed = false;
        let mut arrived = false;
        for delivery in self.deliveries.drain(..) {
            if delivery.worker.is_finished() {
                changed = true;
                let (message, refused) = delivery.finish();
                match refused {
                    Some(refusal) => {
                        self.refused_deliveries.push(refusal);
                        arrived = true;
                    }
                    None => finished.push(message),
                }
            } else {
                pending.push(delivery);
            }
        }
        self.deliveries = pending;
        if !finished.is_empty() {
            self.delivery_result = finished.join("\n");
        }
        // The refusal is read at once where the task's keys are on offer; anywhere else it
        // waits, and the footer points to its task.
        if arrived
            && let Some(card) = self.card()
            && let Some(task) = self.task()
            && self.offers(&card.project.name, task.id)
            && let Some(at) = self
                .refused_deliveries
                .iter()
                .position(|r| r.is_for(&card.project.name, task.id) && !r.seen)
        {
            self.read(at);
        }
        changed
    }

    /// Whether the keys on offer are those of this task: nothing lies over the screen.
    fn offers(&self, project: &str, task: i64) -> bool {
        self.dialog.is_none()
            && self.viewer.is_none()
            && self.card().is_some_and(|card| card.project.name == project)
            && self.task().is_some_and(|t| t.id == task)
    }

    /// The refusal that is being read, if the task's keys are still on offer.
    pub(super) fn reading_index(&self) -> Option<usize> {
        let (project, task) = self.reading.as_ref()?;
        if !self.offers(project, *task) {
            return None;
        }
        self.refused_deliveries
            .iter()
            .position(|r| r.is_for(project, *task))
    }

    fn read(&mut self, at: usize) {
        let refusal = &mut self.refused_deliveries[at];
        refusal.seen = true;
        refusal.dialog.scroll = 0;
        self.reading = Some((
            refusal.dialog.project.clone().unwrap_or_default(),
            task_of(&refusal.dialog),
        ));
    }

    pub fn delivery_notices(&self) -> impl Iterator<Item = String> + '_ {
        self.deliveries.iter().map(|d| self.progress(d)).chain(
            self.refused_deliveries.iter().filter(|r| !r.seen).filter_map(|r| {
                let project = r.dialog.project.as_deref()?;
                let task = task_of(&r.dialog);
                Some(format!("{project} #{task}: Mark done failed. Open its task and choose Mark done to read the refusal."))
            })
        )
    }

    /// The words for a delivery that is running, read from its own project's database.
    fn progress(&self, delivery: &Delivery) -> String {
        // A task that is closed without changes is done too, but has no commit.
        let card = self
            .cards
            .iter()
            .find(|card| card.project.name == delivery.project);
        let delivered = card
            .and_then(|card| card.db.task(delivery.task).ok())
            .is_some_and(|task| task.state == "done" && task.delivered_commit.is_some());
        let cleaning = delivered && card.is_some_and(|card| card.db.cleaning_up().unwrap_or(false));
        delivery.progress(match (delivered, cleaning) {
            (false, _) => Progress::Delivering,
            (true, false) => Progress::Delivered,
            (true, true) => Progress::CleaningUp,
        })
    }

    fn delivery_prevents(&self, action: Action) -> bool {
        let Some(card) = self.card() else {
            return false;
        };
        let Some(delivery) = self
            .deliveries
            .iter()
            .find(|d| d.project == card.project.name)
        else {
            return false;
        };
        match action {
            Action::Run
            | Action::Pause
            | Action::Stop
            | Action::Done
            | Action::ExportProject
            | Action::RemoveProject => true,
            Action::Cancel
            | Action::Demote
            | Action::Retry
            | Action::ApproveChange
            | Action::Edit => self.task().is_some_and(|task| task.id == delivery.task),
            _ => false,
        }
    }

    /// The actions that make sense now, with their keys: the only list of them.
    pub fn actions(&self) -> Vec<(char, &'static str, Action)> {
        self.available_actions()
            .into_iter()
            .filter(|&(_, _, action)| !self.delivery_prevents(action))
            .collect()
    }

    fn available_actions(&self) -> Vec<(char, &'static str, Action)> {
        if let Some(viewer) = &self.viewer {
            let follow = if viewer.follow { "Following" } else { "Follow" };
            return vec![
                ('o', "Log", Action::Log),
                ('x', "Prompt that was sent", Action::Sent),
                ('f', follow, Action::Follow),
                ('q', "Close", Action::Back),
            ];
        }
        let mut list = Vec::new();
        let Some(card) = self.card() else {
            list.push(('a', "Add project", Action::AddProject));
            list.push(('i', "Import", Action::ImportProject));
            return list;
        };
        // On Projects these act on the selected project, elsewhere on the open one.
        if card.running() {
            list.push(('p', "Pause", Action::Pause));
            list.push(('s', "Stop", Action::Stop));
        } else {
            let paused = card.current.as_ref().is_some_and(|t| t.state == "active");
            if card.current.is_some()
                || !card.incoming_is_empty
                || !card.project.settings.schedule.is_empty()
                || card.stopped()
            {
                // Only a pause is resumed; what stopped by itself is told to press Run.
                let resume = paused && !card.stopped();
                list.push(('r', if resume { "Resume" } else { "Run" }, Action::Run));
            }
            if paused {
                list.push(('s', "Stop", Action::Stop));
            }
        }
        if card.limited {
            list.push(('l', "Check the limit now", Action::CheckLimit));
        }
        match self.screen {
            Screen::Projects => {
                list.insert(0, ('↵', "Open", Action::Open));
                list.push(('g', "Compare by", Action::Compare));
                list.push(('a', "Add project", Action::AddProject));
                list.push(('i', "Import", Action::ImportProject));
                if !card.running() {
                    list.push(('e', "Export", Action::ExportProject));
                    list.push(('x', "Remove", Action::RemoveProject));
                }
                return list;
            }
            Screen::Discussion => {
                let new = match self.talk_about {
                    Some(_) => "New topic about this task",
                    None => "New topic about the project",
                };
                let Some(topic) = self.topic() else {
                    list.push(('n', new, Action::NewTopic));
                    if self.talk_about.is_some() {
                        list.push(('f', "All topics", Action::Narrow));
                    }
                    return list;
                };
                list.push(('w', "Write", Action::Write));
                list.push(('n', new, Action::NewTopic));
                if self.talk_about.is_some() {
                    list.push(('f', "All topics", Action::Narrow));
                } else if topic.task.is_some() {
                    list.push(('f', "Only this task", Action::Narrow));
                }
                if let Some(summary) = &self.data.summary {
                    list.push((
                        'u',
                        if self.show_summary {
                            "Messages"
                        } else {
                            "Summary"
                        },
                        Action::ShowSummary,
                    ));
                    if self.show_summary && summary.upto > 0 {
                        list.push(('z', "Discard summary", Action::DiscardSummary));
                    }
                }
                if self.on_messages && !self.show_summary {
                    if let Some(message) = self.data.messages.get(self.message) {
                        if message.author == "owner" {
                            list.push(('e', "Edit", Action::EditMessage));
                        }
                        list.push(('d', "Delete", Action::DeleteMessage));
                        list.push(('t', "To a new topic", Action::MessageToTopic));
                    }
                } else if !self.on_messages {
                    list.push(('e', "Rename", Action::RenameTopic));
                    list.push(('d', "Delete topic", Action::DeleteTopic));
                }
                // Also in a topic without messages, or a click on it would leave no way back.
                if self.on_messages || topic.total > 0 {
                    list.push((
                        '↹',
                        if self.on_messages {
                            "To topics"
                        } else {
                            "To messages"
                        },
                        Action::Open,
                    ));
                }
                return list;
            }
            Screen::Prompts => {
                if let Some(file) = self
                    .data
                    .files
                    .get(self.list().selected)
                    .filter(|f| !f.fixed)
                {
                    let global = !matches!(file.name.as_str(), "memory.md" | "project.yaml");
                    if file.name.starts_with("tasks/") {
                        list.push(('a', "Add to the queue", Action::AddPrepared));
                    }
                    list.push(('e', "Edit", Action::EditFile));
                    if global {
                        list.push(('h', "Edit for this project only", Action::EditHere));
                        if self.data.built_in.is_some() {
                            list.push((
                                'b',
                                if self.show_builtin.is_some() {
                                    "Text in use"
                                } else {
                                    "Built-in prompt"
                                },
                                Action::ShowBuiltIn,
                            ));
                            if file.prompt_update != files::PromptUpdate::Current {
                                list.push(('u', "Mark taken in", Action::TakenIn));
                            }
                        }
                        if file.origin != files::Origin::Default {
                            list.push(('z', "Back to default", Action::ResetFile));
                        }
                    }
                }
                list.push(('/', "Search", Action::Search));
                return list;
            }
            _ => {}
        }
        let task = self.task();
        if task.is_some()
            && matches!(
                self.screen,
                Screen::Queue | Screen::Incoming | Screen::History
            )
        {
            list.insert(0, ('↵', "Open", Action::Open));
        }
        if self.screen == Screen::Current {
            if !self.data.steps.is_empty() {
                list.push(('o', "Log", Action::Log));
                list.push(('x', "Prompt that was sent", Action::Sent));
            }
            if self.looked_at.is_some() {
                list.push(('q', "Back", Action::Back));
            }
        }
        if let Some(task) = &task {
            let idle = !(card.running() && task.state == "active");
            match task.state.as_str() {
                "incoming" => {
                    list.push(('v', "Approve", Action::Promote));
                    list.push(('e', "Edit", Action::Edit));
                    list.push(('c', "Reject", Action::Cancel));
                    list.push(('m', "Mark done", Action::Done));
                }
                "ready" | "active" | "blocked" | "failed" => {
                    if self
                        .db()
                        .and_then(|db| cli::wants_approval(db, task))
                        .unwrap_or(false)
                    {
                        list.push(('v', "Approve the change", Action::ApproveChange));
                    } else if matches!(task.state.as_str(), "blocked" | "failed") {
                        list.push(('y', "Try again", Action::Retry));
                    }
                    list.push(('e', "Edit", Action::Edit));
                    if self.screen == Screen::Queue {
                        list.push(('-', "Earlier", Action::Earlier));
                        list.push(('+', "Later", Action::Later));
                        list.push((
                            'b',
                            if task.stop_after {
                                "Don't stop after"
                            } else {
                                "Stop after"
                            },
                            Action::StopAfter,
                        ));
                    }
                    if idle {
                        list.push(('m', "Mark done", Action::Done));
                        if task.state != "active" {
                            list.push(('i', "To Incoming", Action::Demote));
                            list.push(('c', "Cancel", Action::Cancel));
                        }
                    }
                }
                "done" if !task.manual => {
                    list.push(('v', "Good result", Action::Accept));
                    list.push(('n', "Not what I wanted", Action::Reject));
                }
                _ => {}
            }
            list.push(('d', "Discuss", Action::Discuss));
        }
        if self.screen != Screen::History && self.looked_at.is_none() {
            list.push(('a', "Add task", Action::Add));
        }
        if self.screen != Screen::Current {
            list.push(('/', "Search", Action::Search));
        }
        list
    }

    fn db(&self) -> Result<&Db> {
        Ok(&self.card().context("Open a project first.")?.db)
    }

    /// What an action on `task` needs.
    fn chosen(&self) -> Result<Task> {
        self.task().context("Select a task first.")
    }

    fn ask(&mut self, title: &str, text: &str, purpose: Purpose) {
        let project = match purpose {
            Purpose::AddProject | Purpose::ImportProject | Purpose::ImportInto(_) => None,
            _ => self.card().map(|card| card.project.name.clone()),
        };
        self.dialog = Some(Dialog {
            title: title.into(),
            at: text.len(),
            text: text.into(),
            purpose,
            project,
            scroll: 0,
            page: 0,
        });
    }

    fn act(&mut self, action: Action, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        if self.delivery_prevents(action) {
            bail!("Mark done is still in progress for this project.");
        }
        self.help = false;
        // Any other choice leaves the reading; the refusal stays until it ends.
        if !matches!(action, Action::Confirm | Action::Dismiss | Action::Done) {
            self.reading = None;
        }
        match action {
            Action::Go(screen) => {
                if self.screen == Screen::Projects {
                    self.open_selected();
                }
                if self.open.is_none() && screen != Screen::Projects {
                    bail!("Add a project first.");
                }
                self.viewer = None;
                self.show_built_in(None);
                self.show_summary = false;
                self.talk_about = None;
                self.at_topic = None;
                self.looked_at = None;
                self.on_messages = false;
                self.screen = screen;
            }
            Action::Select(index) => {
                // The work is done in the messages: a click on a topic puts the focus there.
                self.on_messages = self.screen == Screen::Discussion;
                self.show_summary = false;
                if !self.on_messages && self.list().selected == index {
                    return Ok(());
                }
                let list = self.list_mut();
                list.selected = index;
                list.detail = 0;
                self.message = usize::MAX;
                self.message_offset = 0;
                self.at_topic = None;
            }
            Action::SelectMessage(index) => {
                self.on_messages = true;
                if self.message != index {
                    self.message = index;
                    self.message_offset = 0;
                }
            }
            Action::Open => match self.screen {
                Screen::Projects => {
                    self.open_selected();
                    if self.open.is_some() {
                        self.screen = Screen::Current;
                    }
                }
                Screen::Current => return self.act(Action::Log, terminal),
                Screen::Discussion => self.on_messages = !self.on_messages,
                Screen::Queue | Screen::Incoming | Screen::History => {
                    if let Some(task) = self.task() {
                        self.looked_at = Some((task.id, self.screen));
                        self.screen = Screen::Current;
                        *self.list_mut() = List::default();
                    }
                }
                Screen::Prompts => {}
            },
            Action::Back => {
                if self.viewer.take().is_some() {
                } else if let Some((_, from)) = self.looked_at.take() {
                    *self.list_mut() = List::default();
                    self.screen = from;
                } else if self.show_builtin.is_some() {
                    self.show_built_in(None);
                } else if !self.list().filter.is_empty() {
                    self.list_mut().filter.clear();
                } else if self.show_summary {
                    self.show_summary = false;
                } else if self.on_messages {
                    self.on_messages = false;
                } else if self.screen == Screen::Discussion && self.talk_about.take().is_some() {
                    // Back to all topics, still on the one that was selected.
                    self.at_topic = self.topic().map(|t| t.id);
                }
            }
            Action::Run => {
                let card = self.card().context("Open a project first.")?;
                engine::start(&card.project)?;
                self.notice = "Starting.".into();
            }
            Action::CheckLimit => {
                let card = self.card().context("Open a project first.")?;
                cli::check_limit(&card.project, &card.db)?;
                self.notice = "Checking the limit now.".into();
            }
            Action::Pause | Action::Stop => {
                let card = self.card().context("Open a project first.")?;
                let what = if action == Action::Pause {
                    "pause"
                } else {
                    "stop"
                };
                engine::control(&card.project, &card.db, what)?;
                self.notice = if action == Action::Pause {
                    "Pausing."
                } else {
                    "Stopping. The work is kept."
                }
                .into();
            }
            Action::Add => {
                let task = cli::new_task(&self.card().context("Open a project first.")?.project)?;
                self.edit_task(None, task, terminal)?;
            }
            Action::AddPrepared => {
                let file = self.file()?;
                let name = file.trim_start_matches("tasks/").trim_end_matches(".md");
                let project = &self.card().context("no project")?.project;
                let task = cli::prepared_task(project, name)?;
                let id = cli::add_task(project, self.db()?, &task)?;
                self.notice = format!("#{id} is in the queue.");
            }
            Action::Edit => {
                let task = self.chosen()?;
                self.edit_task(Some(task.id), task, terminal)?;
            }
            Action::Promote => {
                let task = self.chosen()?;
                self.db()?
                    .owner_decides(task.id, "ready", "Approved by the owner.")?;
                self.notice = format!("#{} is in the queue.", task.id);
            }
            Action::Demote => {
                let task = self.chosen()?;
                self.db()?
                    .transition(task.id, "incoming", "Returned by the owner.")?;
                self.notice = format!("#{} is in Incoming.", task.id);
            }
            Action::Cancel => {
                let task = self.chosen()?;
                let word = if task.state == "incoming" {
                    "Reject"
                } else {
                    "Cancel"
                };
                self.ask(
                    &format!("{word} #{}. Why? The Lead learns from it.", task.id),
                    "",
                    Purpose::CancelTask(task.id),
                );
            }
            Action::Done => {
                let id = self.chosen()?.id;
                let name = self.card().context("no project")?.project.name.clone();
                if let Some(at) = self
                    .refused_deliveries
                    .iter()
                    .position(|r| r.is_for(&name, id))
                {
                    if self.reading_index().is_some() {
                        // From reading to typing: the kept reason in the ordinary box.
                        let refusal = self.refused_deliveries.remove(at);
                        self.reading = None;
                        self.notice = refusal.message;
                        self.dialog = Some(refusal.dialog);
                    } else {
                        self.read(at);
                    }
                    return Ok(());
                }
                let project = &self.card().context("no project")?.project;
                let delivers = if crate::git::Repo::holds(project, id) {
                    format!(
                        " Its changes are committed and delivered to {} as they are.",
                        project.settings.base
                    )
                } else {
                    String::new()
                };
                self.ask(
                    &format!("Mark #{id} as done.{delivers} Why?"),
                    "",
                    Purpose::MarkDone(id),
                );
            }
            Action::Retry => {
                let task = self.chosen()?;
                cli::retry(
                    &self.card().context("no project")?.project,
                    self.db()?,
                    task.id,
                    false,
                )?;
                self.notice = format!("#{} is ready again. Run continues with its work.", task.id);
            }
            Action::ApproveChange => {
                let id = self.chosen()?.id;
                cli::approve(self.db()?, id)?;
                self.notice = format!("Approved. Run delivers #{id}.");
            }
            Action::Earlier | Action::Later => self.move_task(action == Action::Earlier)?,
            Action::StopAfter => {
                let task = self.chosen()?;
                self.db()?.set(task.id, "stop_after", !task.stop_after)?;
            }
            Action::Accept | Action::Reject => {
                let task = self.chosen()?;
                let verdict = if action == Action::Accept {
                    "accepted"
                } else {
                    "rejected"
                };
                cli::set_verdict(self.db()?, task.id, verdict)?;
                if action == Action::Reject {
                    let topic = self.db()?.topic_for(Some(task.id))?;
                    self.ask(
                        "What is not as you wanted? The Lead reads it.",
                        "",
                        Purpose::Message(topic),
                    );
                }
            }
            Action::Discuss => {
                let id = self.chosen()?.id;
                let topic = self.db()?.topic_for(Some(id))?;
                self.looked_at = None;
                self.screen = Screen::Discussion;
                self.on_messages = false;
                self.talk_about = Some(id);
                self.at_topic = Some(topic);
                *self.list_mut() = List::default();
                self.message = usize::MAX;
                self.message_offset = 0;
            }
            Action::Write => {
                let topic = self.topic().context("Select a topic first.")?;
                let (id, title) = (topic.id, format!("To the Lead · {}", topic.title));
                self.ask(&title, "", Purpose::Message(id));
            }
            Action::NewTopic => {
                let title = match self.talk_about {
                    Some(task) => format!("Title of the new topic about #{task}"),
                    None => "Title of the new topic about the project".into(),
                };
                self.ask(&title, "", Purpose::NewTopic(self.talk_about));
            }
            Action::Narrow => {
                let topic = self.topic().map(|t| (t.id, t.task));
                self.talk_about = match self.talk_about {
                    Some(_) => None,
                    None => topic.and_then(|t| t.1),
                };
                self.on_messages = false;
                self.at_topic = topic.map(|t| t.0);
            }
            Action::EditMessage => {
                let message = self.message()?;
                let (id, body) = (message.id, message.body.clone());
                self.ask("Edit your message", &body, Purpose::EditMessage(id));
            }
            Action::DeleteMessage => {
                let id = self.message()?.id;
                self.ask("Delete this message?", "", Purpose::DeleteMessage(id));
            }
            Action::MessageToTopic => {
                let id = self.message()?.id;
                self.ask("Title of the new topic", "", Purpose::TopicFrom(id));
            }
            Action::RenameTopic => {
                let topic = self.topic().context("Select a topic first.")?;
                let (id, title) = (topic.id, topic.title.clone());
                self.ask("Rename the topic", &title, Purpose::RenameTopic(id));
            }
            Action::DeleteTopic => {
                let topic = self.topic().context("Select a topic first.")?;
                let (id, title) = (
                    topic.id,
                    format!("Delete “{}” and its {} messages?", topic.title, topic.total),
                );
                self.ask(&title, "", Purpose::DeleteTopic(id));
            }
            Action::ShowSummary => {
                self.show_summary = !self.show_summary;
                self.on_messages = true;
                self.list_mut().detail = 0;
            }
            Action::DiscardSummary => {
                let summary = self
                    .data
                    .summary
                    .as_ref()
                    .context("There is no summary to discard.")?;
                let topic = self.topic().context("Select a topic first.")?.id;
                if self.show_summary && summary.topic == topic {
                    self.db()?.forget_summary(topic)?;
                } else {
                    return Ok(());
                }
                self.show_summary = false;
                self.notice = "Summary discarded. Agents will read the original messages.".into();
            }
            Action::Log | Action::Sent => self.show_step(action == Action::Sent)?,
            Action::Follow => {
                if let Some(viewer) = &mut self.viewer {
                    viewer.follow = true;
                }
            }
            Action::ShowBuiltIn => {
                let file = match self.show_builtin {
                    Some(_) => None,
                    None => Some(self.file()?),
                };
                self.show_built_in(file);
            }
            Action::TakenIn => {
                let name = self.file()?;
                self.notice = self.card().context("no project")?.project.taken_in(&name)?;
                self.show_built_in(None);
            }
            Action::EditFile | Action::EditHere => {
                self.show_built_in(None);
                let name = self.file()?;
                let project = self.card().context("no project")?.project.clone();
                suspended(terminal, || {
                    cli::edit_file(&project, &name, action == Action::EditHere)
                })?;
                self.load_projects()?;
                self.notice = "Saved. The next step uses it.".into();
            }
            Action::ResetFile => {
                self.show_builtin = None;
                let name = self.file()?;
                self.notice = self.card().context("no project")?.project.reset(&name)?;
                // There is one text again.
                self.list_mut().other_detail = Default::default();
            }
            Action::Search => {
                let filter = self.list().filter.clone();
                self.ask("Search", &filter, Purpose::Search);
            }
            Action::Compare => self.compare = (self.compare + 1) % crate::stats::GROUPS.len(),
            Action::AddProject => self.ask("Folder of the Git repository", "", Purpose::AddProject),
            Action::RemoveProject => {
                let name = &self.card().context("no project")?.project.name;
                let title = format!(
                    "This deletes ktask-mk4's tasks and history of {name}, not your repository. Type the name to confirm"
                );
                self.ask(&title, "", Purpose::RemoveProject);
            }
            Action::ExportProject => {
                let name = self.card().context("no project")?.project.name.clone();
                let title = format!(
                    "Write everything about {name}, with its logs and unfinished work, to the file"
                );
                self.ask(&title, &format!("~/{name}.tar.gz"), Purpose::ExportProject);
            }
            Action::ImportProject => {
                self.ask("The exported file", "", Purpose::ImportProject);
            }
            Action::Confirm => match self.reading_index() {
                Some(at) => {
                    // Mark done again with the kept reason; its outcome replaces the refusal.
                    let dialog = self.refused_deliveries[at].dialog.clone();
                    self.submit(&dialog)?;
                    self.refused_deliveries.remove(at);
                    self.reading = None;
                }
                None => self.confirm()?,
            },
            Action::Dismiss => match self.reading_index() {
                Some(at) => {
                    self.refused_deliveries.remove(at);
                    self.reading = None;
                }
                None => self.dialog = None,
            },
            Action::Help => self.help = true,
            Action::Quit => self.quit = true,
        }
        Ok(())
    }

    fn confirm(&mut self) -> Result<()> {
        let Some(mut dialog) = self.dialog.take() else {
            return Ok(());
        };
        // One that fails this is over: it must not wait for an Enter on another project.
        self.still_about(&dialog)?;
        let done = self.submit(&dialog);
        if done.is_err() {
            // What was typed stays there to be corrected.
            dialog.scroll = 0;
            self.dialog = Some(dialog);
        }
        done
    }

    /// Fails unless the project that the dialog was opened for can still be opened and is the
    /// one that the screen acts on: a reload may have put another in its place.
    fn still_about(&self, dialog: &Dialog) -> Result<()> {
        let Some(name) = &dialog.project else {
            return Ok(());
        };
        self.home.project(name).context("Nothing was done")?;
        if self.card().is_none_or(|card| card.project.name != *name) {
            bail!("Nothing was done, because the screen no longer shows {name}.");
        }
        Ok(())
    }

    fn submit(&mut self, dialog: &Dialog) -> Result<()> {
        let typed = dialog.text.trim();
        match &dialog.purpose {
            Purpose::Search => {
                let list = self.list_mut();
                *list = List {
                    filter: typed.into(),
                    ..List::default()
                };
                return Ok(());
            }
            Purpose::AddProject => return self.add_project(typed),
            Purpose::ExportProject => {
                let file = typed_path(typed)?;
                let project = &self.card().context("no project")?.project;
                transfer::export(project, &file.to_string_lossy(), true)?;
                self.notice = format!("Written to {}.", file.display());
                return Ok(());
            }
            Purpose::ImportProject => {
                let file = typed_path(typed)?;
                if !file.is_file() {
                    bail!("{} does not exist.", file.display());
                }
                let file = file.to_string_lossy().into_owned();
                self.ask(
                    "Folder of its Git repository on this computer",
                    "",
                    Purpose::ImportInto(file),
                );
                return Ok(());
            }
            Purpose::ImportInto(file) => {
                let root = typed_path(typed)?;
                let said = transfer::import(&self.home, file, &root, &cli::folder_name(&root))?;
                self.load_projects()?;
                self.notice = said;
                return Ok(());
            }
            Purpose::RemoveProject => {
                let name = dialog.project.as_deref().context("no project")?;
                if typed != name {
                    bail!("Type {name} to confirm.");
                }
                let project = self.home.project(name)?;
                // Not from under a runner or an export.
                let _folder = engine::claim(&project)?;
                self.open = None;
                self.cards.clear();
                std::fs::remove_dir_all(project.dir)?;
                self.load_projects()?;
                return Ok(());
            }
            _ => {}
        }
        let card = self.card().context("Open a project first.")?;
        let (project, db) = (&card.project, &card.db);
        match &dialog.purpose {
            Purpose::Message(topic) => {
                let wakes = cli::say(project, db, *topic, typed)?;
                self.message = usize::MAX;
                self.message_offset = 0;
                self.sent(wakes);
            }
            Purpose::EditMessage(id) => {
                if typed.is_empty() {
                    bail!("The message is empty.");
                }
                db.edit_message(*id, typed)?;
                let wakes = engine::detach(project, "__reply")?;
                self.sent(wakes);
            }
            Purpose::DeleteMessage(id) => {
                db.delete_message(*id)?;
            }
            Purpose::NewTopic(task) => {
                if typed.is_empty() {
                    bail!("The topic needs a title.");
                }
                let topic = db.new_topic(*task, typed)?;
                *self.list_mut() = List::default();
                self.at_topic = Some(topic);
                self.ask(
                    &format!("To the Lead · {typed}"),
                    "",
                    Purpose::Message(topic),
                );
            }
            Purpose::TopicFrom(id) => {
                if typed.is_empty() {
                    bail!("The topic needs a title.");
                }
                // It stays with the task that the message was about.
                let task: Option<i64> = db.conn.query_row(
                    "SELECT t.task FROM topics t JOIN messages m ON m.topic = t.id WHERE m.id=?1",
                    [*id],
                    |r| r.get(0),
                )?;
                let topic = db.new_topic(task, typed)?;
                db.conn.execute(
                    "INSERT INTO messages (topic, author, body, created, seen, answered)
                     SELECT ?2, author, body, created, 1, 1 FROM messages WHERE id=?1",
                    [*id, topic],
                )?;
                self.on_messages = false;
                *self.list_mut() = List::default();
                self.at_topic = Some(topic);
            }
            Purpose::RenameTopic(id) => {
                if typed.is_empty() {
                    bail!("The topic needs a title.");
                }
                db.conn
                    .execute("UPDATE topics SET title=?2 WHERE id=?1", (id, typed))?;
            }
            Purpose::DeleteTopic(id) => {
                db.conn.execute("DELETE FROM topics WHERE id=?1", [id])?;
            }
            Purpose::CancelTask(id) => cli::cancel(db, *id, typed)?,
            Purpose::MarkDone(id) => {
                if typed.is_empty() {
                    bail!("Say why the task is done.");
                }
                let project = project.clone();
                let name = project.name.clone();
                let task = *id;
                let reason = typed.to_owned();
                let state = self.db()?.task(task)?.state;
                let worker = thread::Builder::new().spawn(move || {
                    if shutdown::asked(&project.home) {
                        return Err(shutdown::Refused.into());
                    }
                    let db = Db::open(&project)?;
                    engine::mark_done(&project, &db, task, &reason)
                })?;
                self.deliveries.push(Delivery {
                    project: name,
                    task,
                    worker,
                    dialog: dialog.clone(),
                    state,
                });
            }
            Purpose::Search
            | Purpose::AddProject
            | Purpose::RemoveProject
            | Purpose::ExportProject
            | Purpose::ImportProject
            | Purpose::ImportInto(_) => {}
        }
        Ok(())
    }

    /// Says what happens to a message that is saved.
    fn sent(&mut self, wakes: bool) {
        if wakes {
            self.notice = "Sent. The Lead will answer here.".into();
        } else {
            self.notice = cli::KEPT.into();
            self.parting.push(cli::KEPT.into());
        }
    }

    fn add_project(&mut self, folder: &str) -> Result<()> {
        let folder = typed_path(folder)?;
        // The same command as on the command line, with its defaults.
        let output = std::process::Command::new(std::env::current_exe()?)
            .env("KTASK_MK4_HOME", &self.home.0)
            .arg("init")
            .arg(&folder)
            .output()?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        self.load_projects()?;
        self.notice = "Added. Set its checks and delivery in project.yaml, on Settings.".into();
        Ok(())
    }

    fn move_task(&mut self, earlier: bool) -> Result<()> {
        let id = self.chosen()?.id;
        let queue = self.db()?.queue()?;
        let at = queue
            .iter()
            .position(|t| t.id == id)
            .context("The task is not in the queue.")?;
        if (earlier && at == 0) || (!earlier && at + 1 == queue.len()) {
            return Ok(());
        }
        let after = if earlier {
            at.checked_sub(2).map(|i| queue[i].id)
        } else {
            Some(queue[at + 1].id)
        };
        self.db()?.move_after(id, after)?;
        self.select_by(if earlier { -1 } else { 1 });
        Ok(())
    }

    fn edit_task(
        &mut self,
        id: Option<i64>,
        mut task: Task,
        terminal: &mut ratatui::DefaultTerminal,
    ) -> Result<()> {
        let card = self.card().context("Open a project first.")?;
        let project = card.project.clone();
        let (suffix, before) = match self.draft.take() {
            Some((of, suffix, text)) if of == id => (suffix, text),
            _ if id.is_none() => (files::fresh_suffix(), text::to_document(&task)),
            _ => (files::task_suffix(task.id), text::to_document(&task)),
        };
        let after = suspended(terminal, || files::edit_text(&before, &suffix, &project))?;
        if after == before {
            self.notice = "Nothing was changed.".into();
            return Ok(());
        }
        let db = self.db()?;
        let saved = text::from_document(&after, &mut task).and_then(|()| match id {
            Some(_) => {
                project.workflow(&task.workflow)?;
                db.update(&task).map(|()| task.id)
            }
            None => cli::add_task(&project, db, &task),
        });
        match saved {
            Ok(id) => self.notice = format!("#{id} is saved."),
            Err(error) => {
                self.draft = Some((id, suffix, after));
                let key = if id.is_some() { 'e' } else { 'a' };
                return Err(error.context(format!("Not saved. Press {key} to correct it")));
            }
        }
        Ok(())
    }
}

fn typed_path(text: &str) -> Result<std::path::PathBuf> {
    Ok(match text.strip_prefix("~/") {
        Some(rest) => files::home_dir()?.join(rest),
        None => text.into(),
    })
}

/// Gives the terminal to another program and takes it back.
fn suspended<T>(
    terminal: &mut ratatui::DefaultTerminal,
    work: impl FnOnce() -> Result<T>,
) -> Result<T> {
    crossterm::execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    )?;
    ratatui::restore();
    let result = work();
    *terminal = ratatui::init();
    crossterm::execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    // `Terminal::clear` would ask the terminal for its cursor and wait for the answer.
    crossterm::execute!(
        std::io::stdout(),
        crossterm::terminal::Clear(crossterm::terminal::ClearType::All)
    )?;
    result
}
