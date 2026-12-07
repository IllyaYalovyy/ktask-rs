//! Task-owned discussion, revision-scoped planner input, and attempt-scoped delivery receipts.
use super::{
    execution::{Run, Step},
    interventions::{self, Intervention},
    knowledge::{Audience, used_notice},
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
    #[derive(Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PlanningMode {
        Discuss => "discuss",
        Challenge => "challenge",
    }
}

impl MessageKind {
    pub const OWNER: &[Self] = &[
        Self::Comment,
        Self::Question,
        Self::Answer,
        Self::Proposal,
        Self::Decision,
        Self::Constraint,
        Self::Hint,
    ];
    pub const PLANNER: &[Self] = &[
        Self::Comment,
        Self::Question,
        Self::Answer,
        Self::Proposal,
        Self::Critique,
        Self::Hint,
    ];
}

pub(crate) const DISCUSSION_TASK_CHANGED: &str = "Task changed or does not exist in this project";
const QUEUE_PLANNER_AUTHOR_PREFIX: &str = "queue planner ";

// After a failed planner turn, actionable owner guidance is still executor input.
// Use the same eligibility rule when deciding to run and when preparing the prompt.
const FAILED_HANDOFF: &str = "r.state='failed' AND EXISTS(
    SELECT 1 FROM discussion_messages m WHERE m.id=r.source_message
      AND m.kind IN ('decision','constraint','hint'))";

#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub total: i64,
    pub new: i64,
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
    pub planning_mode: Option<PlanningMode>,
    pub attempt: Option<i64>,
    pub delivery: Option<String>,
    pub delivered_step: Option<i64>,
    pub planner_error: Option<String>,
    /// A planner request that no attempt has received yet, while a later attempt can still.
    #[serde(skip)]
    pub next_attempt_only: bool,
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
    /// The planner request waits for an attempt that has not started yet.
    #[serde(skip)]
    pub next_attempt_only: bool,
}

pub struct Promoted {
    pub topic: i64,
    pub already_promoted: bool,
}

impl Promoted {
    pub(crate) fn duplicate_notice(&self, message: i64) -> Option<String> {
        self.already_promoted
            .then(|| format!("Message #{message} is already topic #{}", self.topic))
    }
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
    pub knowledge: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KnowledgeProposal {
    advice: knowledge::Advice,
    source_message: i64,
}

impl KnowledgeProposal {
    fn checked(value: serde_json::Value, db: &Connection, request: &Request) -> Result<Self> {
        let proposal: Self = serde_json::from_value(value)
            .map_err(|_| Error::Conflict("Invalid knowledge proposal fields".into()))?;
        proposal.advice.validate()?;
        validate_reply(
            db,
            request.task,
            request.topic,
            MessageKind::Comment,
            Some(proposal.source_message),
        )?;
        Ok(proposal)
    }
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
    Planning(i64),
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
        self.post_message(task, version, topic, title, post, false)
    }

    /// The owner's plain message. In a topic with an open AI question it answers that
    /// question; otherwise it is a comment. The caller never names an ID or a kind.
    pub fn say_discussion(
        &mut self,
        task: i64,
        version: Option<i64>,
        topic: Option<i64>,
        title: &str,
        body: &str,
    ) -> Result<Posted> {
        let post = Post {
            kind: MessageKind::Comment,
            body,
            reply_to: None,
            planning: None,
        };
        self.post_message(task, version, topic, title, post, true)
    }

    fn post_message(
        &mut self,
        task: i64,
        version: Option<i64>,
        topic: Option<i64>,
        title: &str,
        mut post: Post<'_>,
        answer_open_question: bool,
    ) -> Result<Posted> {
        checked_text(post.body, 8000, "Message")?;
        require(
            MessageKind::OWNER.contains(&post.kind),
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
        if answer_open_question && let Some(question) = open_question(&tx, task, topic)? {
            post.kind = MessageKind::Answer;
            post.reply_to = Some(question);
        }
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
            let deferred = scope.active.filter(|_| attempt.is_none());
            tx.execute(
                "INSERT INTO discussion_requests(project_id,task_id,topic_id,revision,source_message,mode,attempt_id,deferred_attempt_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![self.project_id,task,topic,scope.revision,message,mode,attempt,deferred],
            )?;
        }
        let next_attempt_only = mode.is_some()
            && attempt.is_none()
            && tx.query_row(
                "SELECT closed_at_ms IS NULL FROM tasks WHERE id=?1",
                [task],
                |row| row.get(0),
            )?;
        interventions::record(&tx, self.project_id, task, &self.actor, Intervention::Reply)?;
        tx.commit()?;
        Ok(Posted {
            topic,
            message,
            planning: mode.is_some(),
            attempt,
            next_attempt_only,
        })
    }

