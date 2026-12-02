//! Task-owned discussion, revision-scoped planner input, and attempt-scoped delivery receipts.
use super::{
    execution::{Run, Step},
    *,
};
use serde::Deserialize;
use std::fmt::Write;

stored_names! {
    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MessageKind {
        Comment => "comment",
        Question => "question",
        Answer => "answer",
        Proposal => "proposal",
        Decision => "decision",
        Constraint => "constraint",
        Hint => "hint",
        Critique => "critique",
    }
}

stored_names! {
    pub enum PlanningMode {
        Discuss => "discuss",
        Challenge => "challenge",
    }
}

#[derive(Debug, Serialize)]
pub struct Topic {
    pub id: i64,
    pub title: String,
    pub origin: Option<Origin>,
    pub messages: Vec<Message>,
}

#[derive(Debug, Serialize)]
pub struct Origin {
    pub topic: i64,
    pub message: Box<Message>,
}

#[derive(Debug, Serialize)]
pub struct Message {
    pub id: i64,
    pub revision: i64,
    pub author_kind: String,
    pub author: String,
    pub kind: MessageKind,
    pub body: String,
    pub reply_to: Option<i64>,
    pub created_at_ms: i64,
    pub unanswered: bool,
    pub planning: Option<String>,
    pub attempt: Option<i64>,
    pub delivery: Option<String>,
    pub delivered_step: Option<i64>,
    pub planner_error: Option<String>,
}

#[derive(Clone, Copy)]
pub struct Post<'a> {
    pub kind: MessageKind,
    pub body: &'a str,
    pub reply_to: Option<i64>,
    pub planning: Option<PlanningMode>,
}

#[derive(Debug, Serialize)]
pub struct Posted {
    pub topic: i64,
    pub message: i64,
    pub planning: bool,
    pub attempt: Option<i64>,
}

pub(crate) struct Request {
    pub id: i64,
    pub task: i64,
    pub topic: i64,
    pub revision: i64,
    pub source: i64,
    pub mode: PlanningMode,
    pub attempt: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlannerReply {
    pub messages: Vec<PlannerMessage>,
    pub brief: Option<String>,
    pub references: Vec<i64>,
    pub executor_input: Option<String>,
    #[serde(default)]
    pub knowledge: Option<KnowledgeProposal>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KnowledgeProposal {
    pub advice: knowledge::Advice,
    pub source_message: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlannerMessage {
    pub kind: MessageKind,
    pub body: String,
    pub reply_to: Option<i64>,
}

pub(crate) enum Boundary {
    Input,
    Planning,
    Closed,
}

struct Scope {
    revision: i64,
    active: Option<i64>,
    receiving: Option<i64>,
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

    pub(crate) fn discussion_version(&self, task: i64) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT row_version FROM tasks WHERE id=?1 AND project_id=?2 AND lifecycle<>'deleted'",
            params![task, self.project_id],
            |row| row.get(0),
        )?)
    }

    /// A conversation append never invalidates another append. The optional task guard
    /// protects the definition/attempt the author was looking at.
    pub fn post_discussion(
        &mut self,
        task: i64,
        version: Option<i64>,
        topic: Option<i64>,
        title: &str,
        post: Post<'_>,
    ) -> Result<Posted> {
        checked_text(post.body, 8000, "Message")?;
        require(
            post.kind != MessageKind::Critique,
            "Request a planner challenge to add a critique",
        )?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let scope = scope(&tx, self.project_id, task, version)?;
        let topic = match topic {
            Some(topic) => {
                require_topic(&tx, task, topic)?;
                topic
            }
            None => {
                checked_text(title, 160, "Topic title")?;
                tx.execute(
                    "INSERT INTO discussion_topics(task_id,title) VALUES (?1,?2)",
                    params![task, title.trim()],
                )?;
                tx.last_insert_rowid()
            }
        };
        validate_reply(&tx, task, topic, post.kind, post.reply_to)?;
        let message = append(&tx, task, topic, scope.revision, &self.actor, post, None)?;
        let mode = post.planning.or_else(|| {
            (scope.active.is_some() || post.kind == MessageKind::Question)
                .then_some(PlanningMode::Discuss)
        });
        let attempt = scope
            .receiving
            .filter(|_| mode == Some(PlanningMode::Discuss));
        if let Some(mode) = mode {
            tx.execute(
                "INSERT INTO discussion_requests(project_id,task_id,topic_id,revision,source_message,mode,attempt_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![self.project_id,task,topic,scope.revision,message,mode,attempt],
            )?;
        }
        tx.commit()?;
        Ok(Posted {
            topic,
            message,
            planning: mode.is_some(),
            attempt,
        })
    }

