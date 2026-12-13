use crate::presentation::{Status, Task};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    widgets::ListState,
};

#[derive(Clone)]
pub struct QueueMove {
    pub task: (usize, String),
    /// Snapshot of the full execution order with the moving task removed.
    pub tasks: Vec<(usize, String)>,
    pub first: usize,
    pub original: usize,
    pub position: usize,
    pub list: ListState,
    pub page: usize,
}

impl QueueMove {
    pub fn new(queue: &[Task], task: &Task) -> Self {
        let row = |task: &Task| (task.id, task.definition().title.clone());
        let original = queue
            .iter()
            .position(|entry| entry.id == task.id)
            .expect("queue task");
        let first = usize::from(
            queue
                .first()
                .is_some_and(|current| current.status() == Status::Running),
        );
        Self {
            task: row(task),
            tasks: queue
                .iter()
                .filter(|entry| entry.id != task.id)
                .map(row)
                .collect(),
            first,
            original,
            position: original,
            list: ListState::default(),
            page: 1,
        }
    }

    pub fn select(&mut self, position: usize) -> bool {
        let position = position.clamp(self.first, self.tasks.len());
        let changed = self.position != position;
        self.position = position;
        if position == self.first {
            *self.list.offset_mut() = 0;
        }
        changed
    }

    pub fn neighbors(&self) -> (Option<usize>, Option<usize>) {
        let after = self
            .position
            .checked_sub(1)
            .map(|index| self.tasks[index].0);
        let before = self.tasks.get(self.position).map(|task| task.0);
        (after, before)
    }
}

#[derive(Clone)]
pub enum DialogKind {
    About,
    Quit,
    Discussion {
        task: i64,
    },
    DemoReply(usize),
    Task {
        id: Option<usize>,
        insert: bool,
    },
    Move(QueueMove),
    Stop(usize),
    Restart(usize),
    MarkDone(usize),
    CancelTask(usize),
    Supersede(usize),
    CopyToQueue(usize),
    QueueReviewPending,
    QueueReview {
        snapshot: String,
        data_version: i64,
        stale: bool,
        /// The approval policy the reviewed snapshot was read under.
        may_approve: bool,
    },
    BreakdownPending,
    BreakdownReview {
        proposal: crate::runner::agent::BreakdownProposal,
    },
    Models(usize),
    RejectRevision {
        task: usize,
        revision: usize,
        has_ready: bool,
        remaining_draft: Option<usize>,
    },
    Breakdown(usize),
    /// A plain request for ops about the current task.
    OpsRequest,
    /// Ops is reading the request.
    OpsPending,
    /// The stored text behind ops summaries.
    FullText,
    Readiness,
    ProjectKnowledge,
    /// Add the folder the TUI started in as a project, under the name entered.
    RegisterProject,
    /// Point the project selected on the Projects screen at another folder.
    MoveProject,
    /// Delete the project selected on the Projects screen with everything stored for it.
    DeleteProject,
    Import,
    ImportPreview(Vec<Task>),
    StoredImport(Vec<crate::application::Definition>),
    FileOverwrite {
        path: String,
        data: String,
        expected: Vec<u8>,
    },
    Export,
    SettingsExport,
    SettingsOverwrite {
        path: String,
        expected: Vec<u8>,
    },
    SettingsImport,
    /// The file read and what its preview showed; Apply imports exactly that.
    SettingsPreview {
        data: Vec<u8>,
        report: Box<crate::application::settings::Report>,
    },
    /// A settings file read from the simulator's in-memory files.
    DemoSettingsPreview(Box<crate::application::settings::SettingsFile>),
    Overwrite {
        path: String,
        data: String,
    },
    ProjectModels(Box<crate::application::configuration::Defaults>),
    UserDefaults(crate::application::user_defaults::UserDefaults),
    ApplyDefaults(Vec<crate::application::user_defaults::DefaultsRow>),
    Profiles(Vec<crate::application::profiles::Profile>),
    Profile {
        expected: Option<Box<crate::application::profiles::Profile>>,
    },
    Categories {
        entries: Vec<crate::application::categories::Entry>,
        project_scope: bool,
    },
    Category {
        expected: Option<Box<crate::application::categories::Entry>>,
    },
    Lenses {
        entries: Vec<crate::application::lenses::Entry>,
        shared: bool,
        project_scope: bool,
    },
    Lens {
        expected: Option<Box<crate::application::lenses::Entry>>,
    },
    LensDefaults(Vec<String>),
    ProjectChecks(Vec<crate::application::configuration::ProjectCheck>),
    ProjectCheck {
        expected: Vec<crate::application::configuration::ProjectCheck>,
        id: Option<i64>,
    },
    Preferences(crate::application::preferences::Preferences),
    Delivery(crate::application::configuration::DeliveryConfig),
    /// Every resource limit, to choose one to edit.
    Limits(Vec<crate::application::resource_limits::LimitSetting>),
    /// One limit's stored project and instance values, at what was read.
    Limit {
        expected: Box<crate::application::resource_limits::LimitSetting>,
        /// None is the overview shortcut, which edits both stored scopes.
        scope: Option<crate::application::resource_limits::LimitScope>,
    },
    /// Raise the limit a paused task waits on and resume it.
    RaiseLimit(usize),
    RaiseStorage(Box<crate::application::retention::LaunchStoragePause>),
    Storage(crate::application::retention::Preview),
    StorageConfirm(crate::application::retention::Preview),
    BuildCache(crate::application::configuration::CacheMaintenance),
    BuildCacheConfirm(BuildCachePlan),
    Config,
    ResetConfig,
    Help,
    Events,
    Inspect {
        id: usize,
        attempt: usize,
        section: usize,
        page: usize,
        chunk: usize,
        artifact: usize,
        step: usize,
        match_sequence: Option<i64>,
        search_active: bool,
        jump_to_match: bool,
        watermark: i64,
        search: crate::application::EvidenceCursor,
        excerpt: String,
    },
}

