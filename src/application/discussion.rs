//! A task's discussion: topics with plain messages, each attributed to its author's role.
use super::{
    escalation::Escalation,
    execution::Run,
    interventions::{self, Intervention},
    lifecycle::{Action, State},
    *,
};
use std::fmt::Write;

pub(crate) const DISCUSSION_TASK_CHANGED: &str = "Task changed or does not exist in this project";
const QUEUE_PLANNER_AUTHOR_PREFIX: &str = "queue planner ";
/// The roles an AI actor's name can carry.
const AGENT_ROLES: [&str; 7] = [
    "planner",
    "worker",
    "reviewer",
    "judge",
    "remediator",
    "ops",
    "ktask",
];

#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub total: i64,
    pub new: i64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Topic {
    pub id: i64,
    pub title: String,
    pub messages: Vec<Message>,
    #[serde(skip)]
    pub(crate) unread: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Message {
    pub id: i64,
    pub revision: i64,
    pub role: &'static str,
    pub author_kind: String,
    pub author: String,
    pub body: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct Posted {
    pub topic: i64,
    pub message: i64,
}

impl Service {
    pub fn discussion(&self, task: i64) -> Result<Vec<Topic>> {
        let tx = self.db.connection().unchecked_transaction()?;
        require(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND project_id=?2 AND lifecycle<>'deleted')",
            params![task,self.project_id], |row| row.get(0),
        )?, "Task does not exist in this project")?;
        let topics = topics(&tx, task)?;
        tx.commit()?;
        Ok(topics)
    }

    /// Acknowledge only the displayed snapshot. A later append stays new and an
    /// older snapshot cannot move the read position backwards.
    pub(crate) fn mark_discussion_seen(&self, task: i64, topics: &[Topic]) -> Result<bool> {
        if !matches!(self.actor.kind, ActorKind::Human) {
            return Ok(false);
        }
        let Some(latest) = topics
            .iter()
            .flat_map(|topic| &topic.messages)
            .filter(|message| message.author_kind == "ai")
            .map(|message| message.id)
            .max()
        else {
            return Ok(false);
        };
        let changed = self.db.connection().execute(
            "INSERT INTO discussion_reads(task_id, seen_message_id)
             SELECT id, ?3 FROM tasks WHERE id=?1 AND project_id=?2 AND lifecycle<>'deleted'
             ON CONFLICT(task_id) DO UPDATE SET seen_message_id=excluded.seen_message_id
             WHERE excluded.seen_message_id > discussion_reads.seen_message_id",
            params![task, self.project_id, latest],
        )?;
        Ok(changed > 0)
    }

    /// A topic view acknowledges only the AI messages in this topic's displayed snapshot.
    pub(crate) fn mark_topic_seen(&self, task: i64, topic: &Topic) -> Result<bool> {
        if !topic.unread || !matches!(self.actor.kind, ActorKind::Human) {
            return Ok(false);
        }
        let Some(latest) = topic.messages.iter().rev().find(|m| m.author_kind == "ai") else {
            return Ok(false);
        };
        let changed = self.db.connection().execute(
            "INSERT INTO discussion_topic_reads(topic_id,seen_message_id)
             SELECT d.id,?3 FROM discussion_topics d JOIN tasks t ON t.id=d.task_id
             WHERE d.id=?2 AND t.id=?1 AND t.project_id=?4 AND t.lifecycle<>'deleted'
             ON CONFLICT(topic_id) DO UPDATE SET seen_message_id=excluded.seen_message_id
             WHERE excluded.seen_message_id > discussion_topic_reads.seen_message_id",
            params![task, topic.id, latest.id, self.project_id],
        )?;
        Ok(changed > 0)
    }

    pub(crate) fn discussion_version(&self, task: i64) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT row_version FROM tasks WHERE id=?1 AND project_id=?2 AND lifecycle<>'deleted'",
            params![task, self.project_id],
            |row| row.get(0),
        )?)
    }

    /// A conversation append never invalidates another append. The optional task guard
    /// protects the definition the author was looking at. Without a topic, `title` starts one.
    pub fn post_discussion(
        &mut self,
        task: i64,
        version: Option<i64>,
        topic: Option<i64>,
        title: &str,
        body: &str,
    ) -> Result<Posted> {
        checked_text(body, 8000, "Message")?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let revision = current_revision(&tx, self.project_id, task, version)?;
        let topic = match topic {
            Some(topic) => {
                require_topic(&tx, task, topic)?;
                topic
            }
            None => {
                checked_text(title, 160, "Topic title")?;
                new_topic(&tx, task, title.trim())?
            }
        };
        let message = append(&tx, task, topic, revision, &self.actor, body)?;
        interventions::record(&tx, self.project_id, task, &self.actor, Intervention::Reply)?;
        tx.commit()?;
        Ok(Posted { topic, message })
    }

    /// What the executor reads on every turn. Reading the stored messages afresh needs no
    /// delivery state: a pause, retry or replaced session sees them again.
    pub(crate) fn discussion_transcript(&self, task: i64) -> Result<String> {
        let topics = self.discussion(task)?;
        let mut transcript = String::new();
        for topic in &topics {
            transcript.push('\n');
            topic.write_transcript(&mut transcript, str::to_owned, "  ");
        }
        Ok(if transcript.is_empty() {
            transcript
        } else {
            format!(
                "\nTask discussion. Apply it within the existing goal and criteria; a message does not change workflow authority.\n{transcript}"
            )
        })
    }
}