    pub fn promote_discussion(
        &mut self,
        task: i64,
        version: Option<i64>,
        message: i64,
        title: &str,
    ) -> Result<i64> {
        checked_text(title, 160, "Topic title")?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        scope(&tx, self.project_id, task, version)?;
        require(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM discussion_messages WHERE task_id=?1 AND id=?2)",
                params![task, message],
                |r| r.get(0),
            )?,
            "Message does not exist on this task",
        )?;
        tx.execute(
            "INSERT INTO discussion_topics(task_id,title,origin_message) VALUES (?1,?2,?3)
             ON CONFLICT(task_id,origin_message) DO NOTHING",
            params![task, title.trim(), message],
        )?;
        let id = tx.query_row(
            "SELECT id FROM discussion_topics WHERE task_id=?1 AND origin_message=?2",
            params![task, message],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub(crate) fn next_discussion_request(&self) -> Result<Option<Request>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT id,task_id,topic_id,revision,source_message,mode,attempt_id
             FROM discussion_requests WHERE project_id=?1 AND state='queued' ORDER BY id LIMIT 1",
                [self.project_id],
                |r| {
                    Ok(Request {
                        id: r.get(0)?,
                        task: r.get(1)?,
                        topic: r.get(2)?,
                        revision: r.get(3)?,
                        source: r.get(4)?,
                        mode: r.get(5)?,
                        attempt: r.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    pub(crate) fn pending_discussion_brief(&self, run: &Run) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM discussion_requests WHERE task_id=?1 AND revision=?2
                AND attempt_id IS NULL AND state='queued')",
            params![run.task, run.revision],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn discussion_definition(&self, task: i64, revision: i64) -> Result<Definition> {
        queries::revisions(self.db.connection(), task)?
            .into_iter()
            .find(|r| r.number == revision)
            .map(|r| r.definition)
            .ok_or_else(|| Error::Conflict("Discussion revision is missing".into()))
    }

    pub(crate) fn finish_discussion_request(
        &mut self,
        request: &Request,
        model: &ModelConfig,
        reply: PlannerReply,
        shared_ids: &[String],
    ) -> Result<()> {
        require(
            reply.messages.len() <= 6 && !reply.messages.is_empty(),
            "Planner must return one to six messages",
        )?;
        if let Some(brief) = &reply.brief {
            checked_text(brief, 1600, "Planner summary")?;
        }
        if let Some(input) = &reply.executor_input {
            checked_text(input, 2000, "Executor input")?;
        }
        require(reply.references.len() <= 16, "Too many planner references")?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut references = reply.references;
        references.push(request.source);
        references.sort_unstable();
        references.dedup();
        for id in &references {
            validate_reply(
                &tx,
                request.task,
                request.topic,
                MessageKind::Comment,
                Some(*id),
            )?;
        }
        let brief = reply
            .brief
            .map(|text| format!("{} · sources {}", text.trim(), message_refs(&references)));
        if tx.execute(
            "UPDATE discussion_requests SET state='ready',brief=?3,executor_input=?4
             WHERE id=?1 AND project_id=?2 AND state='queued'",
            params![
                request.id,
                self.project_id,
                brief,
                reply.executor_input.filter(|_| request.attempt.is_some())
            ],
        )? == 0
        {
            return Ok(());
        }
        let actor = Actor {
            kind: ActorKind::Ai,
            name: format!("planner {}/{}", model.provider, model.model),
        };
        if !shared_ids.is_empty() {
            event(
                &tx,
                self.project_id,
                request.task,
                now_ms(),
                "discussion.knowledge",
                &format!(
                    "Shared knowledge used (planning): {}",
                    shared_ids.join(", ")
                ),
            )?;
        }
        for message in &reply.messages {
            require(
                matches!(
                    message.kind,
                    MessageKind::Comment
                        | MessageKind::Proposal
                        | MessageKind::Question
                        | MessageKind::Answer
                        | MessageKind::Critique
                        | MessageKind::Hint
                ),
                "Planner returned an owner-only message kind",
            )?;
            checked_text(&message.body, 4000, "Planner message")?;
            let reply_to = message.reply_to.or(Some(request.source));
            validate_reply(&tx, request.task, request.topic, message.kind, reply_to)?;
            append(
                &tx,
                request.task,
                request.topic,
                request.revision,
                &actor,
                Post {
                    kind: message.kind,
                    body: &message.body,
                    reply_to,
                    planning: None,
                },
                Some(request.id),
            )?;
        }
        if let Some(proposal) = reply.knowledge {
            validate_reply(
                &tx,
                request.task,
                request.topic,
                MessageKind::Comment,
                Some(proposal.source_message),
            )?;
            let id = knowledge::propose_from_discussion(
                &tx,
                self.project_id,
                &actor,
                proposal.advice,
                request.task,
                proposal.source_message,
            )?;
            append(
                &tx,
                request.task,
                request.topic,
                request.revision,
                &actor,
                Post {
                    kind: MessageKind::Proposal,
                    body: &format!(
                        "Knowledge proposal {id} · source message #{}",
                        proposal.source_message
                    ),
                    reply_to: Some(proposal.source_message),
                    planning: None,
                },
                Some(request.id),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn fail_discussion_request(&self, request: &Request, error: &str) -> Result<()> {
        self.db.connection().execute(
            "UPDATE discussion_requests SET state='failed',error=?3 WHERE id=?1 AND project_id=?2 AND state='queued'",
            params![request.id,self.project_id,error.chars().take(600).collect::<String>()],
        )?;
        Ok(())
    }

    /// Seal and check for pending input in one write transaction. A new comment either
    /// belongs to this attempt before the seal or remains conversation context.
    pub(crate) fn discussion_boundary(&mut self, run: &Run, seal: bool) -> Result<Boundary> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (input, planning): (bool, bool) = tx.query_row(
            "SELECT coalesce(max(executor_input IS NOT NULL),0),coalesce(max(state='queued'),0)
             FROM discussion_requests WHERE attempt_id=?1 AND delivered_at_ms IS NULL",
            [run.attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let boundary = if input {
            Boundary::Input
        } else if planning {
            Boundary::Planning
        } else {
            if seal {
                tx.execute("UPDATE attempts SET conversation_sealed=1 WHERE id=?1 AND execution_token=?2 AND state='running'", params![run.attempt,run.token])?;
            }
            Boundary::Closed
        };
        tx.commit()?;
        Ok(boundary)
    }

    pub(crate) fn discussion_brief(&self, run: &Run) -> Result<String> {
        let db = self.db.connection();
        let mut brief = String::new();
        let mut notes = db.prepare(
            "SELECT t.id,t.title,m.id,m.kind,m.author_kind,m.author,m.body,m.reply_to
             FROM discussion_messages m JOIN discussion_topics t ON t.id=m.topic_id
             LEFT JOIN discussion_requests r ON r.source_message=m.id OR r.id=m.planner_request
             WHERE m.task_id=?1 AND m.revision=?2
               AND (r.attempt_id IS NOT ?3 OR (r.state IN ('ready','failed') AND r.executor_input IS NULL))
               AND (m.kind IN ('decision','constraint','hint','answer') OR (m.kind='question' AND NOT EXISTS(
                   SELECT 1 FROM discussion_messages a WHERE a.reply_to=m.id AND a.kind='answer')))
             ORDER BY m.id",
        )?;
        let rows = notes.query_map(params![run.task, run.revision, run.attempt], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, MessageKind>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<i64>>(7)?,
            ))
        })?;
        for row in rows {
            let (topic, title, id, kind, author_kind, author, body, parent) = row?;
            let label = if kind == MessageKind::Question {
                "unanswered question"
            } else {
                kind.as_str()
            };
            let reference = parent.map_or_else(String::new, |id| format!(" (reply to #{id})"));
            writeln!(
                brief,
                "Topic #{topic} {title:?} · message #{id}{reference} · {label} · {author_kind} {author}: {}",
                excerpt(&body, 600)
            )
            .unwrap();
        }
        let mut summaries = db.prepare(
            "SELECT r.topic_id,r.source_message,r.brief FROM discussion_requests r
             WHERE r.task_id=?1 AND r.revision=?2 AND r.attempt_id IS NOT ?3 AND r.brief IS NOT NULL
               AND r.id=(SELECT max(s.id) FROM discussion_requests s WHERE s.topic_id=r.topic_id
                   AND s.revision=r.revision AND s.attempt_id IS NOT ?3)
               AND NOT EXISTS(SELECT 1 FROM discussion_messages m
                   WHERE m.task_id=r.task_id AND m.revision=r.revision AND m.id>r.source_message
                     AND m.planner_request IS NULL
                     AND (m.topic_id=r.topic_id OR (m.kind='answer' AND EXISTS(
                         SELECT 1 FROM discussion_messages q WHERE q.id=m.reply_to AND q.topic_id=r.topic_id))))
             ORDER BY r.id DESC",
        )?;
        for row in summaries.query_map(params![run.task, run.revision, run.attempt], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (topic, source, text) = row?;
            writeln!(
                brief,
                "Topic #{topic} · planner summary for request message #{source}: {text}"
            )
            .unwrap();
        }
        Ok(if brief.is_empty() {
            brief
        } else {
            format!(
                "\nTask conversation briefing · revision {}\n{brief}",
                run.revision
            )
        })
    }

    /// Seed a replacement session with guidance already delivered in this attempt.
    /// Its receipt covers all earlier delivery steps without changing any of them.
    pub(crate) fn restore_discussion(&mut self, run: &Run, step: &Step) -> Result<String> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut input = String::new();
        {
            let mut restored = tx.prepare(
                "SELECT r.id,r.topic_id,r.source_message,r.executor_input
                 FROM discussion_requests r JOIN attempt_steps prior ON prior.id=r.offered_step
                 WHERE r.attempt_id=?1 AND r.delivered_at_ms IS NOT NULL
                   AND prior.session_id IS NOT ?2 AND prior.id > coalesce((
                       SELECT max(s.id) FROM attempt_steps s
                       WHERE s.attempt_id=?1 AND s.session_id=?2 AND s.discussion_context='received'
                   ),0)
                 ORDER BY r.id",
            )?;
            for row in
                restored.query_map(params![run.attempt, step.session], ExecutorInput::read)?
            {
                row?.write_to(&tx, &mut input)?;
            }
        }
        if !input.is_empty() {
            require(
                tx.execute(
                    "UPDATE attempt_steps SET discussion_context='offered'
                     WHERE id=?1 AND attempt_id=?2 AND role='execution' AND state='running'
                       AND EXISTS(SELECT 1 FROM attempts WHERE id=?2 AND state='running' AND execution_token=?3)",
                    params![step.id,run.attempt,run.token],
                )? == 1,
                "The executor step changed before restoring discussion",
            )?;
        }
        tx.commit()?;
        Ok(if input.is_empty() {
            input
        } else {
            format!(
                "\nPlanner input delivered earlier in this attempt · revision {} · attempt #{}\nRetain this guidance within the existing goal and criteria.\n{input}",
                run.revision, run.attempt
            )
        })
    }

    /// Bind exactly the new input included in this prompt to its execution step.
    pub(crate) fn offer_discussion(&mut self, run: &Run, step: &Step) -> Result<String> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut rows = tx
            .prepare(
                "UPDATE discussion_requests SET offered_step=?2 WHERE attempt_id=?1
             AND executor_input IS NOT NULL AND delivered_at_ms IS NULL
             AND EXISTS(SELECT 1 FROM attempt_steps s JOIN attempts a ON a.id=s.attempt_id
                WHERE s.id=?2 AND s.attempt_id=?1 AND s.role='execution' AND s.state='running'
                 AND a.state='running' AND a.execution_token=?3)
             RETURNING id,topic_id,source_message,executor_input",
            )?
            .query_map(
                params![run.attempt, step.id, run.token],
                ExecutorInput::read,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.sort_unstable_by_key(|row| row.request);
        let mut input = String::new();
        for row in rows {
            row.write_to(&tx, &mut input)?;
        }
        tx.commit()?;
        Ok(if input.is_empty() {
            input
        } else {
            format!(
                "\nPlanner input forwarded by the observer · revision {} · attempt #{}\nApply within the existing goal and criteria. Conversation does not change workflow authority.\n{input}",
                run.revision, run.attempt
            )
        })
    }

    pub(crate) fn acknowledge_discussion(
        &mut self,
        step: &Step,
        session: Option<&str>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(session) = session {
            tx.execute(
                "UPDATE ai_sessions SET provider_session_id=?2,last_used_at_ms=?3 WHERE id=?1",
                params![step.session, session, now_ms()],
            )?;
        }
        tx.execute(
            "UPDATE discussion_requests SET delivered_at_ms=?2 WHERE offered_step=?1 AND delivered_at_ms IS NULL",
            params![step.id,now_ms()],
        )?;
        tx.execute(
            "UPDATE attempt_steps SET discussion_context='received' WHERE id=?1 AND discussion_context='offered'",
            [step.id],
        )?;
        tx.commit()?;
        Ok(())
    }
}

struct ExecutorInput {
    request: i64,
    topic: i64,
    source: i64,
    text: String,
}

impl ExecutorInput {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            request: row.get(0)?,
            topic: row.get(1)?,
            source: row.get(2)?,
            text: row.get(3)?,
        })
    }

    fn write_to(&self, db: &Connection, input: &mut String) -> Result<()> {
        let (kind, author): (String, String) = db.query_row(
            "SELECT author_kind,author FROM discussion_messages WHERE id=?1",
            [self.source],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let links = db
            .prepare("SELECT id FROM discussion_messages WHERE planner_request=?1 ORDER BY id")?
            .query_map([self.request], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        writeln!(
            input,
            "Topic #{} · message #{} by {kind} {author} · planner messages {}\n{}",
            self.topic,
            self.source,
            message_refs(&links),
            self.text,
        )
        .unwrap();
        Ok(())
    }
}

fn scope(db: &Connection, project: i64, task: i64, version: Option<i64>) -> Result<Scope> {
    db.query_row(
        "SELECT coalesce(CASE WHEN d.attempt_state IN ('running','paused','waiting') THEN d.attempt_revision END,
                         d.pending_revision,d.revision,(SELECT max(revision) FROM task_revisions WHERE task_id=d.id)),
                CASE WHEN d.attempt_state IN ('running','paused','waiting') THEN a.id END,
                CASE WHEN d.attempt_state IN ('running','paused','waiting') AND a.conversation_sealed=0 THEN a.id END
         FROM task_details d LEFT JOIN attempts a ON a.id=d.latest_attempt_id
         WHERE d.project_id=?1 AND d.id=?2 AND d.lifecycle<>'deleted'
           AND (?3 IS NULL OR d.row_version=?3)",
        params![project,task,version],
        |r| Ok(Scope { revision:r.get(0)?,active:r.get(1)?,receiving:r.get(2)? }),
    ).optional()?.ok_or_else(|| Error::Conflict("Task changed or does not exist in this project".into()))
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

fn validate_reply(
    db: &Connection,
    task: i64,
    topic: i64,
    kind: MessageKind,
    reply_to: Option<i64>,
) -> Result<()> {
    let Some(id) = reply_to else {
        return require(
            kind != MessageKind::Answer,
            "An answer needs a question message ID",
        );
    };
    require(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM discussion_messages m JOIN discussion_topics t ON t.task_id=m.task_id
         WHERE t.task_id=?1 AND t.id=?2 AND m.id=?3 AND (m.topic_id=t.id OR m.id=t.origin_message)
         AND (?4<>'answer' OR m.kind='question'))",
        params![task,topic,id,kind],|r| r.get(0),
    )?, "Reply must refer to a message in this topic or its origin; an answer must refer to a question")
}