const FIELD_CHAR_LIMIT: usize = 8000;

pub struct Field {
    pub label: String,
    pub value: String,
    pub choices: Vec<String>,
    pub cursor: usize,
    pub editor: Option<Editor>,
}

#[derive(Default)]
pub struct Editor {
    pub rows: Vec<EditorRow>,
    pub offset: usize,
    pub height: usize,
    // Revisions authored through the CLI can have line breaks within a criterion.
    continuations: Vec<usize>,
}

pub struct EditorRow {
    pub start: usize,
    pub text: String,
}

impl Field {
    pub fn text(label: &str, value: &str) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            choices: Vec::new(),
            cursor: value.chars().count(),
            editor: None,
        }
    }
    pub fn multiline(label: &str, value: &str) -> Self {
        Self {
            editor: Some(Editor::default()),
            ..Self::text(label, value)
        }
    }

    pub fn criteria(label: &str, criteria: &[String]) -> Self {
        let mut field = Self::multiline(label, &criteria.join("\n"));
        let editor = field.editor.as_mut().expect("multiline field");
        let mut start = 0;
        for criterion in criteria {
            for (index, ch) in criterion.chars().enumerate() {
                if ch == '\n' {
                    editor.continuations.push(start + index);
                }
            }
            start += criterion.chars().count() + 1;
        }
        field
    }

    pub fn criterion_lines(&self) -> Vec<String> {
        let editor = self.editor.as_ref().expect("multiline criteria");
        let mut continuation = editor.continuations.iter().peekable();
        let mut criteria = Vec::new();
        let mut line = String::new();
        for (index, ch) in self.value.chars().enumerate() {
            if ch != '\n' || continuation.next_if_eq(&&index).is_some() {
                line.push(ch);
            } else {
                if !line.trim().is_empty() {
                    criteria.push(line.trim().to_owned());
                }
                line.clear();
            }
        }
        if !line.trim().is_empty() {
            criteria.push(line.trim().to_owned());
        }
        criteria
    }
    pub fn choice(label: &str, choices: &[&str], value: &str) -> Self {
        Self {
            choices: choices.iter().map(|s| (*s).into()).collect(),
            ..Self::text(label, value)
        }
    }
    pub fn cycle(&mut self) {
        if self.choices.is_empty() {
            return;
        }
        let pos = self
            .choices
            .iter()
            .position(|s| *s == self.value)
            .unwrap_or(0);
        self.value = self.choices[(pos + 1) % self.choices.len()].clone();
        self.cursor = self.value.chars().count();
    }
    fn key(&mut self, key: KeyEvent) {
        if !self.choices.is_empty() {
            if matches!(
                key.code,
                KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
            ) {
                self.cycle();
            }
            return;
        }
        let len = self.value.chars().count();
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('a') => self.replace(0..len, ""),
                KeyCode::Home if self.editor.is_some() => self.cursor = 0,
                KeyCode::End if self.editor.is_some() => self.cursor = len,
                _ => {}
            }
            return;
        }
        if let Some(cursor) = self
            .editor
            .as_ref()
            .and_then(|editor| editor.navigate(self.cursor, key.code))
        {
            self.cursor = cursor;
            return;
        }
        match key.code {
            KeyCode::Char(ch) if !ch.is_control() && len < FIELD_CHAR_LIMIT => {
                self.replace(self.cursor..self.cursor, ch.encode_utf8(&mut [0; 4]));
            }
            KeyCode::Enter if self.editor.is_some() && len < FIELD_CHAR_LIMIT => {
                self.replace(self.cursor..self.cursor, "\n");
            }
            KeyCode::Backspace if self.cursor > 0 => self.replace(self.cursor - 1..self.cursor, ""),
            KeyCode::Delete if self.cursor < len => self.replace(self.cursor..self.cursor + 1, ""),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(len),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = len,
            _ => {}
        }
    }

    fn replace(&mut self, range: std::ops::Range<usize>, text: &str) {
        let byte = |index| {
            self.value
                .char_indices()
                .nth(index)
                .map_or(self.value.len(), |(i, _)| i)
        };
        let len = text.chars().count();
        self.value
            .replace_range(byte(range.start)..byte(range.end), text);
        if let Some(editor) = &mut self.editor {
            editor.continuations.retain_mut(|index| {
                if *index >= range.end {
                    *index = *index - range.len() + len;
                    true
                } else {
                    *index < range.start
                }
            });
        }
        self.cursor = range.start + len;
    }

    /// Returns whether any of the pasted text exceeded the field's character limit.
    fn paste(&mut self, text: &str) -> bool {
        if !self.choices.is_empty() {
            return false;
        }
        let multiline = self.editor.is_some();
        let text = text.replace("\r\n", if multiline { "\n" } else { "  " });
        let room = FIELD_CHAR_LIMIT.saturating_sub(self.value.chars().count());
        let mut chars = text.chars();
        let pasted: String = chars
            .by_ref()
            .take(room)
            .map(|ch| match ch {
                '\r' | '\n' if multiline => '\n',
                ch if ch.is_control() => ' ',
                ch => ch,
            })
            .collect();
        self.replace(self.cursor..self.cursor, &pasted);
        chars.next().is_some()
    }
}

