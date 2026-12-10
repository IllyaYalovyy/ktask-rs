//! A question only the owner can answer. Whoever asks it — the worker, the final judge, the
//! remediator or the planner — it is one message in the task's discussion; the task returns to
//! draft and the queue goes on. The owner's reply is the only action it needs: the planner
//! revises the task from it and makes it ready again.
use super::{
    Actor, ActorKind, Definition, ModelConfig, Revision, Service, VersionedTask, bump, commands,
    discussion, event,
    execution::{Run, close_unfinished, hand_over_delivery, start_over},
    interventions::{self, Intervention},
    now_ms, queries, require,
};
use crate::storage::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

/// The one sentence shown in the header and in Current.
const QUESTION_CHARS: usize = 400;
const CONCERN_CHARS: usize = 4000;

/// Whether the owner has replied to the open question of the `task_details t` row.
pub(super) const OWNER_REPLIED: &str = "EXISTS(
    SELECT 1 FROM escalations e
    JOIN discussion_messages asked ON asked.id=e.message_id
    JOIN discussion_messages reply ON reply.task_id=e.task_id AND reply.topic_id=asked.topic_id
        AND reply.id>e.message_id AND reply.author_kind='human'
    WHERE e.task_id=t.id AND e.revision=t.pending_revision)";

/// What an agent asks the owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Escalation {
    /// Who asks, naming its role: "final judge codex/x".
    pub author: String,
    /// Why no agent can decide it.
    pub concern: String,
    pub question: String,
    /// The project setup problem behind it, which every task would run into.
    pub setup_problem: Option<String>,
}

impl Escalation {
    /// An AI role's question, signed with the model that asked it when one is known.
    pub(crate) fn new(
        role: &str,
        model: Option<&ModelConfig>,
        concern: impl Into<String>,
        question: impl Into<String>,
    ) -> Self {
        Self {
            author: model.map_or_else(
                || role.to_owned(),
                |model| format!("{role} {}", model.identifier()),
            ),
            concern: concern.into(),
            question: question.into(),
            setup_problem: None,
        }
    }

    /// The question on one line.
    pub(crate) fn line(&self) -> String {
        let line = self
            .question
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        clipped(&line, QUESTION_CHARS)
    }
}

/// An open question whose owner has replied, with what the planner revises the task from.
pub(crate) struct Answered {
    pub task: VersionedTask,
    pub question: String,
    /// The owner's newest reply.
    pub reply: i64,
    /// The whole topic the question was asked in.
    pub topic: i64,
    /// The draft the question returned the task to.
    pub draft: Revision,
    /// Why the planner could not act on this same reply before.
    pub failed: bool,
}