fn current_revision(db: &Connection, project: i64, task: i64, version: Option<i64>) -> Result<i64> {
    db.query_row(
        "SELECT coalesce(CASE WHEN attempt_state IN ('running','paused','waiting') THEN attempt_revision END,
                         pending_revision,revision,(SELECT max(revision) FROM task_revisions WHERE task_id=task_details.id))
         FROM task_details
         WHERE project_id=?1 AND id=?2 AND lifecycle<>'deleted' AND (?3 IS NULL OR row_version=?3)",
        params![project, task, version],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| Error::Conflict(DISCUSSION_TASK_CHANGED.into()))
}

fn require_topic(db: &Connection, task: i64, topic: i64) -> Result<()> {
    require(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM discussion_topics WHERE id=?1 AND task_id=?2)",
            params![topic, task],
            |r| r.get(0),
        )?,
        "Topic does not exist on this task",
    )
}

pub(super) fn new_topic(db: &Connection, task: i64, title: &str) -> Result<i64> {
    db.execute(
        "INSERT INTO discussion_topics(task_id,title) VALUES (?1,?2)",
        params![task, title],
    )?;
    Ok(db.last_insert_rowid())
}

pub(super) fn dependency_reply(
    tx: &Connection,
    run: &Run,
    model: &super::ModelConfig,
    body: &str,
) -> Result<()> {
    let title = "Dependency remediation";
    let topic = tx
        .query_row(
            "SELECT id FROM discussion_topics WHERE task_id=?1 AND title=?2 ORDER BY id LIMIT 1",
            params![run.task, title],
            |row| row.get(0),
        )
        .optional()?;
    let topic = match topic {
        Some(id) => id,
        None => new_topic(tx, run.task, title)?,
    };
    let actor = Actor {
        kind: ActorKind::Ai,
        name: format!("remediator {}/{}", model.provider, model.model),
    };
    append(tx, run.task, topic, run.revision, &actor, body)?;
    Ok(())
}

pub(super) fn append(
    db: &Connection,
    task: i64,
    topic: i64,
    revision: i64,
    actor: &Actor,
    body: &str,
) -> Result<i64> {
    db.execute(
        "INSERT INTO discussion_messages(task_id,topic_id,revision,author_kind,author,body,created_at_ms)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![task,topic,revision,actor.kind.as_str(),actor.name,body.trim(),now_ms()],
    )?;
    Ok(db.last_insert_rowid())
}

/// A person is the owner. An agent's recorded name carries its role ("queue planner
/// codex/x"); any other AI actor is ops.
fn role(author_kind: &str, author: &str) -> &'static str {
    if author_kind == "human" {
        return "owner";
    }
    author
        .split_whitespace()
        .find_map(|word| {
            AGENT_ROLES
                .into_iter()
                .find(|role| word.eq_ignore_ascii_case(role))
        })
        .unwrap_or("ops")
}

/// What a message is about: its first line, shortened.
pub(super) fn subject(text: &str) -> String {
    excerpt(
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default(),
        80,
    )
}

/// A hash, UUID or run key: eight or more hexadecimal digits with both a number and a letter
/// a-f. Dates and plain numbers an owner writes are not keys.
fn machine_word(word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    word.len() >= 8
        && word.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && word.chars().any(|c| c.is_ascii_digit())
        && word.chars().any(|c| matches!(c, 'a'..='f' | 'A'..='F'))
}