impl Editor {
    fn navigate(&self, cursor: usize, key: KeyCode) -> Option<usize> {
        let row = self.row_at(cursor);
        let start = self.rows.get(row)?.start;
        let target = match key {
            KeyCode::Up => row.saturating_sub(1),
            KeyCode::Down => row + 1,
            KeyCode::PageUp => row.saturating_sub(self.height),
            KeyCode::PageDown => row + self.height,
            KeyCode::Home => return Some(start),
            KeyCode::End => return Some(self.end_of(row)),
            _ => return None,
        }
        .min(self.rows.len() - 1);
        Some((self.rows[target].start + cursor - start).min(self.end_of(target)))
    }

    pub fn row_at(&self, cursor: usize) -> usize {
        self.rows
            .partition_point(|row| row.start <= cursor)
            .saturating_sub(1)
    }

    pub fn end_of(&self, row: usize) -> usize {
        let end = self.rows[row].start + self.rows[row].text.chars().count();
        // At a hard wrap, the cursor at the boundary belongs to the next row.
        if self.rows.get(row + 1).is_some_and(|next| next.start == end) {
            end.saturating_sub(1)
        } else {
            end
        }
    }
}

pub struct TaskSettings {
    pub first_field: usize,
    pub body: String,
    pub open: bool,
    author_focus: usize,
    initial_category: Option<(String, String)>,
}

#[derive(Default)]
pub(crate) struct InspectBody {
    pub text: String,
    pub has_recorded_pr: bool,
}

