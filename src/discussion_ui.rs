//! A task's discussion workspace. Read receipts follow the thread on screen.
use crate::{
    app::Action,
    application::{
        Service,
        discussion::{Message, Topic},
    },
    clock::format_local,
    dialog::{Dialog, DialogKind, Field},
    presentation::task_text::brief_text,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;

pub(crate) const MESSAGE: &str = "Message";
const TITLE: &str = "Topic title";
const BODY: &str = "Body";

pub(crate) struct Workspace {
    pub topics: Vec<Topic>,
    pub selected: Option<i64>,
    pub expanded_brief: bool,
    pub agent_brief: String,
    pub topic_offset: usize,
    pub brief_scroll: usize,
    pub max_brief_scroll: usize,
    pub page_rows: i32,
    pub rendered: crate::ui::DiscussionThread,
    pub(crate) data_version: i64,
    version: i64,
    drafts: HashMap<Option<i64>, (i64, Vec<Field>)>,
}

impl Workspace {
    pub fn current(&self) -> Option<&Topic> {
        self.topics
            .iter()
            .find(|topic| Some(topic.id) == self.selected)
    }

    pub fn neighbor(&self, delta: isize) -> Option<i64> {
        let index = self.topics.iter().position(|t| Some(t.id) == self.selected);
        let next = index.map_or(0, |i| i.saturating_add_signed(delta));
        self.topics.get(next).map(|t| t.id)
    }

    pub fn key(&self, key: KeyEvent) -> Option<Action> {
        match (key.modifiers, key.code) {
            (KeyModifiers::CONTROL, KeyCode::Char('b')) => Some(Action::DiscussionBrief),
            (_, KeyCode::Esc) if self.expanded_brief => Some(Action::DiscussionBrief),
            (_, KeyCode::PageUp) => Some(Action::Scroll(-self.page_rows)),
            (_, KeyCode::PageDown) => Some(Action::Scroll(self.page_rows)),
            _ if self.expanded_brief => None,
            (KeyModifiers::CONTROL, KeyCode::Char('n')) => Some(Action::DiscussionTopic(None)),
            (KeyModifiers::ALT, KeyCode::Up | KeyCode::Down) => self
                .neighbor(if key.code == KeyCode::Up { -1 } else { 1 })
                .map(|id| Action::DiscussionTopic(Some(id))),
            _ => None,
        }
    }
}

fn plain(error: crate::storage::Error) -> String {
    error.into_message()
}

fn fields(selected: Option<i64>) -> Vec<Field> {
    if selected.is_some() {
        vec![Field::multiline(MESSAGE, "")]
    } else {
        vec![Field::text(TITLE, ""), Field::multiline(BODY, "")]
    }
}

fn topics(service: &Service, task: i64) -> Result<Vec<Topic>, String> {
    let mut topics = service.discussion(task).map_err(plain)?;
    // Topic ids are assigned on creation. A reply never changes a topic's place.
    topics.reverse();
    Ok(topics)
}

fn brief(service: &Service, task: i64) -> Result<(String, String), String> {
    let Some(brief) = service.brief(task).map_err(plain)? else {
        return Ok(("No brief yet.".into(), "No brief yet.".into()));
    };
    Ok((
        brief_text(&brief, visible),
        visible(&service.brief_prompt(task, brief.version).map_err(plain)?),
    ))
}

pub(crate) fn show(
    service: &Service,
    task: i64,
    selected: Option<i64>,
) -> Result<(Dialog, bool), String> {
    let data_version = service.data_version().map_err(plain)?;
    let topics = topics(service, task)?;
    let selected = selected.or_else(|| topics.first().map(|t| t.id));
    let mut dialog = Dialog::new(
        DialogKind::Discussion { task },
        &format!("Task #{task} · Discussion"),
        "",
        fields(selected),
    );
    let (preview, agent_brief) = brief(service, task)?;
    dialog.pinned = preview;
    dialog.scroll = usize::MAX;
    let mut state = Workspace {
        topics,
        selected,
        expanded_brief: false,
        agent_brief,
        topic_offset: 0,
        brief_scroll: 0,
        max_brief_scroll: 0,
        page_rows: 1,
        rendered: Default::default(),
        data_version,
        version: service.discussion_version(task).map_err(plain)?,
        drafts: HashMap::new(),
    };
    let marked = mark(service, task, &mut state)?;
    dialog.discussion = Some(Box::new(state));
    Ok((dialog, marked))
}

fn mark(service: &Service, task: i64, state: &mut Workspace) -> Result<bool, String> {
    if state.expanded_brief {
        return Ok(false);
    }
    let Some(topic) = state
        .topics
        .iter_mut()
        .find(|t| Some(t.id) == state.selected && t.unread)
    else {
        return Ok(false);
    };
    let marked = service.mark_topic_seen(task, topic).map_err(plain)?;
    topic.unread = false;
    Ok(marked)
}

pub(crate) fn select(
    service: &Service,
    dialog: &mut Dialog,
    selected: Option<i64>,
) -> Result<bool, String> {
    let DialogKind::Discussion { task } = dialog.kind else {
        return Ok(false);
    };
    let state = dialog.discussion.as_mut().expect("discussion workspace");
    if state.selected == selected {
        return Ok(false);
    }
    let current_version = service.discussion_version(task).map_err(plain)?;
    let (version, next) = state
        .drafts
        .remove(&selected)
        .unwrap_or_else(|| (current_version, fields(selected)));
    let previous = std::mem::replace(&mut dialog.fields, next);
    if previous.iter().any(|f| !f.value.is_empty()) {
        state
            .drafts
            .insert(state.selected, (state.version, previous));
    }
    state.version = version;
    state.selected = selected;
    dialog.focus = 0;
    dialog.scroll = usize::MAX;
    dialog.error.clear();
    mark(service, task, state)
}

pub(crate) fn refresh(service: &Service, dialog: &mut Dialog) -> Result<bool, String> {
    let DialogKind::Discussion { task } = dialog.kind else {
        return Ok(false);
    };
    let state = dialog.discussion.as_mut().expect("discussion workspace");
    let data_version = service.data_version().map_err(plain)?;
    if state.data_version == data_version {
        return Ok(false);
    }
    let updated = topics(service, task)?;
    let (preview, agent_brief) = brief(service, task)?;
    if state.topics == updated
        && dialog.pinned == preview
        && state.agent_brief == agent_brief
        && !state
            .current()
            .is_some_and(|t| t.unread && !state.expanded_brief)
    {
        state.data_version = data_version;
        return Ok(false);
    }
    state.topics = updated;
    dialog.pinned = preview;
    state.agent_brief = agent_brief;
    mark(service, task, state)?;
    state.data_version = data_version;
    if dialog.scroll >= dialog.max_scroll {
        dialog.scroll = usize::MAX;
    }
    Ok(true)
}

pub(crate) fn apply(service: &mut Service, task: i64, dialog: &mut Dialog) -> Result<(), String> {
    let state = dialog.discussion.as_ref().expect("discussion workspace");
    let (version, topic) = (state.version, state.selected);
    let (title, body) = if topic.is_some() {
        ("", dialog.get(MESSAGE))
    } else {
        (dialog.get(TITLE), dialog.get(BODY))
    };
    if topic.is_none() && title.is_empty() {
        return Err("Give the topic a title first".into());
    }
    if body.is_empty() {
        return Err("Write a message first".into());
    }
    let posted = match service.post_discussion(task, Some(version), topic, title, body) {
        Ok(posted) => posted,
        Err(error) => {
            if let Ok(current) = service.discussion_version(task)
                && current != version
            {
                dialog.discussion.as_mut().unwrap().version = current;
                return Err("Task changed while you were editing. Save again to use the current task version.".into());
            }
            return Err(plain(error));
        }
    };
    let (mut next, _) = show(service, task, Some(posted.topic))?;
    if let Some(old) = dialog.discussion.take() {
        next.discussion.as_mut().unwrap().drafts = old.drafts;
    }
    *dialog = next;
    Ok(())
}

pub(crate) fn heading(message: &Message, now: i64) -> String {
    format!(
        "#{} · {} · {}",
        message.id,
        visible(&message.byline()),
        format_local(message.created_at_ms, now)
    )
}

pub(crate) fn visible(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}