impl Service {
    /// Ends the running attempt and asks the owner, in one transaction: the task is a draft
    /// again with its question, and its next attempt starts fresh. The caller holds the
    /// workspace lease and has already saved the attempt's uncommitted changes as `stash`.
    pub(crate) fn escalate(
        &mut self,
        run: &Run,
        escalation: &Escalation,
        stash: Option<&str>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        let report = format!("Asked the owner: {}", escalation.line());
        require(
            tx.execute(
                "UPDATE attempts SET state='interrupted',finished_at_ms=?3,outcome=?4,
                    failure_category='interrupted',report=?4,observer_handoff='retained',
                    observer_blocker=NULL
                 WHERE id=?1 AND execution_token=?2 AND state='running'",
                params![run.attempt, run.token, now, report],
            )? == 1,
            "Attempt is no longer owned by this runner",
        )?;
        close_unfinished(&tx, run.attempt, Some(now), &report, "interrupted")?;
        hand_over_delivery(&tx, run.task, run.attempt)?;
        start_over(&tx, self.project_id, run.task, Some(run.attempt))?;
        tx.execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             VALUES (?1,?2,?3,?4,'attempt.interrupted','info',?5)",
            params![self.project_id, run.task, run.attempt, now, report],
        )?;
        ask(&tx, self.project_id, run.task, escalation, stash)?;
        tx.execute(
            "UPDATE tasks SET row_version=row_version+1,updated_at_ms=?2 WHERE id=?1",
            params![run.task, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The topic of the question the task asks the owner now.
    pub(crate) fn question_topic(&self, task: i64) -> Result<Option<i64>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT m.topic_id FROM task_details t
                 JOIN escalations e ON e.task_id=t.id AND e.revision=t.pending_revision
                 JOIN discussion_messages m ON m.id=e.message_id
                 WHERE t.project_id=?1 AND t.id=?2 AND t.escalation IS NOT NULL
                 ORDER BY e.message_id DESC LIMIT 1",
                params![self.project_id, task],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Tasks whose question the owner has replied to and the planner has not yet acted on.
    pub(crate) fn answered_escalations(&self) -> Result<Vec<i64>> {
        Ok(self
            .db
            .connection()
            .prepare_cached(&format!(
                "SELECT id FROM task_details t
                 WHERE project_id=?1 AND escalation IS NOT NULL AND {OWNER_REPLIED}
                 ORDER BY order_key"
            ))?
            .query_map([self.project_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn answered_escalation(&self, task: i64) -> Result<Option<Answered>> {
        let tx = self.db.connection().unchecked_transaction()?;
        let answered = answered(&tx, self.project_id, task)?;
        tx.commit()?;
        Ok(answered)
    }

    /// The planner's revision from the owner's reply: ready at once, attributed to the
    /// planner and citing the reply. False when the question, task or reply moved on
    /// meanwhile, so the revision was written for something else.
    pub(crate) fn revise_from_reply(
        &mut self,
        asked: &Answered,
        definition: &Definition,
        planner: &Actor,
        reason: &str,
    ) -> Result<bool> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let task = asked.task.id;
        if !answered(&tx, self.project_id, task)?.is_some_and(|now| {
            now.task == asked.task && now.reply == asked.reply && now.topic == asked.topic
        }) {
            return Ok(false);
        }
        let now = now_ms();
        let next: i64 = tx.query_row(
            "SELECT max(revision)+1 FROM task_revisions WHERE task_id=?1",
            [task],
            |row| row.get(0),
        )?;
        commands::write_revision(
            &tx,
            task,
            next,
            definition,
            (true, planner),
            now,
            (asked.draft.category.as_ref(), &asked.draft.lenses),
        )?;
        let source = format!("Owner reply #{}: {reason}", asked.reply);
        tx.execute(
            "UPDATE task_revisions SET change_reason=?3 WHERE task_id=?1 AND revision=?2",
            params![task, next, source],
        )?;
        super::reversal::reopen_answered(&tx, task, next)?;
        tx.execute(
            "UPDATE task_revisions SET lifecycle='retired',
                 decided_at_ms=max(created_at_ms,?3),decided_by_kind=?4,decided_by=?5
             WHERE task_id=?1 AND revision=?2",
            params![
                task,
                asked.draft.number,
                now,
                planner.kind.as_str(),
                planner.name
            ],
        )?;
        // The planner wrote it, so it is already reviewed.
        tx.execute(
            "UPDATE tasks SET lifecycle='ready',planner_review=0 WHERE id=?1",
            [task],
        )?;
        discussion::append(
            &tx,
            task,
            asked.topic,
            next,
            planner,
            &format!(
                "Revised the task from reply #{} and marked it ready. {reason}",
                asked.reply
            ),
        )?;
        bump(&tx, asked.task, now)?;
        event(
            &tx,
            self.project_id,
            task,
            now,
            "revision.created",
            &format!(
                "#{task} revision {next} saved by {}: {source}",
                planner.name
            ),
        )?;
        interventions::record(&tx, self.project_id, task, planner, Intervention::Edit)?;
        tx.commit()?;
        Ok(true)
    }

    /// The question stays open; the owner's next reply, or the queue reaching its next
    /// boundary, asks the planner again.
    pub(crate) fn record_reply_failure(&mut self, asked: &Answered, note: &str) -> Result<()> {
        let note = clipped(note, QUESTION_CHARS);
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE escalations SET failed_reply_id=?3,note=?4
             WHERE task_id=?1 AND revision=?2 AND failed_reply_id IS NOT ?3",
            params![asked.task.id, asked.draft.number, asked.reply, note],
        )?;
        if changed > 0 {
            event(
                &tx,
                self.project_id,
                asked.task.id,
                now_ms(),
                "escalation.unanswered",
                &format!(
                    "The planner could not revise #{} from reply #{}: {note}",
                    asked.task.id, asked.reply
                ),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The task already asking about this project setup problem, if one is.
    pub(crate) fn asked_about_setup(&self, problem: Option<&str>) -> Result<Option<i64>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT t.id FROM task_details t JOIN escalations e
                     ON e.task_id=t.id AND e.revision=t.pending_revision
                 WHERE t.project_id=?1 AND t.escalation IS NOT NULL AND e.setup_problem IS NOT NULL
                   AND (?2 IS NULL OR e.setup_problem=?2)
                 ORDER BY t.order_key LIMIT 1",
                params![self.project_id, problem],
                |row| row.get(0),
            )
            .optional()?)
    }
}

/// Posts the question on the task's draft, writing one from the latest ready revision when
/// it has none: that draft is what keeps the task out of execution.
pub(super) fn ask(
    tx: &Transaction<'_>,
    project: i64,
    task: i64,
    escalation: &Escalation,
    stash: Option<&str>,
) -> Result<(i64, i64)> {
    let now = now_ms();
    let author = Actor {
        kind: ActorKind::Ai,
        name: escalation.author.clone(),
    };
    let (pending, ready): (Option<i64>, Option<i64>) = tx.query_row(
        "SELECT pending_revision,revision FROM task_details WHERE project_id=?1 AND id=?2",
        params![project, task],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let draft = match (pending, ready) {
        (Some(draft), _) => draft,
        (None, ready) => {
            let latest: i64 = tx.query_row(
                "SELECT max(revision) FROM task_revisions WHERE task_id=?1",
                [task],
                |row| row.get(0),
            )?;
            let prior = queries::revision_at(tx, task, ready.unwrap_or(latest))?;
            commands::write_revision(
                tx,
                task,
                latest + 1,
                &prior.definition,
                (false, &author),
                now,
                (prior.category.as_ref(), &prior.lenses),
            )?;
            latest + 1
        }
    };
    // The draft now waits for the owner's reply, not for a review.
    tx.execute("UPDATE tasks SET planner_review=0 WHERE id=?1", [task])?;
    let question = escalation.line();
    require(!question.is_empty(), "A question for the owner is empty")?;
    let concern = clipped(escalation.concern.trim(), CONCERN_CHARS);
    let mut body = String::new();
    if !concern.is_empty() && concern != question {
        body = format!("{concern}\n\n");
    }
    body.push_str(&format!(
        "Question: {question}\n\nReply here: the planner revises the task from your answer and makes it ready."
    ));
    if let Some(stash) = stash {
        body.push_str(&format!(
            "\nThe unfinished work is kept as git stash \"{stash}\"."
        ));
    }
    let topic = discussion::new_topic(
        tx,
        task,
        &format!("Question: {}", discussion::subject(&question)),
    )?;
    let message = discussion::append(tx, task, topic, draft, &author, &body)?;
    tx.execute(
        "INSERT INTO escalations(message_id,task_id,revision,question,setup_problem)
         VALUES (?1,?2,?3,?4,?5)",
        params![message, task, draft, question, escalation.setup_problem],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO owner_waits(task_id,attempt_id,started_at_ms)
         VALUES (?1,(SELECT id FROM attempts WHERE task_id=?1 ORDER BY number DESC LIMIT 1),?2)",
        params![task, now],
    )?;
    tx.execute(
        "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
         VALUES (?1,?2,(SELECT id FROM attempts WHERE task_id=?2 ORDER BY number DESC LIMIT 1),
             ?3,'task.escalated','warning',?4)",
        params![
            project,
            task,
            now,
            format!("{} asks: {question}", escalation.author)
        ],
    )?;
    Ok((topic, message))
}

fn answered(db: &Connection, project: i64, task: i64) -> Result<Option<Answered>> {
    let found = db
        .query_row(
            "SELECT t.row_version,e.question,asked.topic_id,e.revision,reply.id,
                 e.failed_reply_id IS reply.id
             FROM task_details t
             JOIN escalations e ON e.task_id=t.id AND e.revision=t.pending_revision
             JOIN discussion_messages asked ON asked.id=e.message_id
             JOIN discussion_messages reply ON reply.task_id=t.id
                 AND reply.topic_id=asked.topic_id AND reply.id>e.message_id
                 AND reply.author_kind='human'
             WHERE t.project_id=?1 AND t.id=?2 AND t.escalation IS NOT NULL
             ORDER BY e.message_id DESC,reply.id DESC LIMIT 1",
            params![project, task],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((version, question, topic, draft, reply, failed)) = found else {
        return Ok(None);
    };
    Ok(Some(Answered {
        task: VersionedTask { id: task, version },
        question,
        reply,
        topic,
        draft: queries::revision_at(db, task, draft)?,
        failed,
    }))
}

fn clipped(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(limit - 1).collect();
    short.push('…');
    short
}