impl From<String> for InspectBody {
    fn from(text: String) -> Self {
        Self {
            text,
            has_recorded_pr: false,
        }
    }
}

pub struct Dialog {
    pub(crate) discussion: Option<Box<crate::discussion_ui::Workspace>>,
    pub expected: Option<crate::application::VersionedTask>,
    pub kind: DialogKind,
    pub title: String,
    pub body: String,
    /// Stays above the scrolling body.
    pub pinned: String,
    /// Whether the receipt shown in the History Overview includes a PR URL.
    pub(crate) has_recorded_pr: bool,
    pub fields: Vec<Field>,
    pub focus: usize,
    pub error: String,
    pub scroll: usize,
    pub max_scroll: usize,
    pub field_offset: usize,
    pub field_capacity: usize,
    /// At most this many fields show at once, even when more would fit.
    pub field_limit: Option<usize>,
    pub task_settings: Option<TaskSettings>,
}

impl Dialog {
    pub fn new(kind: DialogKind, title: &str, body: &str, fields: Vec<Field>) -> Self {
        Self {
            discussion: None,
            expected: None,
            kind,
            title: title.into(),
            body: body.into(),
            pinned: String::new(),
            has_recorded_pr: false,
            fields,
            focus: 0,
            error: String::new(),
            scroll: 0,
            max_scroll: 0,
            field_offset: 0,
            field_capacity: 1,
            field_limit: None,
            task_settings: None,
        }
    }

    pub(crate) fn set_inspect_body(&mut self, body: InspectBody) {
        self.body = body.text;
        self.has_recorded_pr = body.has_recorded_pr;
    }

    pub fn task_settings(&mut self, body: String, fields: Vec<Field>) {
        self.task_settings = Some(TaskSettings {
            first_field: self.fields.len(),
            body,
            open: false,
            author_focus: 0,
            initial_category: None,
        });
        self.fields.extend(fields);
    }

    pub fn visible_fields(&self) -> std::ops::Range<usize> {
        match &self.task_settings {
            Some(settings) if settings.open => settings.first_field..self.fields.len(),
            Some(settings) => 0..settings.first_field,
            None => 0..self.fields.len(),
        }
    }

    pub fn settings_open(&self) -> bool {
        self.task_settings
            .as_ref()
            .is_some_and(|settings| settings.open)
    }

    pub fn toggle_task_settings(&mut self) {
        if let Some(settings) = &mut self.task_settings {
            settings.open = !settings.open;
            if settings.open {
                settings.author_focus = self.focus;
                self.focus = settings.first_field;
            } else {
                self.focus = settings.author_focus;
            }
            self.field_offset = self.visible_fields().start;
            self.scroll = 0;
        }
    }

    pub fn editing_lines(&self) -> bool {
        self.fields
            .get(self.focus)
            .is_some_and(|field| field.editor.is_some())
    }

    pub fn page_editor(&mut self, index: usize, down: bool) {
        let field = &mut self.fields[index];
        let Some(editor) = &field.editor else {
            return;
        };
        if index != self.focus
            && let Some(row) = editor.rows.get(editor.offset)
        {
            field.cursor = row.start;
        }
        self.focus = index;
        let key = if down {
            KeyCode::PageDown
        } else {
            KeyCode::PageUp
        };
        field.key(KeyEvent::new(key, KeyModifiers::NONE));
    }

    pub fn scroll_by(&mut self, delta: i32) {
        if let Some(state) = &mut self.discussion
            && state.expanded_brief
        {
            state.brief_scroll = state
                .brief_scroll
                .saturating_add_signed(delta as isize)
                .min(state.max_brief_scroll);
        } else if let DialogKind::Move(proposal) = &mut self.kind {
            if proposal.select(proposal.position.saturating_add_signed(delta as isize)) {
                self.error.clear();
            }
        } else {
            self.scroll = self
                .scroll
                .saturating_add_signed(delta as isize)
                .min(self.max_scroll);
        }
    }

    pub fn page_fields(&mut self, delta: i32) {
        let visible = self.visible_fields();
        if visible.is_empty() {
            return;
        }
        let start = if self.settings_open() {
            self.field_offset
        } else {
            self.focus
        };
        self.focus = start
            .saturating_add_signed(delta as isize * self.field_capacity as isize)
            .clamp(visible.start, visible.end - 1);
        if self.settings_open() {
            self.field_offset = self.focus;
        }
    }

