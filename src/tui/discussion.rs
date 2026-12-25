//! Discussion: what the screen has read of it, and where the owner is in it. Whoever opens a
//! topic, moves or reads the topics again does it here, so what follows from that, such as what
//! happens to the selected message and to an open summary, is said once.
use super::{List, data::Card};
use crate::{
    db::{Message, Summary, Topic},
    engine,
};
use anyhow::Result;

/// A new one is as opened from the tab: all topics, with the keys on them.
#[derive(Default)]
pub struct Discussion {
    pub topics: Vec<Topic>,
    /// Of the topic that was open at the last read, as the three below. Several keys can be handled
    /// before the next read, so an action takes `message` and `summary`, which give nothing of a
    /// topic that was left.
    pub messages: Vec<Message>,
    summary: Option<Summary>,
    /// Why the Lead's reply does not come yet.
    pub reply_waits: Option<String>,
    /// Why messages have no answer, if the Lead's reply failed.
    pub reply_failed: Option<String>,
    /// Only the topics of this task are listed.
    narrowed: Option<i64>,
    /// The open topic. None until the topics are read.
    topic: Option<i64>,
    /// Its newest message at the last read, 0 without any. None if it was not read since it was
    /// opened.
    newest: Option<i64>,
    /// The keys move through the messages, not the topics.
    on_messages: bool,
    in_summary: bool,
    /// The selected message, `usize::MAX` for the newest until the next read, and the first line
    /// of it in sight when it is taller than the pane.
    at: usize,
    line: usize,
    /// How far each message can be scrolled, as the last frame measured it.
    limits: Vec<usize>,
}

impl Discussion {
    /// The topics of one task, with this one open.
    pub fn about(task: i64, topic: i64) -> Self {
        let mut discussion = Self {
            narrowed: Some(task),
            ..Self::default()
        };
        discussion.open(topic);
        discussion
    }

    /// Opens a topic at its newest message.
    pub fn open(&mut self, topic: i64) {
        self.topic = Some(topic);
        self.newest = None;
        self.show_newest();
    }

    fn show_newest(&mut self) {
        self.in_summary = false;
        self.at = usize::MAX;
        self.line = 0;
    }

    /// The tab was chosen while Discussion is on screen: the owner keeps the topic and the place
    /// in it.
    pub fn tab_chosen(&mut self) {
        self.narrowed = None;
        self.on_messages = false;
        self.in_summary = false;
    }

    /// Another screen is chosen. On the return the same topic is open, as the tab opens it: at
    /// its newest message.
    pub fn leave(&mut self) {
        self.tab_chosen();
        if let Some(topic) = self.topic {
            self.open(topic);
        }
    }

    /// Lists only the topics of the open topic's task, or all of them again.
    pub fn narrow(&mut self) {
        self.narrowed = match self.narrowed {
            Some(_) => None,
            None => self.topic().and_then(|topic| topic.task),
        };
        self.on_messages = false;
    }

    /// Leaves what was entered last. The topic stays open.
    pub fn back(&mut self) {
        if self.in_summary {
            self.in_summary = false;
        } else if self.on_messages {
            self.on_messages = false;
        } else {
            self.narrowed = None;
        }
    }

    pub fn focus_messages(&mut self, on: bool) {
        self.on_messages = on;
    }

    pub fn switch_focus(&mut self) {
        self.on_messages = !self.on_messages;
    }

    pub fn switch_summary(&mut self) {
        self.in_summary = !self.in_summary;
        self.on_messages = true;
    }

    pub fn close_summary(&mut self) {
        self.in_summary = false;
    }

    pub fn select_message(&mut self, index: usize) {
        self.on_messages = true;
        if self.at != index {
            self.at = index;
            self.line = 0;
        }
    }

    /// Moves by a line within a message that is taller than the pane, and else by messages.
    pub fn move_by(&mut self, by: isize) {
        let limit = |index| self.limits.get(index).copied().unwrap_or(0);
        if by == 1 && self.line < limit(self.at) {
            self.line += 1;
        } else if by == -1 && self.line > 0 {
            self.line -= 1;
        } else {
            let last = self.messages.len().saturating_sub(1);
            let selected = self.at.saturating_add_signed(by).min(last);
            if selected != self.at || by != 1 && by != -1 {
                self.at = selected;
                // Moving back, and End, show the end of a long message; Home and moving on, its start.
                self.line = if by == -1 || by == isize::MAX {
                    limit(selected)
                } else {
                    0
                };
            }
        }
    }