/// Topics stored with a machine-made title (for example "Queue review 7b5409ee…") are
/// shown by what they are about: the words before the key, then the opening message.
fn readable_title(title: &str, opening: Option<&Message>) -> String {
    if !title.split_whitespace().any(machine_word) {
        return title.to_owned();
    }
    let prefix = title
        .split_whitespace()
        .take_while(|word| !machine_word(word))
        .collect::<Vec<_>>()
        .join(" ");
    let prefix = prefix.trim_end_matches(':');
    match (prefix, opening.map(|message| subject(&message.body))) {
        ("", Some(subject)) if !subject.is_empty() => subject,
        (prefix, Some(subject)) if !subject.is_empty() => format!("{prefix}: {subject}"),
        ("", _) => "Discussion".to_owned(),
        (prefix, _) => prefix.to_owned(),
    }
}

fn checked_text(text: &str, limit: usize, label: &str) -> Result<()> {
    require(
        !text.trim().is_empty() && text.chars().count() <= limit,
        &format!("{label} must contain 1 to {limit} characters"),
    )
}

fn excerpt(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut result = chars.by_ref().take(limit).collect::<String>();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

pub(super) fn topics(db: &Connection, task: i64) -> Result<Vec<Topic>> {
    let list = db
        .prepare(
            "SELECT t.id,t.title,max(coalesce(d.seen_message_id,0),coalesce(r.seen_message_id,0))
             FROM discussion_topics t
             LEFT JOIN discussion_reads d ON d.task_id=t.task_id
             LEFT JOIN discussion_topic_reads r ON r.topic_id=t.id
             WHERE t.task_id=?1 ORDER BY t.id",
        )?
        .query_map([task], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut messages = db.prepare(
        "SELECT id,revision,author_kind,author,body,created_at_ms
         FROM discussion_messages WHERE task_id=?1 AND topic_id=?2 ORDER BY id",
    )?;
    list.into_iter()
        .map(|(id, title, seen)| {
            let messages: Vec<Message> = messages
                .query_map(params![task, id], |r| {
                    let author_kind: String = r.get(2)?;
                    let author: String = r.get(3)?;
                    Ok(Message {
                        id: r.get(0)?,
                        revision: r.get(1)?,
                        role: role(&author_kind, &author),
                        author_kind,
                        author,
                        body: r.get(4)?,
                        created_at_ms: r.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(Topic {
                id,
                title: readable_title(&title, messages.first()),
                unread: messages
                    .iter()
                    .rev()
                    .take_while(|m| m.id > seen)
                    .any(|m| m.author_kind == "ai"),
                messages,
            })
        })
        .collect()
}

impl Message {
    /// The role, then what else the recorded name says: "owner (Mira)", "planner (codex/x)".
    pub(crate) fn byline(&self) -> String {
        let detail: Vec<_> = self
            .author
            .split_whitespace()
            .filter(|word| !word.eq_ignore_ascii_case(self.role))
            .collect();
        if detail.is_empty() {
            self.role.to_owned()
        } else {
            format!("{} ({})", self.role, detail.join(" "))
        }
    }
}

impl Topic {
    pub(crate) fn write_transcript(
        &self,
        output: &mut String,
        sanitise: impl Fn(&str) -> String,
        indent: &str,
    ) {
        writeln!(output, "Topic #{} · {}", self.id, sanitise(&self.title)).unwrap();
        for entry in &self.messages {
            let heading = format!("#{} · v{} · {}", entry.id, entry.revision, entry.byline());
            writeln!(output, "\n{indent}{}", sanitise(&heading)).unwrap();
            for line in entry.body.lines() {
                writeln!(output, "{indent}{indent}{}", sanitise(line)).unwrap();
            }
        }
    }
}

impl Service {
    /// A review question escalates its task: it returns to draft until the owner replies.
    /// Work already started cannot return, so a question about it is only posted. Publish
    /// all outcomes and questions or none; a retry after losing the report finds a question
    /// already asked.
    pub(crate) fn finish_queue_review(
        &mut self,
        snapshot: super::queue_review::Snapshot,
        model: ModelConfig,
        proposal: super::queue_review::Proposal,
        due: bool,
        may_approve: bool,
        decisions: &super::queue_review::Decisions,
    ) -> Result<super::queue_review::Review> {
        use super::queue_review::Snapshot;

        snapshot.validate(&proposal)?;
        let reversals = decisions.named(&proposal.reversals)?;
        let executor = self.default_executor()?;
        for question in &proposal.questions {
            checked_text(&question.question, 4000, "Queue review question")?;
        }
        let snapshot_id = snapshot.id();
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = Snapshot::read(&tx, self.project_id, due, may_approve)?;
        let mut current_snapshot = snapshot.matches(&current, &proposal).then(|| current.id());
        let mut published = super::queue_review::Published::default();
        if current_snapshot.is_some() {
            let actor = Actor {
                kind: ActorKind::Ai,
                name: format!(
                    "{QUEUE_PLANNER_AUTHOR_PREFIX}{}/{}",
                    model.provider, model.model
                ),
            };
            for question in &proposal.questions {
                let escalation = Escalation {
                    author: actor.name.clone(),
                    concern: question.concern.clone(),
                    question: question.question.clone(),
                    setup_problem: None,
                };
                published.discussion.push(publish_question(
                    &tx,
                    self.project_id,
                    question,
                    &escalation,
                )?);
            }
            published.outcomes = snapshot.apply(&tx, &proposal, &actor)?;
            for (commit, reversal) in reversals {
                published
                    .reversals
                    .push(super::queue_review::file_reconciliation(
                        &tx,
                        self.project_id,
                        &executor,
                        commit,
                        &reversal.task,
                        &actor,
                    )?);
            }
            if let Some(head) = &decisions.head {
                tx.execute(
                    "INSERT INTO decision_reviews(project_id,commit_oid) VALUES (?1,?2)
                     ON CONFLICT(project_id) DO UPDATE SET commit_oid=excluded.commit_oid",
                    params![self.project_id, head],
                )?;
            }
            current_snapshot = Some(Snapshot::read(&tx, self.project_id, due, may_approve)?.id());
        }
        tx.commit()?;
        Ok(snapshot.finish(snapshot_id, model, proposal, current_snapshot, published))
    }
}

fn publish_question(
    tx: &Transaction<'_>,
    project: i64,
    question: &super::queue_review::Question,
    escalation: &Escalation,
) -> Result<super::queue_review::DiscussionReceipt> {
    let task = question.task_id;
    let line = escalation.line();
    let asked: Option<(i64, i64)> = tx
        .query_row(
            "SELECT m.topic_id,m.id FROM task_details t
             JOIN discussion_messages m ON m.task_id=t.id
             LEFT JOIN escalations e ON e.message_id=m.id
             WHERE t.id=?1 AND (t.escalation IS NOT NULL AND e.revision=t.pending_revision
                 OR m.author_kind='ai' AND m.author=?2 AND m.body=?3)
             ORDER BY m.id DESC LIMIT 1",
            params![task, escalation.author, line],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    // The state machine says whether the task can wait as a draft: one already is, and
    // pending work returns to draft. Work that has started only gets the question posted.
    let state: String = tx.query_row(
        "SELECT status FROM task_details WHERE id=?1",
        [task],
        |row| row.get(0),
    )?;
    let state = State::of(&state);
    let startable = state == State::NeedsApproval || state.planner_allows(Action::ReturnToDraft);
    let (topic_id, message_id) = match asked {
        Some(asked) => asked,
        None if startable => {
            let asked = super::escalation::ask(tx, project, task, escalation, None)?;
            tx.execute(
                "UPDATE tasks SET row_version=row_version+1,updated_at_ms=?2 WHERE id=?1",
                params![task, now_ms()],
            )?;
            asked
        }
        None => {
            let title = format!("Queue review: {}", subject(&line));
            let topic = new_topic(tx, task, &title)?;
            let author = Actor {
                kind: ActorKind::Ai,
                name: escalation.author.clone(),
            };
            (
                topic,
                append(tx, task, topic, question.revision, &author, &line)?,
            )
        }
    };
    Ok(super::queue_review::DiscussionReceipt {
        task_id: task,
        topic_id,
        message_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(scratch: &crate::scratch::Scratch) -> Result<(Service, Service, i64)> {
        let root = scratch.path().join("project");
        std::fs::create_dir(&root)?;
        let state = scratch.path().join("state");
        let mut owner = Service::open(Database::open_in(&state)?, &root, None)?;
        let ai = Service::find(Database::open_in(&state)?, &root)?.unwrap();
        let task = owner.create(
            &[Definition {
                title: "Readable discussion".into(),
                goal: "Talk plainly".into(),
                kind: Kind::Human,
                category: None,
                lenses: None,
                criteria: vec!["Messages are plain".into()],
                executor: None,
                attempt_limit: None,
                timeout_ms: None,
                stage_timeout_ms: None,
                check_runs: 1,
            }],
            None,
            true,
        )?[0];
        Ok((owner, ai, task))
    }

    #[test]
    fn every_message_carries_its_authors_role_and_an_ai_is_never_the_owner() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let (mut owner, mut ai, task) = fixture(&scratch)?;
        let topic = owner
            .post_discussion(task, None, None, "Roles", "From the owner")?
            .topic;
        for name in [
            "queue planner codex/x",
            "execution worker",
            "reviewer",
            "final judge",
            "remediator claude/y",
            "ops",
            "ktask",
            "owner",
        ] {
            ai.set_actor(Actor {
                kind: ActorKind::Ai,
                name: name.into(),
            })?;
            ai.post_discussion(task, None, Some(topic), "", "From an agent")?;
        }
        let bylines: Vec<_> = owner.discussion(task)?[0]
            .messages
            .iter()
            .map(Message::byline)
            .collect();
        assert_eq!(
            bylines,
            [
                "owner",
                "planner (queue codex/x)",
                "worker (execution)",
                "reviewer",
                "judge (final)",
                "remediator (claude/y)",
                "ops",
                "ktask",
                "ops (owner)",
            ]
        );
        assert!(
            owner
                .post_discussion(task, None, Some(topic), "", "  ")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn machine_titles_are_shown_by_what_the_topic_is_about() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let (mut owner, _, task) = fixture(&scratch)?;
        let body = "Which report behavior should change?\nMore detail.";
        for title in [
            "Queue review 7b5409ee1f0c",
            "Output paths",
            "Release 2026-12-08",
            "Issue 12345678",
        ] {
            owner.post_discussion(task, None, None, title, body)?;
        }

        let titles: Vec<_> = owner
            .discussion(task)?
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(
            titles,
            [
                "Queue review: Which report behavior should change?",
                "Output paths",
                "Release 2026-12-08",
                "Issue 12345678"
            ]
        );
        Ok(())
    }

    #[test]
    fn reading_a_topic_leaves_other_topics_and_concurrent_replies_unread() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let (mut owner, mut ai, task) = fixture(&scratch)?;
        ai.set_actor(Actor {
            kind: ActorKind::Ai,
            name: "worker".into(),
        })?;
        ai.post_discussion(task, None, None, "First", "Earlier topic")?;
        let second = ai.post_discussion(task, None, None, "Second", "New topic")?;
        let snapshot = owner.discussion(task)?;
        assert!(snapshot.iter().all(|topic| topic.unread));
        ai.post_discussion(task, None, Some(second.topic), "", "New reply")?;
        assert!(!ai.mark_topic_seen(task, &snapshot[1])?);
        assert!(owner.mark_topic_seen(task, &snapshot[1])?);
        assert_eq!(owner.task(task)?.unwrap().discussion.new, 2);

        let latest = owner.discussion(task)?;
        assert!(latest.iter().all(|topic| topic.unread));
        assert!(owner.mark_topic_seen(task, &latest[1])?);
        assert!(!owner.mark_topic_seen(task, &snapshot[1])?);
        let viewed = owner.discussion(task)?;
        assert!(viewed[0].unread);
        assert!(!viewed[1].unread);
        assert_eq!(owner.task(task)?.unwrap().discussion.new, 1);

        assert!(owner.mark_discussion_seen(task, &viewed)?);
        assert!(owner.discussion(task)?.iter().all(|topic| !topic.unread));
        assert_eq!(owner.task(task)?.unwrap().discussion.new, 0);
        Ok(())
    }

    #[test]
    fn delayed_discussion_read_keeps_concurrent_posts_new_and_never_rewinds() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let (mut owner, mut ai, task) = fixture(&scratch)?;
        ai.set_actor(Actor {
            kind: ActorKind::Ai,
            name: "worker".into(),
        })?;
        let first = ai.post_discussion(task, None, None, "Updates", "Worker update")?;
        let older = owner.discussion(task)?;
        ai.post_discussion(task, None, Some(first.topic), "", "Worker update")?;
        let newer = owner.discussion(task)?;

        assert!(owner.mark_discussion_seen(task, &older)?);
        assert_eq!(owner.task(task)?.unwrap().discussion.new, 1);
        assert!(owner.mark_discussion_seen(task, &newer)?);
        assert!(!owner.mark_discussion_seen(task, &older)?);
        assert_eq!(owner.task(task)?.unwrap().discussion.new, 0);
        Ok(())
    }
}