    pub fn click_field(&mut self, index: usize) {
        self.focus = index;
        if let DialogKind::Inspect { search_active, .. } = &mut self.kind {
            *search_active = true;
        }
        if let Some(field) = self.fields.get_mut(index)
            && !field.choices.is_empty()
        {
            field.cycle();
            self.choice_changed();
            self.error.clear();
        }
    }

    pub fn remember_category(&mut self) {
        use crate::forms::{CATEGORY, KIND};
        let initial = (self.get(KIND).to_owned(), self.get(CATEGORY).to_owned());
        self.task_settings
            .as_mut()
            .expect("task settings")
            .initial_category = Some(initial);
    }

    fn choice_changed(&mut self) {
        use crate::forms::{CATEGORY, DEFAULT_CATEGORY, KIND};
        let Some(settings) = &mut self.task_settings else {
            return;
        };
        let field = &self.fields[self.focus];
        match field.label.as_str() {
            CATEGORY => settings.initial_category = None,
            KIND => {
                if let Some((kind, category)) = &settings.initial_category {
                    let category = if field.value == *kind {
                        category
                    } else {
                        DEFAULT_CATEGORY
                    };
                    if let Some(field) =
                        self.fields.iter_mut().find(|field| field.label == CATEGORY)
                    {
                        field.value = category.to_owned();
                        field.cursor = field.value.chars().count();
                    }
                }
            }
            _ => {}
        }
    }

    pub fn click_editor(&mut self, index: usize, row: usize, column: usize) {
        let focused = index == self.focus;
        self.focus = index;
        let field = &mut self.fields[index];
        if let Some(editor) = &field.editor {
            let line = &editor.rows[row];
            let mut cells = 0;
            let chars = line
                .text
                .chars()
                .enumerate()
                .take_while(|(offset, ch)| {
                    if focused && line.start + offset == field.cursor {
                        cells += 1; // Visible cursor marker.
                    }
                    cells += ratatui::text::Span::raw(ch.to_string()).width();
                    cells <= column
                })
                .count();
            field.cursor = (line.start + chars).min(editor.end_of(row));
        }
    }
    /// The trimmed value of the field labelled `label`; every form reads its own labels.
    pub fn get(&self, label: &str) -> &str {
        self.field(label).value.trim()
    }