    pub fn promote_discussion(
        &mut self,
        task: i64,
        version: Option<i64>,
        message: i64,
        title: &str,
    ) -> Result<Promoted> {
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
        let inserted = tx.execute(
            "INSERT INTO discussion_topics(task_id,title,origin_message) VALUES (?1,?2,?3)
             ON CONFLICT(task_id,origin_message) DO NOTHING",
            params![task, title.trim(), message],
        )?;
        let id = tx.query_row(
            "SELECT id FROM discussion_topics WHERE task_id=?1 AND origin_message=?2",
            params![task, message],
            |r| r.get(0),
        )?;
        if inserted > 0 {
            interventions::record(
                &tx,
                self.project_id,
                task,
                &self.actor,
                Intervention::Promote,
            )?;
        }
        tx.commit()?;
        Ok(Promoted {
            topic: id,
            already_promoted: inserted == 0,
        })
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

    pub(crate) fn pending_discussion_brief(&self, run: &Run) -> Result<Option<i64>> {
        Ok(self.db.connection().query_row(
            "SELECT min(source_message) FROM discussion_requests WHERE task_id=?1 AND revision=?2
                AND attempt_id IS NULL AND deferred_attempt_id IS NOT ?3 AND state='queued'",
            params![run.task, run.revision, run.attempt],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn discussion_wait_event(&self, run: &Run, message: &str) -> Result<()> {
        self.db.connection().execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             VALUES (?1,?2,?3,?4,'discussion.wait','info',?5)",
            params![self.project_id, run.task, run.attempt, now_ms(), message],
        )?;
        Ok(())
    }

    /// Loads the effective category name, including the kind's default for unpinned revisions.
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
        let mut tx = self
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
        if let Some(notice) = used_notice(Audience::Planning, shared_ids) {
            event(
                &tx,
                self.project_id,
                request.task,
                now_ms(),
                "discussion.knowledge",
                &notice,
            )?;
        }
        for message in &reply.messages {
            require(
                MessageKind::PLANNER.contains(&message.kind),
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
            let (kind, source, body) =
                planner_knowledge(&mut tx, self.project_id, request, &actor, proposal)?;
            append(
                &tx,
                request.task,
                request.topic,
                request.revision,
                &actor,
                Post {
                    kind,
                    body: &body,
                    reply_to: Some(source),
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
            params![request.id,self.project_id,plain_reason(error).chars().take(600).collect::<String>()],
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
        let (input, planning): (bool, Option<i64>) = tx.query_row(
            &format!("SELECT coalesce(max(r.executor_input IS NOT NULL OR ({FAILED_HANDOFF})),0),
                             min(CASE WHEN r.state='queued' THEN r.source_message END)
                      FROM discussion_requests r WHERE r.attempt_id=?1 AND r.delivered_at_ms IS NULL"),
            [run.attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let boundary = if input {
            Boundary::Input
        } else if let Some(source) = planning {
            Boundary::Planning(source)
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
            &format!("SELECT t.id,t.title,m.id,m.kind,m.author_kind,m.author,m.body,m.reply_to
             FROM discussion_messages m JOIN discussion_topics t ON t.id=m.topic_id
             LEFT JOIN discussion_requests r ON r.source_message=m.id OR r.id=m.planner_request
             WHERE m.task_id=?1 AND m.revision=?2 AND r.deferred_attempt_id IS NOT ?3
               AND (r.attempt_id IS NOT ?3 OR (r.state IN ('ready','failed') AND r.executor_input IS NULL))
               AND (r.attempt_id IS NOT ?3 OR NOT ({FAILED_HANDOFF}))
               AND (m.kind IN ('decision','constraint','hint','answer') OR (m.kind='question' AND NOT EXISTS(
                   SELECT 1 FROM discussion_messages a LEFT JOIN discussion_requests ar ON ar.source_message=a.id OR ar.id=a.planner_request
                   WHERE a.reply_to=m.id AND a.kind='answer' AND ar.deferred_attempt_id IS NOT ?3)))
             ORDER BY m.id"),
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
             WHERE r.task_id=?1 AND r.revision=?2 AND r.attempt_id IS NOT ?3
               AND r.deferred_attempt_id IS NOT ?3 AND r.brief IS NOT NULL
               AND r.id=(SELECT max(s.id) FROM discussion_requests s WHERE s.topic_id=r.topic_id
                   AND s.revision=r.revision AND s.attempt_id IS NOT ?3 AND s.deferred_attempt_id IS NOT ?3)
               AND NOT EXISTS(SELECT 1 FROM discussion_messages m LEFT JOIN discussion_requests mr ON mr.source_message=m.id
                   WHERE m.task_id=r.task_id AND m.revision=r.revision AND m.id>r.source_message
                     AND m.planner_request IS NULL AND mr.deferred_attempt_id IS NOT ?3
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
                "\nDiscussion input delivered earlier in this attempt · revision {} · attempt #{}\nRetain this guidance within the existing goal and criteria.\n{input}",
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
            .prepare(&format!(
                "UPDATE discussion_requests AS r SET offered_step=?2 WHERE attempt_id=?1
             AND (executor_input IS NOT NULL OR ({FAILED_HANDOFF})) AND delivered_at_ms IS NULL
             AND EXISTS(SELECT 1 FROM attempt_steps s JOIN attempts a ON a.id=s.attempt_id
                WHERE s.id=?2 AND s.attempt_id=?1 AND s.role='execution' AND s.state='running'
                 AND a.state='running' AND a.execution_token=?3)
             RETURNING id,topic_id,source_message,executor_input"
            ))?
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
                "\nDiscussion input for the executor · revision {} · attempt #{}\nApply within the existing goal and criteria. Conversation does not change workflow authority.\n{input}",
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
    text: Option<String>,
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
        let (author_kind, author, kind, body): (String, String, MessageKind, String) = db
            .query_row(
                "SELECT author_kind,author,kind,body FROM discussion_messages WHERE id=?1",
                [self.source],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
        let Some(text) = &self.text else {
            writeln!(
                input,
                "Topic #{} · message #{} · {kind} · {author_kind} {author} (planner failed)\n{body}",
                self.topic, self.source,
            )
            .unwrap();
            return Ok(());
        };
        let links = db
            .prepare("SELECT id FROM discussion_messages WHERE planner_request=?1 ORDER BY id")?
            .query_map([self.request], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        writeln!(
            input,
            "Topic #{} · message #{} by {author_kind} {author} · planner messages {}\n{text}",
            self.topic,
            self.source,
            message_refs(&links),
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
    ).optional()?.ok_or_else(|| Error::Conflict(DISCUSSION_TASK_CHANGED.into()))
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

fn planner_knowledge(
    tx: &mut rusqlite::Transaction<'_>,
    project: i64,
    request: &Request,
    actor: &Actor,
    value: serde_json::Value,
) -> Result<(MessageKind, i64, String)> {
    let proposal = KnowledgeProposal::checked(value, tx, request).and_then(|proposal| {
        let savepoint = tx.savepoint()?;
        let id = knowledge::propose_from_discussion(
            &savepoint,
            project,
            actor,
            proposal.advice,
            request.task,
            proposal.source_message,
        );
        match id {
            Ok(id) => {
                savepoint.commit()?;
                Ok((id, proposal.source_message))
            }
            Err(error) => {
                savepoint.finish()?;
                Err(error)
            }
        }
    });
    match proposal {
        Ok((id, source)) => Ok((
            MessageKind::Proposal,
            source,
            format!("Knowledge proposal {id} · source message #{source}"),
        )),
        Err(Error::Conflict(reason)) => Ok((
            MessageKind::Comment,
            request.source,
            format!("Knowledge proposal rejected · {reason}"),
        )),
        Err(error) => Err(error),
    }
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
            "An answer must reply to a question",
        );
    };
    require(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM discussion_messages m JOIN discussion_topics t ON t.task_id=m.task_id
         WHERE t.task_id=?1 AND t.id=?2 AND m.id=?3 AND (m.topic_id=t.id OR m.id=t.origin_message)
         AND (?4<>'answer' OR m.kind='question'))",
        params![task,topic,id,kind],|r| r.get(0),
    )?, "Reply must refer to a message in this topic or its origin; an answer must refer to a question")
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
        None => {
            tx.execute(
                "INSERT INTO discussion_topics(task_id,title) VALUES (?1,?2)",
                params![run.task, title],
            )?;
            tx.last_insert_rowid()
        }
    };
    append(
        tx,
        run.task,
        topic,
        run.revision,
        &Actor {
            kind: ActorKind::Ai,
            name: format!("remediator {}/{}", model.provider, model.model),
        },
        Post {
            kind: MessageKind::Decision,
            body,
            reply_to: None,
            planning: None,
        },
        None,
    )?;
    Ok(())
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

/// The newest AI question in the topic (or its origin) that nobody has answered yet.
fn open_question(db: &Connection, task: i64, topic: i64) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT m.id FROM discussion_messages m
             WHERE m.task_id=?1 AND m.kind='question' AND m.author_kind='ai'
               AND (m.topic_id=?2 OR m.id=(SELECT origin_message FROM discussion_topics WHERE id=?2))
               AND NOT EXISTS(SELECT 1 FROM discussion_messages a WHERE a.reply_to=m.id AND a.kind='answer')
             ORDER BY m.id DESC LIMIT 1",
            params![task, topic],
            |row| row.get(0),
        )
        .optional()?)
}

/// A reason without the supervisor's internal error prefix.
fn plain_reason(reason: &str) -> &str {
    [
        "command conflict: ",
        "storage: ",
        "database: ",
        "incompatible database: ",
    ]
    .iter()
    .find_map(|prefix| reason.strip_prefix(prefix))
    .unwrap_or(reason)
}

/// What a message is about: its first line, shortened.
pub(crate) fn subject(text: &str) -> String {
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
        &format!("SELECT m.id,m.revision,m.author_kind,m.author,m.kind,m.body,m.reply_to,m.created_at_ms,
                m.kind='question' AND NOT EXISTS(SELECT 1 FROM discussion_messages a WHERE a.reply_to=m.id AND a.kind='answer'),
                r.state,r.attempt_id,
                CASE WHEN r.delivered_at_ms IS NOT NULL THEN 'delivered'
                     WHEN r.attempt_id IS NULL THEN NULL
                     WHEN r.state='failed' AND NOT ({FAILED_HANDOFF}) THEN 'planner failed'
                     WHEN r.state='ready' AND r.executor_input IS NULL THEN 'no executor input'
                     WHEN a.state NOT IN ('running','paused','waiting') THEN 'attempt ended'
                     ELSE 'queued' END,
                CASE WHEN r.delivered_at_ms IS NOT NULL THEN r.offered_step END,
                r.error,m.topic_id,r.mode,
                r.id IS NOT NULL AND r.attempt_id IS NULL AND r.state<>'failed'
                  AND EXISTS(SELECT 1 FROM tasks t WHERE t.id=m.task_id AND t.closed_at_ms IS NULL)
                  AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=m.task_id
                                 AND n.started_at_ms>m.created_at_ms)
         FROM discussion_messages m LEFT JOIN discussion_requests r ON r.source_message=m.id
           LEFT JOIN attempts a ON a.id=r.attempt_id
         WHERE m.task_id=?1 AND ((?2 IS NULL AND m.id=?3) OR m.topic_id=?2) ORDER BY m.id"),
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
                planning_mode: r.get(15)?,
                attempt: r.get(10)?,
                delivery: r.get(11)?,
                delivered_step: r.get(12)?,
                planner_error: r
                    .get::<_, Option<String>>(13)?
                    .map(|error| plain_reason(&error).to_owned()),
                next_attempt_only: r.get(16)?,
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
            let messages: Vec<Message> = messages
                .query_map(params![task, id, Option::<i64>::None], read)?
                .map(|row| row.map(|(message, _)| message))
                .collect::<rusqlite::Result<_>>()?;
            let title = readable_title(
                &title,
                origin
                    .as_ref()
                    .map(|origin| origin.message.as_ref())
                    .or(messages.first()),
            );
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
    /// What happened to the owner's request in this message, in plain words: first the
    /// planner's reply, then delivery to the executor.
    pub fn status(&self) -> Vec<String> {
        let planner = match (self.planning_mode, self.planning.as_deref()) {
            (Some(PlanningMode::Challenge), Some("queued")) => Some("planner challenge pending"),
            (Some(PlanningMode::Challenge), Some("ready")) => Some("planner challenge ready"),
            (Some(PlanningMode::Challenge), Some("failed")) => Some("planner challenge failed"),
            (_, Some("queued")) => Some("planner reply pending"),
            (_, Some("ready")) => Some("planner replied"),
            (_, Some("failed")) => Some("planner failed"),
            _ => None,
        };
        let executor = match (self.attempt, self.delivery.as_deref()) {
            (_, Some("queued")) => Some("to executor: queued".to_owned()),
            (Some(attempt), Some("delivered")) => {
                Some(format!("to executor: delivered (attempt #{attempt})"))
            }
            (_, Some("attempt ended")) => Some("to executor: attempt ended".to_owned()),
            (_, Some("no executor input")) => Some("no executor input".to_owned()),
            (None, _) if self.next_attempt_only => Some("next attempt only".to_owned()),
            _ => None,
        };
        planner
            .map(str::to_owned)
            .into_iter()
            .chain(executor)
            .collect()
    }

    fn heading(&self) -> String {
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
        for status in self.status() {
            write!(heading, " · {status}").unwrap();
        }
        heading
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
        if let Some(origin) = &self.origin {
            writeln!(output, "Promoted from topic #{}", origin.topic).unwrap();
        }
        let messages = self.origin.iter().map(|origin| origin.message.as_ref());
        for entry in messages.chain(&self.messages) {
            writeln!(output, "\n{indent}{}", sanitise(&entry.heading())).unwrap();
            for line in entry
                .body
                .lines()
                .chain(entry.planner_error.iter().flat_map(|s| s.lines()))
            {
                writeln!(output, "{indent}{indent}{}", sanitise(line)).unwrap();
            }
        }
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
        generation: Option<i64>,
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
        if let Some(generation) = generation {
            require(
                super::queue_review::preparation_allowed(
                    super::session::read_session(&tx, self.project_id)?,
                    generation,
                ),
                "Queue review cancelled",
            )?;
        }
        let current = Snapshot::read(&tx, self.project_id, generation.is_some())?;
        let matches = if generation.is_some() {
            snapshot.matches_preparation(&current, &proposal)
        } else {
            current.id() == snapshot_id
        };
        let mut current_snapshot = matches.then(|| current.id());
        let mut discussion = Vec::new();
        let mut prepared = Vec::new();
        if current_snapshot.is_some() {
            let author_pattern = format!("{QUEUE_PLANNER_AUTHOR_PREFIX}%");
            let actor = Actor {
                kind: ActorKind::Ai,
                name: format!(
                    "{QUEUE_PLANNER_AUTHOR_PREFIX}{}/{}",
                    model.provider, model.model
                ),
            };
            for question in &proposal.questions {
                let task = question.task_id;
                let title = format!("Queue review: {}", subject(&question.question));
                let topic = queue_review_topic(&tx, task, &title, &author_pattern)?;
                let message = tx
                    .query_row(
                        "SELECT id FROM discussion_messages
                     WHERE topic_id=?1 AND revision=?2 AND kind='question'
                       AND author_kind='ai' AND author LIKE ?3 AND body=?4
                     ORDER BY id LIMIT 1",
                        params![
                            topic,
                            question.revision,
                            author_pattern,
                            question.question.trim()
                        ],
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
                current_snapshot =
                    Some(Snapshot::read(&tx, self.project_id, generation.is_some())?.id());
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

fn queue_review_topic(
    db: &Connection,
    task: i64,
    title: &str,
    author_pattern: &str,
) -> Result<i64> {
    let existing = db
        .query_row(
            "SELECT t.id FROM discussion_topics t WHERE t.task_id=?1 AND t.title=?2
          AND EXISTS(SELECT 1 FROM discussion_messages m WHERE m.topic_id=t.id
                     AND m.author_kind='ai' AND m.author LIKE ?3)
         ORDER BY t.id LIMIT 1",
            params![task, title, author_pattern],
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(scratch: &crate::scratch::Scratch) -> Result<(Service, Service, i64)> {
        let root = scratch.path().join("project");
        std::fs::create_dir(&root)?;
        let state = scratch.path().join("state");
        let mut owner = Service::open(Database::open_in(&state)?, &root, None)?;
        let mut ai = Service::find(Database::open_in(&state)?, &root)?.unwrap();
        ai.set_actor(Actor {
            kind: ActorKind::Ai,
            name: "planner codex/x".into(),
        })?;
        let task = owner.create(
            &[Definition {
                title: "Readable discussion".into(),
                goal: "Talk plainly".into(),
                kind: Kind::Human,
                category: None,
                lenses: None,
                criteria: vec!["Answers need no IDs".into()],
                models: Default::default(),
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
    fn a_plain_owner_message_answers_the_open_ai_question_and_nothing_else() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let (mut owner, mut ai, task) = fixture(&scratch)?;
        let question = Post {
            kind: MessageKind::Question,
            body: "Which directory?",
            reply_to: None,
            planning: None,
        };
        let topic = ai
            .post_discussion(task, None, None, "Fallback", question)?
            .topic;
        owner.say_discussion(task, None, Some(topic), "", "Use the cache.")?;
        owner.say_discussion(task, None, Some(topic), "", "And log it.")?;

        let topics = owner.discussion(task)?;
        let kinds: Vec<_> = topics[0].messages.iter().map(|m| m.kind).collect();
        assert_eq!(
            kinds,
            [
                MessageKind::Question,
                MessageKind::Answer,
                MessageKind::Comment
            ]
        );
        assert_eq!(
            topics[0].messages[1].reply_to,
            Some(topics[0].messages[0].id)
        );
        assert!(!topics[0].messages[0].unanswered);
        assert!(
            owner
                .say_discussion(task, None, Some(topic), "", "  ")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn machine_titles_are_shown_by_what_the_topic_is_about() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let (mut owner, _, task) = fixture(&scratch)?;
        let hashed = Post {
            kind: MessageKind::Comment,
            body: "Which report behavior should change?\nMore detail.",
            reply_to: None,
            planning: None,
        };
        owner.post_discussion(task, None, None, "Queue review 7b5409ee1f0c", hashed)?;
        owner.post_discussion(task, None, None, "Output paths", hashed)?;
        owner.post_discussion(task, None, None, "Release 2026-12-08", hashed)?;
        owner.post_discussion(task, None, None, "Issue 12345678", hashed)?;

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
    fn next_attempt_only_needs_an_open_task_and_a_request_that_can_still_be_met() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let (mut owner, _, task) = fixture(&scratch)?;
        let challenge = Post {
            kind: MessageKind::Comment,
            body: "Challenge the design",
            reply_to: None,
            planning: Some(PlanningMode::Challenge),
        };
        let posted = owner.post_discussion(task, None, None, "Design", challenge)?;
        assert!(posted.planning && posted.next_attempt_only);
        let message = &owner.discussion(task)?[0].messages[0];
        assert!(message.next_attempt_only);
        assert!(message.status().contains(&"next attempt only".to_owned()));

        owner.fail_discussion_request(
            &owner.next_discussion_request()?.unwrap(),
            "command conflict: Configure a planning model",
        )?;
        let message = &owner.discussion(task)?[0].messages[0];
        assert!(!message.next_attempt_only);
        assert_eq!(
            message.planner_error.as_deref(),
            Some("Configure a planning model")
        );
        Ok(())
    }

    #[test]
    fn delayed_discussion_read_keeps_concurrent_posts_new_and_never_rewinds() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let root = scratch.path().join("project");
        std::fs::create_dir(&root)?;
        let state = scratch.path().join("state");
        let mut owner = Service::open(Database::open_in(&state)?, &root, None)?;
        let mut ai = Service::find(Database::open_in(&state)?, &root)?.unwrap();
        ai.set_actor(Actor {
            kind: ActorKind::Ai,
            name: "worker".into(),
        })?;
        let task = owner.create(
            &[Definition {
                title: "Concurrent discussion".into(),
                goal: "Acknowledge a snapshot".into(),
                kind: Kind::Human,
                category: None,
                lenses: None,
                criteria: vec!["Later posts stay new".into()],
                models: Default::default(),
                attempt_limit: None,
                timeout_ms: None,
                stage_timeout_ms: None,
                check_runs: 1,
            }],
            None,
            true,
        )?[0];
        let post = Post {
            kind: MessageKind::Comment,
            body: "Worker update",
            reply_to: None,
            planning: None,
        };
        let first = ai.post_discussion(task, None, None, "Updates", post)?;
        let older = owner.discussion(task)?;
        ai.post_discussion(task, None, Some(first.topic), "", post)?;
        let newer = owner.discussion(task)?;

        assert!(owner.mark_discussion_seen(task, &older)?);
        assert_eq!(owner.task(task)?.unwrap().discussion.new, 1);
        assert!(owner.mark_discussion_seen(task, &newer)?);
        assert!(!owner.mark_discussion_seen(task, &older)?);
        assert_eq!(owner.task(task)?.unwrap().discussion.new, 0);
        Ok(())
    }
}
