use crate::{
    application::STALE_APPROVAL,
    backend::Backend,
    dialog::Dialog,
    instance::Instance,
    presentation::{Kind, Revision, Status, Task},
};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    layout::{Position, Rect},
    widgets::ListState,
};
use std::{collections::BTreeMap, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum View {
    /// Every project of this instance; the other screens show the open one.
    Projects,
    Current,
    Queue,
    History,
    Config,
    /// Where time and money go; reached by `S` from every screen, not a tab.
    Stats,
}
impl View {
    /// Tab order follows the navigation row from left to right.
    pub const ALL: [Self; 5] = [
        Self::Current,
        Self::Queue,
        Self::History,
        Self::Config,
        Self::Projects,
    ];
    pub fn digit(self) -> char {
        match self {
            Self::Projects => '0',
            Self::Current => '1',
            Self::Queue => '2',
            Self::History => '3',
            Self::Config => '9',
            Self::Stats => 'S',
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Projects => "Projects",
            Self::Current => "Current",
            Self::Queue => "Queue",
            Self::History => "History",
            Self::Config => "Config",
            Self::Stats => "Stats",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    View(View),
    Back,
    Quit,
    Help,
    About,
    MoreActions,
    Copy,
    /// The current task's forward move: Run, Resume or Retry.
    Run,
    /// The stored text behind the ops summaries of the selected task.
    FullText,
    /// Ask ops, in plain words, to stop, resume or retry the current task.
    AskOps,
    Readiness,
    Pause,
    /// Return the task to Pending; its attempt ends and its changes are stashed.
    Stop,
    Restart,
    MarkDone,
    SetStopAfter,
    /// Raise the limit a paused task waits on, then resume it.
    RaiseResume,
    /// Configuration's resource limits.
    ResourceLimits,
    EditResourceLimit(
        crate::resource::Limit,
        crate::application::resource_limits::LimitScope,
    ),
    ConfigScope(usize),
    ConfigSelect(usize),
    ConfigOpen,
    ProjectLensDefaults,
    SharedCategories,
    SharedLenses,
    ProjectCategories,
    ProjectLenses,
    ProjectProfile,
    /// Cancel a pending task (Action::Cancel closes a dialog).
    CancelTask,
    Supersede,
    CopyToQueue,
    Approve,
    Reject,
    Models,
    Add,
    Insert,
    Edit,
    Move,
    MoveDestination(usize),
    Breakdown,
    QueueReview,
    Discussion,
    DiscussionTopic(Option<i64>),
    DiscussionBrief,
    /// Reply to the question a task asks the owner.
    Reply,
    Output,
    Workflow,
    Stats,
    /// Show page `n` of Stats.
    StatsPage(usize),
    /// Stats for every project (true) or the open one.
    StatsScope(bool),
    /// Stats reads its records again.
    StatsRefresh,
    StatsRow(usize),
    Events,
    Import,
    Export,
    /// Write this project's settings to a file.
    ExportSettings,
    /// Preview and apply a settings file.
    ImportSettings,
    Inspect,
    InspectSection(usize),
    Filter,
    Search,
    Clear,
    Follow,
    Submit,
    Cancel,
    Field(usize),
    EditorRow(usize, usize),
    EditorPage(bool),
    TaskSettings,
    Select(usize),
    PreviousAttempt,
    NextAttempt,
    EvidenceSection(i32),
    EvidencePage(i32),
    EvidenceChunk(i32),
    EvidenceArtifact(i32),
    EvidenceStep(i32),
    EvidenceOpen(usize),
    FindEvidence,
    RefreshEvidence,
    CheckHistoryPr,
    Configure,
    ProjectModels,
    UserDefaults,
    Profiles,
    Categories,
    Lenses,
    ProjectChecks,
    Delivery,
    Storage,
    BuildCache,
    /// Open the project selected on the Projects screen.
    OpenProject,
    ProjectKnowledge,
    /// Offer to add the folder the TUI started in as a project.
    RegisterProject,
    /// Offer to point the selected project at another folder.
    MoveProject,
    /// Offer to delete the selected project and everything stored for it.
    DeleteProject,
    OpenProjectRow(i64),
    BrowseProjects(KeyCode),
    Scroll(i32),
    Position(i32),
    Fields(i32),
}

#[derive(Clone, Default)]
pub struct Catalog {
    pub state: ListState,
    pub query: String,
    pub filter: usize,
    pub selected: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum EvidenceSection {
    #[default]
    Output,
    Results,
    Transcripts,
    Summary,
    Reviews,
    Failures,
    Overview,
}
impl EvidenceSection {
    pub(crate) const HISTORY: [Self; 7] = [
        Self::Overview,
        Self::Summary,
        Self::Reviews,
        Self::Failures,
        Self::Results,
        Self::Output,
        Self::Transcripts,
    ];

    pub fn from_index(index: usize) -> Self {
        match index {
            0 => Self::Output,
            1 => Self::Results,
            2 => Self::Transcripts,
            3 => Self::Summary,
            4 => Self::Reviews,
            6 => Self::Overview,
            _ => Self::Failures,
        }
    }
    pub fn index(self) -> usize {
        match self {
            Self::Output => 0,
            Self::Results => 1,
            Self::Transcripts => 2,
            Self::Summary => 3,
            Self::Reviews => 4,
            Self::Failures => 5,
            Self::Overview => 6,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Output => "Output",
            Self::Results => "Results",
            Self::Transcripts => "Transcripts",
            Self::Summary => "Summary",
            Self::Reviews => "Reviews",
            Self::Failures => "Failures",
            Self::Overview => "Overview",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EvidenceAttemptKey {
    pub view: View,
    pub task: usize,
    pub attempt: i64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EvidenceSourceKey {
    pub attempt: EvidenceAttemptKey,
    pub section: EvidenceSection,
    pub artifact: Option<i64>,
    pub step: Option<usize>,
}
#[derive(Clone, Default)]
pub struct EvidencePosition {
    pub page: usize,
    pub chunk: usize,
    pub scroll: usize,
    pub match_sequence: Option<i64>,
    pub query: String,
    pub search: crate::application::EvidenceCursor,
    pub excerpt: String,
}
#[derive(Clone, Default)]
pub struct EvidenceAttemptState {
    pub section: EvidenceSection,
    pub artifact: usize,
    pub step: usize,
    pub review_step: usize,
    pub failure_step: usize,
    pub watermark: i64,
}
impl EvidenceAttemptState {
    pub fn select_section(&mut self, section: EvidenceSection) {
        self.section = section;
        self.step = match section {
            EvidenceSection::Reviews => self.review_step,
            EvidenceSection::Failures => self.failure_step,
            _ => self.step,
        };
    }
    pub fn select_step(&mut self, step: usize) {
        self.step = step;
        match self.section {
            EvidenceSection::Reviews => self.review_step = step,
            EvidenceSection::Failures => self.failure_step = step,
            _ => {}
        }
    }
}

pub(crate) enum ActivityEntry {
    Message(String),
    VersionedDependencyRequest {
        message: String,
        details_start: usize,
    },
}

impl From<String> for ActivityEntry {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

/// What the screens show and where: selection, scroll, dialogs and the task projection the
/// workspace last produced. The workspace's own data lives in its backend.
pub struct Screen {
    /// Whether the background supervisor runs; None when no supervisor serves this workspace.
    pub supervisor_alive: Option<bool>,
    pub project_name: String,
    pub instance: Instance,
    pub view: View,
    pub previous: View,
    pub queue: Vec<Task>,
    pub(crate) planner_review: Option<String>,
    pub history: Vec<Task>,
    pub queue_catalog: Catalog,
    pub history_catalog: Catalog,
    pub dialog: Option<Dialog>,
    pub search_before: Option<Catalog>,
    pub(crate) action_menu: Option<crate::ui::actions::ActionMenu>,
    pub(crate) action_bar: Rect,
    menu_press: bool,
    pub notice: String,
    pub(crate) wrap_notice: bool,
    pub events: Vec<String>,
    /// Events the Activity panel shows for the current task.
    pub(crate) task_events: Vec<ActivityEntry>,
    pub mouse_enabled: bool,
    pub(crate) execution_session: Option<crate::application::session::ExecutionSession>,
    pub(crate) launch_storage_pause: Option<crate::application::retention::LaunchStoragePause>,
    pub readiness: Option<crate::readiness::Readiness>,
    pub(crate) current_situation: Option<crate::application::situation::Situation>,
    pub(crate) terminal_startup: Option<String>,
    pub(crate) current_explanation: Option<crate::application::explanation::Explanation>,
    pub hits: Vec<(Rect, Action)>,
    pub list_rect: Rect,
    pub(crate) configuration: crate::config_browser::Browser,
    pub(crate) stats: crate::stats_ui::StatsScreen,
    pub log_rect: Rect,
    pub selection: crate::selection::Selection,
    pub output_cache: crate::ui::OutputCache,
    pub evidence_positions: BTreeMap<EvidenceSourceKey, EvidencePosition>,
    pub evidence_attempts: BTreeMap<EvidenceAttemptKey, EvidenceAttemptState>,
    pub inspected_attempts: BTreeMap<(View, usize), i64>,
    pub copy_pending: Option<String>,
    bar_pressed: Option<(Rect, Action)>,
    approval_pressed: Option<(Rect, ApprovalTarget)>,
    pub page_size: usize,
    pub log_offset: usize,
    pub log_rows: usize,
    pub log_height: usize,
    pub follow: bool,
    log_follow_before_mouse_down: Option<bool>,
    pub(crate) output: Output,
    pub(crate) workflow_config: crate::application::workflow::Config,
    /// The project's review, validation and remediation models now: every run uses them,
    /// whatever revision it runs.
    pub(crate) oversight_models: [crate::presentation::Model; 3],
    pub quit: bool,
    pub last_tick: Instant,
    /// Test synchronisation (`crate::sync`): the simulated steps still to take. Simulated
    /// time then passes only on request; None lets it pass with the clock.
    pub(crate) simulated_steps: Option<u32>,
    /// Test synchronisation: whether the request waits for the background work this screen
    /// started itself, such as the ops brief of a new message.
    pub(crate) await_background: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ApprovalTarget {
    task: usize,
    revision: usize,
    version: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Output {
    Hidden,
    Log,
    Report,
}

/// The terminal application: view state and the workspace backend behind it.
pub struct App {
    pub backend: Box<dyn Backend>,
    pub(crate) screen: Screen,
    pub(crate) hub: crate::projects::Hub,
}

/// Screens read and change view state through `App`; workspace commands go to `backend`.
impl std::ops::Deref for App {
    type Target = Screen;
    fn deref(&self) -> &Screen {
        &self.screen
    }
}
impl std::ops::DerefMut for App {
    fn deref_mut(&mut self) -> &mut Screen {
        &mut self.screen
    }
}

impl App {
    /// The `--demo` workspace with the Large fixture.
    pub fn demo(instance: Instance) -> Self {
        let mut screen = Screen::new(instance, "demo workspace");
        let backend = crate::demo::DemoWorkspace::load(&mut screen, "Large");
        screen.notice = "Mock workspace · changes last only for this session".into();
        Self {
            backend: Box::new(backend),
            screen,
            hub: crate::projects::Hub::demo(),
        }
    }
    #[cfg(test)]
    pub(crate) fn empty(instance: Instance) -> Self {
        let mut screen = Screen::new(instance, "demo workspace");
        let backend = crate::demo::DemoWorkspace::load(&mut screen, "Empty");
        Self {
            backend: Box::new(backend),
            screen,
            hub: crate::projects::Hub::demo(),
        }
    }
    /// `unregistered`: the folder the TUI started in when it is not a project. It then
    /// opens on Projects, with `service` the first project that can be opened.
    pub fn persistent(
        instance: Instance,
        paths: &crate::instance::Paths,
        service: crate::application::Service,
        unregistered: Option<std::path::PathBuf>,
        progress: &crate::startup::Progress,
    ) -> Result<Self, String> {
        let mut screen = Screen::new(instance, &service.project_name);
        progress.step("Opening Projects database");
        let db = crate::storage::Database::open_for_startup(paths, progress)
            .map_err(|error| error.to_string())?;
        progress.step("Loading Projects list");
        let mut hub = crate::projects::Hub::open(paths, db, service.project_id, unregistered);
        let mut backend =
            crate::persistent::StoredWorkspace::open(&mut screen, service, Some(progress))?;
        if hub.unregistered.is_some() {
            screen.view = View::Projects;
            screen.message("This folder is not a project · Enter opens one, n adds this folder");
        }
        if let Some(warning) = crate::storage::take_open_warning() {
            let notice = if screen.notice.is_empty() {
                warning
            } else {
                format!("{warning}\n{}", screen.notice)
            };
            screen.message(notice);
            screen.wrap_notice = true;
        }
        hub.finish_startup().map_err(|error| error.to_string())?;
        backend
            .service
            .finish_startup()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            backend: Box::new(backend),
            screen,
            hub,
        })
    }
}

impl Screen {
    pub(crate) fn new(instance: Instance, project_name: &str) -> Self {
        Self {
            supervisor_alive: None,
            project_name: project_name.into(),
            instance,
            view: View::Current,
            previous: View::Current,
            queue: Vec::new(),
            planner_review: None,
            history: Vec::new(),
            queue_catalog: Catalog::default(),
            history_catalog: Catalog::default(),
            dialog: None,
            search_before: None,
            action_menu: None,
            action_bar: Rect::default(),
            menu_press: false,
            notice: String::new(),
            wrap_notice: false,
            events: Vec::new(),
            task_events: Vec::new(),
            mouse_enabled: true,
            execution_session: None,
            launch_storage_pause: None,
            readiness: None,
            current_situation: None,
            terminal_startup: None,
            current_explanation: None,
            hits: Vec::new(),
            list_rect: Rect::default(),
            configuration: Default::default(),
            stats: Default::default(),
            log_rect: Rect::default(),
            selection: crate::selection::Selection::default(),
            output_cache: crate::ui::OutputCache::default(),
            evidence_positions: BTreeMap::new(),
            evidence_attempts: BTreeMap::new(),
            inspected_attempts: BTreeMap::new(),
            copy_pending: None,
            bar_pressed: None,
            approval_pressed: None,
            page_size: 1,
            log_offset: 0,
            log_rows: 0,
            log_height: 1,
            follow: true,
            log_follow_before_mouse_down: None,
            output: Output::Hidden,
            workflow_config: Default::default(),
            oversight_models: std::array::from_fn(|_| crate::presentation::Model::unconfigured()),
            quit: false,
            last_tick: Instant::now(),
            simulated_steps: crate::sync::enabled().then_some(0),
            await_background: false,
        }
    }
    /// The first unfinished task in execution order. A task that asked the owner is passed
    /// over while there is other work.
    pub fn current(&self) -> Option<&Task> {
        self.queue
            .iter()
            .find(|task| task.escalation.is_none())
            .or_else(|| self.queue.first())
    }

    /// The task whose question Current shows: the first one in execution order.
    pub(crate) fn asking(&self) -> Option<&Task> {
        self.queue.iter().find(|task| task.escalation.is_some())
    }

    pub(crate) fn reset_current_output(&mut self) {
        self.follow = true;
        self.output = Output::Hidden;
        self.log_offset = 0;
    }
    pub(crate) fn needs_initial_setup(&self) -> bool {
        self.current().is_none()
            && self.history.is_empty()
            && self
                .readiness
                .as_ref()
                .is_some_and(|report| report.blockers > 0)
    }

    pub(crate) fn forward_action(&self) -> Option<crate::presentation::TaskAction> {
        let task = self.current()?;
        (self.terminal_startup.is_none()
            && self.supervisor_alive != Some(true)
            && task.definition().kind.runs_ai())
        .then(|| task.status().forward())
        .flatten()
    }

    pub(crate) fn run_shortcut(&self) -> Action {
        if self
            .current()
            .is_some_and(|task| task.status() == Status::NeedsApproval && task.escalation.is_some())
        {
            Action::Reply
        } else {
            Action::Run
        }
    }
    pub fn catalog(&self) -> &Catalog {
        if self.view == View::History {
            &self.history_catalog
        } else {
            &self.queue_catalog
        }
    }
    pub fn catalog_mut(&mut self) -> &mut Catalog {
        if self.view == View::History {
            &mut self.history_catalog
        } else {
            &mut self.queue_catalog
        }
    }
    pub fn source(&self) -> &[Task] {
        if self.view == View::History {
            &self.history
        } else {
            &self.queue
        }
    }
    /// Positions in the current catalog source, already in display order.
    fn visible_rows(&self) -> Vec<usize> {
        let catalog = self.catalog();
        if catalog.filter == 0 && catalog.query.is_empty() {
            return (0..self.source().len()).collect();
        }
        self.source()
            .iter()
            .enumerate()
            .filter(|(_, task)| {
                let revision = self.catalog_revision(task);
                (catalog.filter == 0
                    || (catalog.filter == 1 && revision.kind == Kind::Ai)
                    || (catalog.filter == 2 && revision.kind == Kind::Human)
                    || (catalog.filter == 3 && revision.kind == Kind::Docs))
                    && crate::application::search::matches(
                        task.id,
                        task.status(),
                        &revision.title,
                        &catalog.query,
                    )
            })
            .map(|(index, _)| index)
            .collect()
    }
    pub(crate) fn catalog_revision<'a>(&self, task: &'a Task) -> &'a Revision {
        if self.view == View::Queue
            && let Some(draft) = task.approvable_draft()
        {
            return draft;
        }
        task.definition()
    }
    pub fn task(&self, id: usize) -> Option<&Task> {
        self.queue.iter().chain(&self.history).find(|t| t.id == id)
    }
    pub fn selected_task(&self) -> Option<&Task> {
        if self.view == View::Current {
            self.current()
        } else {
            self.catalog().selected.and_then(|id| self.task(id))
        }
    }
    pub fn reconcile(&mut self) -> Vec<usize> {
        let rows = self.visible_rows();
        let source = self.source();
        if !rows
            .iter()
            .any(|&i| Some(source[i].id) == self.catalog().selected)
        {
            self.catalog_mut().selected = rows.first().map(|&i| source[i].id);
        }
        rows
    }
    pub fn switch(&mut self, view: View) {
        if self.view != view {
            self.selection.clear();
            self.previous = self.view;
            self.view = view;
        }
        self.search_before = None;
        self.reconcile();
    }
    pub fn message(&mut self, text: impl Into<String>) {
        self.notice = text.into();
        self.wrap_notice = false;
    }
    pub(crate) fn copy_selection(&mut self) {
        if let Some(text) = self.selection.text() {
            self.message(format!(
                "Sent {} characters via OSC 52 · F7: native selection fallback",
                text.chars().count()
            ));
            self.copy_pending = Some(text);
        } else {
            self.message("Drag text, or F2 then Shift-arrows; F6 copies · F7: native selection");
        }
    }
    pub fn record(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.message(text.clone());
        self.events.insert(0, text.clone());
        self.events.truncate(30);
        self.task_events.insert(0, text.into());
        self.task_events.truncate(30);
    }
    pub fn reveal(&mut self, id: usize) {
        self.switch(View::Queue);
        self.queue_catalog.query.clear();
        self.queue_catalog.filter = 0;
        self.queue_catalog.selected = Some(id);
    }
    /// Where `text` (a task ID, or blank for the end) places a task in Queue.
    pub fn insertion_position(
        &self,
        text: &str,
        excluding: Option<usize>,
    ) -> Result<usize, String> {
        let tasks: Vec<_> = self
            .queue
            .iter()
            .filter(|t| Some(t.id) != excluding)
            .collect();
        let position = if text.is_empty() {
            tasks.len()
        } else {
            let id: usize = text
                .trim_start_matches('#')
                .parse()
                .map_err(|_| "Enter a pending task ID, or leave blank for end of Queue")?;
            tasks
                .iter()
                .position(|t| t.id == id)
                .ok_or("That ID is not an insertion target in Queue")?
        };
        if position == 0 && tasks.first().is_some_and(|t| t.status() == Status::Running) {
            return Err("Cannot insert before running current".into());
        }
        Ok(position)
    }
    pub fn position_preview(&self, text: &str, excluding: Option<usize>) -> String {
        match self.insertion_position(text, excluding) {
            Ok(pos) => {
                let tasks: Vec<_> = self
                    .queue
                    .iter()
                    .filter(|t| Some(t.id) != excluding)
                    .collect();
                let before = if pos == 0 {
                    "start".into()
                } else {
                    format!("#{}", tasks[pos - 1].id)
                };
                let after = tasks
                    .get(pos)
                    .map_or("end".into(), |t| format!("#{}", t.id));
                format!("Position: after {before} / before {after}")
            }
            Err(error) => error,
        }
    }
    /// Stop acts on the current task in Current, and on the selected task in Queue.
    pub(crate) fn stop_target(&self) -> Option<&Task> {
        if self.view == View::Current {
            self.current()
        } else {
            self.selected_task()
                .filter(|t| t.status().allows(crate::presentation::TaskAction::Stop))
        }
    }
    /// The task an Edit, Models or control form opens on, as `action` selects it.
    pub(crate) fn target(&self, action: Action) -> Option<&Task> {
        match action {
            Action::Stop | Action::Restart => self.stop_target(),
            Action::RaiseResume => self.current(),
            _ => self.selected_task(),
        }
    }
}

impl App {
    pub fn key(&mut self, key: KeyEvent, fits: bool) {
        if matches!(key.code, KeyCode::Char('c' | 'C'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            if key.modifiers.contains(KeyModifiers::SHIFT)
                || key.code == KeyCode::Char('C')
                || (fits && self.selection.text().is_some())
            {
                self.copy_selection();
            } else {
                self.quit = true;
            }
            return;
        }
        if !fits {
            if key.code == KeyCode::Char('q') {
                self.quit = true;
            }
            return;
        }
        if key.code == KeyCode::F(7) {
            self.mouse_enabled = !self.mouse_enabled;
            let enabled = self.mouse_enabled;
            self.message(if enabled {
                "Mouse capture on · drag selects text"
            } else {
                "Mouse capture off · use the terminal's native text selection"
            });
            return;
        }
        if key.code == KeyCode::F(6) {
            self.copy_selection();
            return;
        }
        if let Some(menu) = &mut self.action_menu {
            if let Some(action) = menu.key(key) {
                self.act(action);
            }
            return;
        }
        if key.code == KeyCode::F(8) && self.dialog.is_none() && self.search_before.is_none() {
            self.act(Action::MoreActions);
            return;
        }
        if key.code == KeyCode::Esc && self.selection.active() {
            self.selection.clear();
            return;
        }
        if self.selection.keyboard_key(key) {
            if self.dialog.is_none()
                && self.view == View::Current
                && self.selection.keyboard_in(self.log_rect)
            {
                self.follow = false;
            }
            if self.selection.copy_requested() {
                self.copy_selection();
            }
            return;
        }
        if self.dialog.is_some() {
            self.dialog_key(key);
            return;
        }
        if self.search_before.is_some() {
            self.search_key(key);
            return;
        }
        let action = match key.code {
            KeyCode::Char('q') => Some(Action::Quit),
            KeyCode::Char('?') => Some(Action::Help),
            KeyCode::Char(ch @ '0'..='9') => View::ALL
                .into_iter()
                .find(|view| view.digit() == ch)
                .map(Action::View),
            KeyCode::Tab | KeyCode::BackTab => {
                let n = View::ALL.iter().position(|v| *v == self.view).unwrap_or(0);
                let count = View::ALL.len();
                let step = if key.code == KeyCode::Tab {
                    1
                } else {
                    count - 1
                };
                Some(Action::View(View::ALL[(n + step) % count]))
            }
            KeyCode::Esc if matches!(self.view, View::Config | View::Stats) => Some(Action::Back),
            KeyCode::Esc => Some(Action::Clear),
            KeyCode::Char('S') => Some(Action::Stats),
            // Projects lists every project; task commands belong to the open one's screens.
            KeyCode::Char('l') if self.view != View::Projects => Some(Action::Events),
            KeyCode::Char('a') if self.view != View::Projects => Some(Action::Add),
            code => self.view_key(code),
        };
        if let Some(action) = action {
            self.act(action);
        }
    }
    fn view_key(&mut self, code: KeyCode) -> Option<Action> {
        if code == KeyCode::Char('p') && self.view != View::Current {
            return self.enabled(Action::Pause).then_some(Action::Pause);
        }
        if code == KeyCode::Char('d') && self.enabled(Action::Discussion) {
            return Some(Action::Discussion);
        }
        if code == KeyCode::Char('!') {
            return self.enabled(Action::FullText).then_some(Action::FullText);
        }
        if code == KeyCode::Char('+') {
            return self
                .enabled(Action::RaiseResume)
                .then_some(Action::RaiseResume);
        }
        match self.view {
            View::Current => match code {
                KeyCode::Char('u') => Some(Action::Readiness),
                KeyCode::Char('r') => Some(self.run_shortcut()),
                KeyCode::Char('O') => Some(Action::AskOps),
                KeyCode::Char('B') => Some(Action::SetStopAfter),
                KeyCode::Char('p') => Some(Action::Pause),
                KeyCode::Char('s') => Some(Action::Stop),
                KeyCode::Char('T') => Some(Action::Restart),
                KeyCode::Char('D') => Some(Action::MarkDone),
                KeyCode::Char('x') => Some(Action::CancelTask),
                KeyCode::Char('R') => Some(Action::Supersede),
                KeyCode::Char('v') => Some(Action::Approve),
                KeyCode::Char('n') => Some(Action::Reject),
                KeyCode::Char('c') => Some(Action::Models),
                KeyCode::Char('w') => Some(Action::Reply),
                KeyCode::Char('o') => Some(Action::Output),
                KeyCode::Char('g') => Some(Action::Workflow),
                KeyCode::Char('e') => Some(Action::Edit),
                KeyCode::Char('b') => Some(Action::Breakdown),
                KeyCode::Enter => Some(Action::Inspect),
                KeyCode::End | KeyCode::Char('G') => Some(Action::Follow),
                _ => {
                    self.navigate(code, true);
                    None
                }
            },
            View::History if code == KeyCode::Char('C') => Some(Action::CopyToQueue),
            View::History if code == KeyCode::Char('g') => Some(Action::Workflow),
            View::History if code == KeyCode::Char('V') => {
                Some(Action::InspectSection(EvidenceSection::Reviews.index()))
            }
            View::History if code == KeyCode::Char('F') => {
                Some(Action::InspectSection(EvidenceSection::Failures.index()))
            }
            View::Queue | View::History => match code {
                KeyCode::Char('r') if self.view == View::Queue => Some(self.run_shortcut()),
                KeyCode::Char('u') if self.view == View::Queue => Some(Action::Readiness),
                KeyCode::Char('B') if self.view == View::Queue => Some(Action::SetStopAfter),
                KeyCode::Char('/') => Some(Action::Search),
                KeyCode::Char('f') => Some(Action::Filter),
                KeyCode::Char('e') => Some(Action::Edit),
                KeyCode::Char('x') if self.view == View::Queue => Some(Action::CancelTask),
                KeyCode::Char('s') if self.view == View::Queue => Some(Action::Stop),
                KeyCode::Char('T') if self.view == View::Queue => Some(Action::Restart),
                KeyCode::Char('R') if self.view == View::Queue => Some(Action::Supersede),
                KeyCode::Char('D') if self.view == View::Queue => Some(Action::MarkDone),
                KeyCode::Char('m') => Some(Action::Move),
                KeyCode::Char('w') if self.view == View::Queue => Some(Action::QueueReview),
                KeyCode::Char('i') => Some(Action::Insert),
                KeyCode::Char('b') => Some(Action::Breakdown),
                KeyCode::Char('o') => Some(Action::Import),
                KeyCode::Char('v') => Some(Action::Approve),
                KeyCode::Char('n') => Some(Action::Reject),
                KeyCode::Char('c') => Some(Action::Models),
                KeyCode::Char('E') => Some(Action::Export),
                KeyCode::Enter => Some(Action::Inspect),
                _ => {
                    self.navigate(code, false);
                    None
                }
            },
            View::Config => {
                if code == KeyCode::Char('h') {
                    return Some(Action::About);
                }
                if !self.configuration.rows.is_empty() {
                    let scope = self.configuration.scope;
                    let last = crate::config_browser::SCOPES.len() - 1;
                    match code {
                        KeyCode::Left => return Some(Action::ConfigScope(scope.saturating_sub(1))),
                        KeyCode::Right => return Some(Action::ConfigScope((scope + 1).min(last))),
                        KeyCode::Enter => return Some(Action::ConfigOpen),
                        _ => self.navigate(code, false),
                    }
                }
                let action = match code {
                    KeyCode::Char('r') => Action::Run,
                    KeyCode::Char('m') => Action::ProjectModels,
                    KeyCode::Char('u') => Action::UserDefaults,
                    KeyCode::Char('f') => Action::Profiles,
                    KeyCode::Char('w') => Action::Categories,
                    KeyCode::Char('L') => Action::Lenses,
                    KeyCode::Char('c') => Action::ProjectChecks,
                    KeyCode::Char('k') => Action::Storage,
                    KeyCode::Char('R') => Action::ResourceLimits,
                    KeyCode::Char('b') => Action::BuildCache,
                    KeyCode::Char('g') => Action::Delivery,
                    KeyCode::Char('E') => Action::ExportSettings,
                    KeyCode::Char('o') => Action::ImportSettings,
                    KeyCode::Enter | KeyCode::Char('e') => return Some(Action::Configure),
                    _ => return None,
                };
                self.backend
                    .config_controls()
                    .iter()
                    .any(|(_, offered)| *offered == action)
                    .then_some(action)
            }
            View::Stats => match code {
                KeyCode::Left => Some(Action::StatsPage(self.stats.neighbour(-1))),
                KeyCode::Right | KeyCode::Char('m') => {
                    Some(Action::StatsPage(self.stats.neighbour(1)))
                }
                KeyCode::Char('s') => Some(Action::StatsScope(!self.stats.all)),
                KeyCode::Char('r') => Some(Action::StatsRefresh),
                _ => {
                    self.navigate(code, false);
                    None
                }
            },
            View::Projects => match code {
                KeyCode::Enter => Some(Action::OpenProject),
                KeyCode::Char('K') => Some(Action::ProjectKnowledge),
                KeyCode::Char('n') => Some(Action::RegisterProject),
                KeyCode::Char('m') => Some(Action::MoveProject),
                KeyCode::Char('D') => Some(Action::DeleteProject),
                _ => {
                    self.navigate_projects(code);
                    None
                }
            },
        }
    }
    fn dialog_key(&mut self, key: KeyEvent) {
        if let Some(state) = self.dialog.as_ref().and_then(|d| d.discussion.as_ref()) {
            if let Some(action) = state.key(key) {
                self.act(action);
                return;
            }
            if state.expanded_brief {
                return;
            }
            if state.selected.is_none()
                && key.code == KeyCode::Enter
                && self.dialog.as_ref().is_some_and(|d| d.focus == 0)
            {
                self.act(Action::Field(1));
                return;
            }
        }
        if let Some(crate::dialog::DialogKind::Move(proposal)) =
            self.dialog.as_ref().map(|dialog| &dialog.kind)
        {
            let action = match key.code {
                KeyCode::Up => Action::Scroll(-1),
                KeyCode::Down => Action::Scroll(1),
                KeyCode::PageUp => Action::Scroll(-(proposal.page as i32)),
                KeyCode::PageDown => Action::Scroll(proposal.page as i32),
                KeyCode::Home => Action::MoveDestination(proposal.first),
                KeyCode::End => Action::MoveDestination(proposal.tasks.len()),
                KeyCode::Enter => Action::Submit,
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Action::Submit
                }
                KeyCode::Esc => Action::Cancel,
                _ => return,
            };
            self.act(action);
            return;
        }
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, crate::dialog::DialogKind::Readiness))
        {
            let action = match key.code {
                KeyCode::Char('c') => Some(Action::ProjectChecks),
                KeyCode::Char('d') if self.current().is_none() => Some(Action::ProjectModels),
                KeyCode::Char('m') => Some(Action::Models),
                KeyCode::Char('v') => Some(Action::Approve),
                KeyCode::Char('n') => Some(Action::Reject),
                KeyCode::Char('w') => Some(Action::Reply),
                KeyCode::Char('p') => Some(Action::Pause),
                KeyCode::Char('s') if self.enabled(Action::Stop) => Some(Action::Stop),
                KeyCode::Char('r') => Some(Action::Run),
                KeyCode::Char('u') => Some(Action::Readiness),
                _ => None,
            };
            if let Some(action) = action {
                self.act(action);
                return;
            }
        }
        let readonly = self.dialog.as_ref().is_some_and(Dialog::read_only);
        if self.inspect_search_key(key) {
            return;
        }
        if self.inspect_key(key) {
            return;
        }
        let settings = self.dialog.as_ref().is_some_and(Dialog::settings_open);
        let editor = self.dialog.as_ref().is_some_and(Dialog::editing_lines);
        if (key.code == KeyCode::Esc && settings)
            || (key.code == KeyCode::Char('t') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.act(Action::TaskSettings);
        } else if key.code == KeyCode::Esc
            || (readonly && matches!(key.code, KeyCode::Char('q' | '?')))
        {
            self.act(Action::Cancel);
        } else if (key.code == KeyCode::Enter && !editor)
            || (key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.act(Action::Submit);
        } else if key.modifiers.contains(KeyModifiers::ALT)
            && matches!(key.code, KeyCode::Up | KeyCode::Down)
        {
            self.act(Action::Position(if key.code == KeyCode::Up {
                -1
            } else {
                1
            }));
        } else if readonly && key.code == KeyCode::Char('[') {
            self.act(Action::PreviousAttempt);
        } else if readonly && key.code == KeyCode::Char(']') {
            self.act(Action::NextAttempt);
        } else {
            self.edit_dialog(|dialog| dialog.key(key));
        }
    }
    /// Editing the evidence query discards the previous match; rebuild the body so it no
    /// longer shows that match next to the new query.
    fn edit_dialog(&mut self, edit: impl FnOnce(&mut crate::dialog::Dialog)) {
        let shows_match = |dialog: &Option<crate::dialog::Dialog>| {
            matches!(
                dialog,
                Some(crate::dialog::Dialog {
                    kind: crate::dialog::DialogKind::Inspect { match_sequence, excerpt, .. },
                    ..
                }) if match_sequence.is_some() || !excerpt.is_empty()
            )
        };
        let before = shows_match(&self.dialog);
        if let Some(dialog) = &mut self.dialog {
            edit(dialog);
        }
        if before && !shows_match(&self.dialog) {
            self.refresh_inspect_body();
        }
    }
    fn inspect_search_key(&mut self, key: KeyEvent) -> bool {
        if !matches!(
            self.dialog.as_ref().map(|d| &d.kind),
            Some(crate::dialog::DialogKind::Inspect {
                search_active: true,
                ..
            })
        ) {
            return false;
        }
        match key.code {
            KeyCode::Esc => {
                if let Some(crate::dialog::Dialog {
                    kind: crate::dialog::DialogKind::Inspect { search_active, .. },
                    ..
                }) = &mut self.dialog
                {
                    *search_active = false;
                }
            }
            KeyCode::Enter => self.act(Action::FindEvidence),
            _ => self.edit_dialog(|dialog| dialog.key(key)),
        }
        true
    }
    fn inspect_key(&mut self, key: KeyEvent) -> bool {
        if !matches!(
            self.dialog.as_ref().map(|d| &d.kind),
            Some(crate::dialog::DialogKind::Inspect { .. })
        ) {
            return false;
        }
        let action = match key.code {
            KeyCode::Enter => Some(Action::FindEvidence),
            KeyCode::Char('[') => Some(Action::PreviousAttempt),
            KeyCode::Char(']') => Some(Action::NextAttempt),
            KeyCode::Left => Some(Action::EvidenceSection(-1)),
            KeyCode::Right => Some(Action::EvidenceSection(1)),
            KeyCode::Char('>') => Some(Action::EvidencePage(1)),
            KeyCode::Char('<') => Some(Action::EvidencePage(-1)),
            KeyCode::Char('}') => Some(Action::EvidenceChunk(1)),
            KeyCode::Char('{') => Some(Action::EvidenceChunk(-1)),
            KeyCode::Char('.') => Some(Action::EvidenceArtifact(1)),
            KeyCode::Char(',') => Some(Action::EvidenceArtifact(-1)),
            KeyCode::Char('n') => Some(Action::EvidenceStep(1)),
            KeyCode::Char('p') => Some(Action::EvidenceStep(-1)),
            KeyCode::Char('s') => Some(Action::EvidenceOpen(EvidenceSection::Summary.index())),
            KeyCode::Char('v') => Some(Action::EvidenceOpen(EvidenceSection::Reviews.index())),
            KeyCode::Char('f') => Some(Action::EvidenceOpen(EvidenceSection::Failures.index())),
            KeyCode::Char('g') => Some(Action::EvidenceOpen(EvidenceSection::Results.index())),
            KeyCode::Char('o') => Some(Action::EvidenceOpen(EvidenceSection::Output.index())),
            KeyCode::Char('t') => Some(Action::EvidenceOpen(EvidenceSection::Transcripts.index())),
            KeyCode::Char('r') => Some(Action::RefreshEvidence),
            KeyCode::Char('h') if self.view == View::History => {
                Some(Action::EvidenceOpen(EvidenceSection::Overview.index()))
            }
            KeyCode::Char('u') if self.view == View::History => Some(Action::CheckHistoryPr),
            KeyCode::Char('/') => {
                if let Some(dialog) = &mut self.dialog
                    && !dialog.fields.is_empty()
                    && let crate::dialog::DialogKind::Inspect { search_active, .. } =
                        &mut dialog.kind
                {
                    *search_active = true;
                }
                return true;
            }
            _ => None,
        };
        if let Some(action) = action {
            self.act(action);
            true
        } else {
            false
        }
    }
    fn search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if let Some(catalog) = self.search_before.take() {
                    *self.catalog_mut() = catalog;
                }
            }
            KeyCode::Enter => {
                self.search_before = None;
            }
            KeyCode::Backspace => {
                self.catalog_mut().query.pop();
            }
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.catalog_mut().query.clear()
            }
            KeyCode::Char(ch) if !ch.is_control() => self.catalog_mut().query.push(ch),
            _ => {}
        }
        self.reconcile();
    }

    pub fn paste(&mut self, text: &str, fits: bool) {
        if !fits {
            return;
        }
        if self.dialog.is_some() {
            self.edit_dialog(|dialog| {
                if !dialog.discussion.as_ref().is_some_and(|s| s.expanded_brief) {
                    dialog.paste(text);
                }
            });
        } else if self.search_before.is_some() {
            self.catalog_mut().query.extend(
                text.chars()
                    .map(|ch| if ch.is_control() { ' ' } else { ch }),
            );
            self.reconcile();
        }
    }
    fn navigate(&mut self, code: KeyCode, logs: bool) {
        match self.view {
            View::Projects => return self.navigate_projects(code),
            View::Config => return self.configuration.navigate(code),
            View::Stats => {
                let page = self.page_size;
                return self.stats.navigate(code, page);
            }
            _ => {}
        }
        let rows = self.visible_rows();
        let pos = if logs {
            self.log_offset
        } else {
            rows.iter()
                .position(|&i| Some(self.source()[i].id) == self.catalog().selected)
                .unwrap_or(0)
        };
        let page = if logs {
            self.log_height
        } else {
            self.page_size
        };
        let last = if logs {
            self.log_rows.saturating_sub(self.log_height)
        } else {
            rows.len().saturating_sub(1)
        };
        let next = match code {
            KeyCode::Up | KeyCode::Char('k') => pos.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (pos + 1).min(last),
            KeyCode::PageUp => pos.saturating_sub(page),
            KeyCode::PageDown => (pos + page).min(last),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => last,
            _ => return,
        };
        if logs {
            self.log_offset = next;
            self.follow = false;
        } else {
            self.catalog_mut().selected = rows.get(next).map(|&i| self.source()[i].id);
        }
    }
    fn approval_target(&self) -> Option<ApprovalTarget> {
        let task = self.target(Action::Approve)?;
        Some(ApprovalTarget {
            task: task.id,
            revision: task.draft()?.number,
            version: self.backend.stored_task(task.id).map(|task| task.version),
        })
    }

    fn approval_click(&mut self, kind: MouseEventKind, point: Position) -> bool {
        // A refresh between press and release can put a different draft or
        // task under the same button, even when its label has not changed.
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.screen.approval_pressed = None;
                if let Some(&(rect, Action::Approve)) = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(rect, _)| rect.contains(point))
                    && let Some(target) = self.approval_target()
                {
                    self.screen.approval_pressed = Some((rect, target));
                    return true;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some((rect, target)) = self.screen.approval_pressed.take() {
                    if rect.contains(point) {
                        if self.approval_target() != Some(target) {
                            self.message(format!("Approval refused: {STALE_APPROVAL}"));
                        } else if self.hits.contains(&(rect, Action::Approve)) {
                            self.act(Action::Approve);
                        }
                    }
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    pub fn mouse(&mut self, event: MouseEvent, fits: bool) {
        if !self.mouse_enabled || !fits {
            self.screen.approval_pressed = None;
            return;
        }
        let point = (event.column, event.row).into();
        if self.approval_click(event.kind, point) {
            return;
        }
        if self.action_menu.is_some() || self.menu_press {
            let hit = self
                .hits
                .iter()
                .rev()
                .find_map(|(rect, action)| rect.contains(point).then_some(*action))
                .or_else(|| {
                    self.action_menu
                        .as_ref()
                        .filter(|menu| !menu.area.contains(point))
                        .map(|_| Action::Cancel)
                });
            match event.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(menu) = &mut self.action_menu {
                        menu.pressed = hit;
                        self.menu_press = true;
                    }
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    let pressed = std::mem::take(&mut self.menu_press);
                    if let Some(menu) = &mut self.action_menu {
                        let previous = menu.pressed.take();
                        if pressed
                            && hit == previous
                            && let Some(action) = hit
                        {
                            self.act(action);
                        }
                    }
                }
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                    if let Some(menu) = &mut self.action_menu {
                        let delta = if event.kind == MouseEventKind::ScrollUp {
                            -3
                        } else {
                            3
                        };
                        menu.scroll(delta);
                    }
                }
                _ => {}
            }
            return;
        }
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let in_action_bar = self.action_bar.contains(point)
                    && self.dialog.is_none()
                    && self.search_before.is_none();
                self.screen.bar_pressed = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(rect, action)| {
                        rect.contains(point) && (in_action_bar || *action == Action::Copy)
                    })
                    .copied();
                if self.bar_pressed.is_some() {
                    return;
                }
                self.selection.mouse_down(event.column, event.row);
                self.log_follow_before_mouse_down = (self.dialog.is_none()
                    && self.view == View::Current
                    && self.log_rect.contains(point))
                .then_some(self.follow);
                if self.log_follow_before_mouse_down.is_some() {
                    self.follow = false;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.selection.mouse_drag(event.column, event.row);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some((rect, action)) = self.screen.bar_pressed.take() {
                    if rect.contains(point) && self.hits.contains(&(rect, action)) {
                        self.act(action);
                    }
                    return;
                }
                let dragged = self.selection.mouse_up(event.column, event.row);
                if let Some(previous) = self.log_follow_before_mouse_down.take()
                    && !dragged
                {
                    self.follow = previous;
                }
                if dragged {
                    return;
                }
                if let Some(&(rect, action)) = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(rect, _)| rect.contains(point))
                {
                    if let Action::EditorRow(field, row) = action {
                        self.selection.clear();
                        if let Some(dialog) = &mut self.dialog {
                            dialog.click_editor(field, row, usize::from(event.column - rect.x));
                        }
                    } else if action != Action::Approve {
                        self.act(action);
                    }
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.selection.clear();
                let delta = if event.kind == MouseEventKind::ScrollUp {
                    -3
                } else {
                    3
                };
                self.scroll_at(point, delta);
            }
            _ => {}
        }
    }

    fn scroll_at(&mut self, point: Position, delta: i32) {
        if let Some(dialog) = &self.dialog {
            if self.list_rect.contains(point)
                && let Some(state) = &dialog.discussion
            {
                if let Some(id) = state.neighbor(delta.signum() as isize) {
                    self.act(Action::DiscussionTopic(Some(id)));
                }
                return;
            }
            let editor = self.hits.iter().find_map(|(rect, action)| match action {
                Action::EditorRow(field, _) if rect.contains(point) => Some(*field),
                _ => None,
            });
            if let Some(field) = editor {
                self.dialog
                    .as_mut()
                    .expect("open dialog")
                    .page_editor(field, delta > 0);
            } else {
                self.act(Action::Scroll(delta));
            }
        } else if self.log_rect.contains(point) || self.list_rect.contains(point) {
            let key = if delta < 0 {
                KeyCode::Up
            } else {
                KeyCode::Down
            };
            for _ in 0..delta.unsigned_abs() {
                self.navigate(key, self.view == View::Current);
            }
        }
    }
    /// Test synchronisation (`crate::sync`): reads now what the screens read on a timer and
    /// lets `time` pass.
    pub(crate) fn synchronise(&mut self, time: crate::sync::Time) {
        self.screen.simulated_steps = Some(time.steps);
        self.screen.await_background = time.inspected;
        self.backend.synchronise(&mut self.screen);
        self.synchronise_projects(time);
        self.close_stale_menu();
    }

    pub fn tick(&mut self) -> bool {
        let changed = self.backend.tick(&mut self.screen);
        let projects = self.tick_projects();
        self.close_stale_menu() || projects || changed
    }

    fn close_stale_menu(&mut self) -> bool {
        // A background refresh can replace the target of an open menu item.
        if self
            .action_menu
            .as_ref()
            .is_some_and(|menu| self.dialog.is_some() || !menu.is_current(self))
        {
            self.action_menu = None;
            return true;
        }
        false
    }
}