    pub(crate) fn field(&self, label: &str) -> &Field {
        self.fields
            .iter()
            .find(|field| field.label == label)
            .unwrap_or_else(|| panic!("{} has no field {label:?}", self.title))
    }
    pub fn key(&mut self, key: KeyEvent) {
        if matches!(
            self.kind,
            DialogKind::Inspect {
                search_active: false,
                ..
            }
        ) {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.scroll = self.scroll.saturating_sub(1);
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.scroll = (self.scroll + 1).min(self.max_scroll);
                    return;
                }
                KeyCode::Home => {
                    self.scroll = 0;
                    return;
                }
                KeyCode::End => {
                    self.scroll = self.max_scroll;
                    return;
                }
                _ => {}
            }
        }
        let visible = self.visible_fields();
        let editor = self.editing_lines();
        match key.code {
            KeyCode::Tab | KeyCode::Down
                if !visible.is_empty() && (key.code == KeyCode::Tab || !editor) =>
            {
                self.focus = if self.focus + 1 == visible.end {
                    visible.start
                } else {
                    self.focus + 1
                };
            }
            KeyCode::BackTab | KeyCode::Up
                if !visible.is_empty() && (key.code == KeyCode::BackTab || !editor) =>
            {
                self.focus = if self.focus == visible.start {
                    visible.end - 1
                } else {
                    self.focus - 1
                };
            }
            KeyCode::Down | KeyCode::Char('j') if self.fields.is_empty() => {
                self.scroll = (self.scroll + 1).min(self.max_scroll)
            }
            KeyCode::Up | KeyCode::Char('k') if self.fields.is_empty() => {
                self.scroll = self.scroll.saturating_sub(1)
            }
            KeyCode::PageDown if !editor => self.scroll = (self.scroll + 8).min(self.max_scroll),
            KeyCode::PageUp if !editor => self.scroll = self.scroll.saturating_sub(8),
            KeyCode::Home if self.fields.is_empty() => self.scroll = 0,
            KeyCode::End if self.fields.is_empty() => self.scroll = self.max_scroll,
            _ => {
                if let Some(field) = self.fields.get_mut(self.focus) {
                    let before = field.value.clone();
                    field.key(key);
                    if field.value != before {
                        if !field.choices.is_empty() {
                            self.choice_changed();
                        }
                        self.error.clear();
                        if self.discussion.is_none() {
                            self.scroll = 0;
                        }
                        if let DialogKind::Inspect {
                            match_sequence,
                            search,
                            excerpt,
                            ..
                        } = &mut self.kind
                        {
                            *match_sequence = None;
                            *search = Default::default();
                            excerpt.clear();
                        }
                    }
                }
            }
        }
    }
    pub fn read_only(&self) -> bool {
        matches!(
            self.kind,
            DialogKind::Readiness
                | DialogKind::ProjectKnowledge
                | DialogKind::QueueReviewPending
                | DialogKind::QueueReview { .. }
                | DialogKind::BreakdownPending
                | DialogKind::OpsPending
                | DialogKind::FullText
                | DialogKind::Help
                | DialogKind::About
                | DialogKind::Events
                | DialogKind::Inspect { .. }
        )
    }

    /// The field that sets where to insert a task.
    pub fn position_field(&self) -> Option<usize> {
        self.visible_fields()
            .find(|&index| self.fields[index].label == crate::forms::BEFORE)
    }

    pub fn paste(&mut self, text: &str) {
        if !text.is_empty() {
            self.error.clear();
            if self.discussion.is_none() {
                self.scroll = 0;
            }
            if let DialogKind::Inspect {
                match_sequence,
                search,
                excerpt,
                ..
            } = &mut self.kind
            {
                *match_sequence = None;
                *search = Default::default();
                excerpt.clear();
            }
        }
        if let Some(field) = self.fields.get_mut(self.focus)
            && field.paste(text)
        {
            self.error = format!(
                "{}: paste shortened to the {FIELD_CHAR_LIMIT}-character limit",
                field.label
            );
        }
    }
}

/// What a confirmed Build cache dialog will do.
#[derive(Clone, Debug)]
pub struct BuildCachePlan {
    pub expected: crate::application::configuration::CacheMaintenance,
    pub command: Option<String>,
    pub timeout_ms: i64,
    pub saved_message: &'static str,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn criteria_keep_old_embedded_breaks_and_split_new_breaks() {
        let mut field =
            Field::criteria("Criteria", &["First\ncontinued".into(), "Second  ".into()]);
        field.cursor = 0;
        field.paste("  新  \r\n\r\n");
        field.key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
        field.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        field.paste("Third");
        assert_eq!(
            field.criterion_lines(),
            ["新", "First\ncontinued", "Second", "Third"]
        );
        field.cursor = "  新  \n\nFirst".chars().count();
        field.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(
            field.criterion_lines(),
            ["新", "Firstcontinued", "Second", "Third"]
        );
    }

    #[test]
    fn category_follows_kind_until_explicitly_changed() {
        use crate::forms::{CATEGORY, DEFAULT_CATEGORY, KIND};
        let mut dialog = Dialog::new(
            DialogKind::Task {
                id: Some(1),
                insert: false,
            },
            "Edit task",
            "",
            vec![Field::choice(KIND, &["AI", "Docs", "Human"], "AI")],
        );
        dialog.task_settings(
            String::new(),
            vec![Field::choice(
                CATEGORY,
                &[DEFAULT_CATEGORY, "code", "custom"],
                "code",
            )],
        );
        dialog.remember_category();
        dialog.click_field(0);
        assert_eq!(dialog.get(CATEGORY), DEFAULT_CATEGORY);
        dialog.click_field(0);
        assert_eq!(dialog.get(CATEGORY), DEFAULT_CATEGORY);
        dialog.click_field(0);
        assert_eq!(dialog.get(CATEGORY), "code");
        dialog.click_field(1);
        dialog.click_field(0);
        assert_eq!(dialog.get(CATEGORY), "custom");
    }
}