fn append(
    db: &Connection,
    task: i64,
    topic: i64,
    revision: i64,
    actor: &Actor,
    post: Post<'_>,
    request: Option<i64>,
) -> Result<i64> {
    db.execute(
        "INSERT INTO discussion_messages(task_id,topic_id,revision,author_kind,author,kind,body,reply_to,created_at_ms,planner_request)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![task,topic,revision,actor.kind.as_str(),actor.name,post.kind,post.body.trim(),post.reply_to,now_ms(),request],
    )?;
    Ok(db.last_insert_rowid())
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

fn message_refs(ids: &[i64]) -> String {
    ids.iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn topics(db: &Connection, task: i64) -> Result<Vec<Topic>> {
    let list = db
        .prepare(
            "SELECT id,title,origin_message FROM discussion_topics WHERE task_id=?1 ORDER BY id",
        )?
        .query_map([task], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut messages = db.prepare(
        "SELECT m.id,m.revision,m.author_kind,m.author,m.kind,m.body,m.reply_to,m.created_at_ms,
                m.kind='question' AND NOT EXISTS(SELECT 1 FROM discussion_messages a WHERE a.reply_to=m.id AND a.kind='answer'),
                r.state,r.attempt_id,
                CASE WHEN r.delivered_at_ms IS NOT NULL THEN 'delivered'
                     WHEN r.attempt_id IS NULL THEN NULL
                     WHEN r.state='failed' THEN 'planner failed'
                     WHEN r.state='ready' AND r.executor_input IS NULL THEN 'no executor input'
                     WHEN a.state NOT IN ('running','paused','waiting') THEN 'attempt ended'
                     ELSE 'queued' END,
                CASE WHEN r.delivered_at_ms IS NOT NULL THEN r.offered_step END,
                r.error,m.topic_id
         FROM discussion_messages m LEFT JOIN discussion_requests r ON r.source_message=m.id
           LEFT JOIN attempts a ON a.id=r.attempt_id
         WHERE m.task_id=?1 AND ((?2 IS NULL AND m.id=?3) OR m.topic_id=?2) ORDER BY m.id",
    )?;
    let read = |r: &rusqlite::Row<'_>| {
        Ok((
            Message {
                id: r.get(0)?,
                revision: r.get(1)?,
                author_kind: r.get(2)?,
                author: r.get(3)?,
                kind: r.get(4)?,
                body: r.get(5)?,
                reply_to: r.get(6)?,
                created_at_ms: r.get(7)?,
                unanswered: r.get(8)?,
                planning: r.get(9)?,
                attempt: r.get(10)?,
                delivery: r.get(11)?,
                delivered_step: r.get(12)?,
                planner_error: r.get(13)?,
            },
            r.get::<_, i64>(14)?,
        ))
    };
    list.into_iter()
        .map(|(id, title, origin)| {
            let origin = origin
                .map(|message| {
                    messages
                        .query_row(params![task, Option::<i64>::None, message], read)
                        .map(|(message, topic)| Origin {
                            topic,
                            message: Box::new(message),
                        })
                })
                .transpose()?;
            let messages = messages
                .query_map(params![task, id, Option::<i64>::None], read)?
                .map(|row| row.map(|(message, _)| message))
                .collect::<rusqlite::Result<_>>()?;
            Ok(Topic {
                id,
                title,
                origin,
                messages,
            })
        })
        .collect()
}

impl Message {
    pub(crate) fn heading(&self) -> String {
        let mut heading = format!(
            "#{} · v{} · {} {} · {}",
            self.id,
            self.revision,
            self.author_kind,
            self.author,
            self.kind.as_str()
        );
        if self.unanswered {
            heading.push_str(" · unanswered");
        }
        if let Some(id) = self.reply_to {
            write!(heading, " · reply to #{id}").unwrap();
        }
        if let Some(planning) = &self.planning {
            write!(heading, " · planner {planning}").unwrap();
        }
        if let (Some(attempt), Some(delivery)) = (self.attempt, &self.delivery) {
            write!(heading, " · attempt #{attempt} {delivery}").unwrap();
        }
        if let Some(step) = self.delivered_step {
            write!(heading, " at step #{step}").unwrap();
        }
        heading
    }
}

impl Service {
    /// Review questions belong to the exact revision discussed. Publish all or none, and
    /// reuse matching messages if the owner retries after losing the report.
    pub(crate) fn finish_queue_review(
        &mut self,
        snapshot: super::queue_review::Snapshot,
        model: ModelConfig,
        proposal: super::queue_review::Proposal,
        automatic: bool,
    ) -> Result<super::queue_review::Review> {
        use super::queue_review::{DiscussionReceipt, Snapshot};

        snapshot.validate(&proposal)?;
        for question in &proposal.questions {
            checked_text(&question.question, 4000, "Queue review question")?;
        }
        let snapshot_id = snapshot.id();
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if automatic {
            require(
                !super::session::read_session(&tx, self.project_id)?
                    .is_some_and(|session| session.state == "paused"),
                "Queue review cancelled",
            )?;
        }
        let mut current_snapshot = (Snapshot::read(&tx, self.project_id)?.id() == snapshot_id)
            .then(|| snapshot_id.clone());
        let mut discussion = Vec::new();
        let mut prepared = Vec::new();
        if current_snapshot.is_some() {
            let title = format!("Queue review {snapshot_id}");
            let actor = Actor {
                kind: ActorKind::Ai,
                name: format!("queue planner {}/{}", model.provider, model.model),
            };
            for question in &proposal.questions {
                let task = question.task_id;
                let topic = queue_review_topic(&tx, task, &title)?;
                let message = tx
                    .query_row(
                        "SELECT id FROM discussion_messages
                     WHERE topic_id=?1 AND revision=?2 AND kind='question'
                       AND author_kind='ai' AND author LIKE 'queue planner %' AND body=?3
                     ORDER BY id LIMIT 1",
                        params![topic, question.revision, question.question.trim()],
                        |row| row.get(0),
                    )
                    .optional()?;
                let message_id = match message {
                    Some(id) => id,
                    None => append(
                        &tx,
                        task,
                        topic,
                        question.revision,
                        &actor,
                        Post {
                            kind: MessageKind::Question,
                            body: &question.question,
                            reply_to: None,
                            planning: None,
                        },
                        None,
                    )?,
                };
                discussion.push(DiscussionReceipt {
                    task_id: task,
                    topic_id: topic,
                    message_id,
                });
            }
            prepared = snapshot.prepare_drafts(&tx, &proposal, &actor)?;
            if !prepared.is_empty() {
                current_snapshot = Some(Snapshot::read(&tx, self.project_id)?.id());
            }
        }
        tx.commit()?;
        Ok(snapshot.finish(
            snapshot_id,
            model,
            proposal,
            current_snapshot,
            discussion,
            prepared,
        ))
    }
}

fn queue_review_topic(db: &Connection, task: i64, title: &str) -> Result<i64> {
    let existing = db
        .query_row(
            "SELECT t.id FROM discussion_topics t WHERE t.task_id=?1 AND t.title=?2
          AND EXISTS(SELECT 1 FROM discussion_messages m WHERE m.topic_id=t.id
                     AND m.author_kind='ai' AND m.author LIKE 'queue planner %')
         ORDER BY t.id LIMIT 1",
            params![task, title],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(topic) = existing {
        return Ok(topic);
    }
    db.execute(
        "INSERT INTO discussion_topics(task_id,title) VALUES (?1,?2)",
        params![task, title],
    )?;
    Ok(db.last_insert_rowid())
}