    /// Takes how far each message can be scrolled in this frame. Returns the first line of the
    /// selected one to show.
    pub fn measured(&mut self, limits: Vec<usize>) -> usize {
        self.line = self.line.min(limits.get(self.at).copied().unwrap_or(0));
        self.limits = limits;
        self.line
    }

    pub fn narrowed(&self) -> Option<i64> {
        self.narrowed
    }

    pub fn topic(&self) -> Option<&Topic> {
        self.topics.iter().find(|t| Some(t.id) == self.topic)
    }

    pub fn on_messages(&self) -> bool {
        self.on_messages
    }

    /// The selected message.
    pub fn message(&self) -> Option<&Message> {
        let message = self.messages.get(self.at)?;
        (Some(message.topic) == self.topic).then_some(message)
    }

    /// The place of the selected message among the messages.
    pub fn selected(&self) -> usize {
        self.at
    }

    /// What agents read instead of the earlier messages, or why there is nothing.
    pub fn summary(&self) -> Option<&Summary> {
        let summary = self.summary.as_ref()?;
        (Some(summary.topic) == self.topic).then_some(summary)
    }

    /// The summary, while it is shown instead of the messages.
    pub fn open_summary(&self) -> Option<&Summary> {
        self.summary().filter(|_| self.in_summary)
    }

    /// Reads the topics and the open one again, and marks its messages as seen. Returns how many
    /// of them were new. `list` is the list of topics on the screen.
    pub(super) fn read(&mut self, card: &Card, list: &mut List) -> Result<i64> {
        let db = &card.db;
        self.topics = db.topics()?;
        if let Some(task) = self.narrowed {
            self.topics.retain(|t| t.task == Some(task));
        }
        // The open topic stays open when others are added or go. When it goes itself, the one
        // that takes its place in the list is opened.
        let last = self.topics.len().saturating_sub(1);
        let kept = self.topics.iter().position(|t| Some(t.id) == self.topic);
        list.selected = kept.unwrap_or(list.selected.min(last));
        let Some(topic) = self.topics.get_mut(list.selected) else {
            // Nothing is left to be at; the narrowing and the focus stay.
            *self = Self {
                narrowed: self.narrowed,
                on_messages: self.on_messages,
                ..Self::default()
            };
            return Ok(0);
        };
        let unread = std::mem::take(&mut topic.unread);
        let (id, task) = (topic.id, topic.task);
        if kept.is_none() {
            self.open(id);
        }

        let before = self.message().map(|m| m.id);
        self.messages = db.messages("m.topic = ?1", id)?;
        // A message that arrives in the open topic is selected, so it comes into view. Ids only
        // grow, so a deletion never looks like an arrival.
        let newest = self.messages.last().map_or(0, |m| m.id);
        if self.newest.is_some_and(|known| newest > known) {
            self.show_newest();
        } else if let Some(at) = self
            .messages
            .iter()
            .position(|message| Some(message.id) == before)
        {
            // The selected message stays selected when others before it come or go; one that
            // went leaves the selection at its place.
            self.at = at;
        }
        self.newest = Some(newest);
        self.at = self.at.min(self.messages.len().saturating_sub(1));
        if before != self.message().map(|m| m.id) {
            self.line = 0;
        }

        self.summary = db
            .summaries("t.id = ?1", id)?
            .pop()
            .filter(|s| s.upto > 0 || s.missed.is_some());
        self.in_summary &= self.summary.is_some();

        (self.reply_waits, self.reply_failed) = (None, None);
        if engine::replying(&card.project) {
            let waits =
                db.query_steps("WHERE by_reply AND state='waiting' AND task IS ?1", [task])?;
            self.reply_waits = waits.into_iter().next().map(|s| s.sentence);
        } else if self.messages.iter().any(|m| !m.answered) {
            self.reply_failed = engine::reply_failed(&card.project, db, &card.runner)?;
        }
        db.conn.execute(
            "UPDATE messages SET seen=1 WHERE topic=?1 AND NOT seen",
            [id],
        )?;
        Ok(unread)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_read_of_a_topic_can_be_acted_on_once_another_is_open() {
        let mut discussion = Discussion {
            messages: vec![Message {
                topic: 1,
                ..Message::default()
            }],
            summary: Some(Summary {
                topic: 1,
                ..Summary::default()
            }),
            ..Discussion::default()
        };
        discussion.open(1);
        discussion.move_by(isize::MIN);
        discussion.switch_summary();
        assert!(discussion.message().is_some() && discussion.open_summary().is_some());

        // The same keys on another topic, before it is read.
        discussion.open(2);
        discussion.move_by(isize::MIN);
        discussion.switch_summary();
        assert!(discussion.message().is_none());
        assert!(discussion.summary().is_none() && discussion.open_summary().is_none());
    }
}
