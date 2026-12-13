//! A task's brief: ops' short summary of its discussion, one version for each batch of new
//! messages. Every agent reads the latest one and each step records the version it read, so
//! a verdict given against an older brief is known and given again.
use super::{
    Actor, ActorKind, Service,
    discussion::{Message, Topic, topics},
    execution::{REMEDIATOR_SCOPE, REMEDIATOR_STEP},
    knowledge::{self, Advice},
    now_ms,
    progress::{Phase, Progress},
};
use crate::storage::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::fmt::Write;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Brief {
    pub version: i64,
    /// The last text ops wrote; None while no call has succeeded.
    pub text: Option<String>,
    /// Why this version has no new text.
    pub note: Option<String>,
    /// The ops model asked, an AI.
    pub author: String,
    /// The newest message this version accounts for, and the newest one its text covers.
    pub through_message: i64,
    #[serde(skip)]
    text_message: i64,
}

/// What ops is asked to brief: the previous text and the messages it does not cover.
pub(crate) struct Unbriefed {
    pub task: i64,
    pub revision: i64,
    pub title: String,
    pub goal: String,
    pub previous: Option<String>,
    /// Every message of the task, oldest first, with its topic.
    messages: Vec<(String, Message)>,
    /// The newest message the previous text covers, and the newest the brief accounts for.
    covered: i64,
    accounted: i64,
}

/// What ops wrote: the brief, and what the owner said about how the whole project works.
pub(crate) struct Written {
    pub text: String,
    pub guidance: Vec<(i64, Advice)>,
}

impl Unbriefed {
    fn through(&self) -> i64 {
        self.messages.last().map_or(0, |(_, message)| message.id)
    }

    /// The messages the previous text does not cover, as ops reads them.
    pub(crate) fn new_messages(&self) -> String {
        transcript(
            self.messages
                .iter()
                .filter(|(_, message)| message.id > self.covered),
        )
    }

    /// Whether `text` names a message of this discussion as `#N`.
    pub(crate) fn cites(&self, text: &str) -> bool {
        text.split('#').skip(1).any(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits
                .parse()
                .is_ok_and(|id: i64| self.messages.iter().any(|(_, message)| message.id == id))
        })
    }

    /// Whether `id` is something the owner said that no brief covers yet.
    fn new_from_owner(&self, id: i64, after: i64) -> bool {
        self.messages
            .iter()
            .any(|(_, message)| message.id == id && id > after && message.role == "owner")
    }

    fn owner_spoke(&self) -> bool {
        self.messages
            .iter()
            .any(|(_, message)| message.id > self.accounted && message.role == "owner")
    }
}

fn transcript<'a>(messages: impl Iterator<Item = &'a (String, Message)>) -> String {
    let mut text = String::new();
    for (topic, message) in messages {
        let _ = writeln!(
            text,
            "#{} · {} · {topic}\n{}",
            message.id,
            message.byline(),
            message.body
        );
    }
    text
}

fn messages(topics: Vec<Topic>) -> Vec<(String, Message)> {
    let mut messages: Vec<_> = topics
        .into_iter()
        .flat_map(|topic| {
            let title = topic.title;
            topic
                .messages
                .into_iter()
                .map(move |message| (title.clone(), message))
        })
        .collect();
    messages.sort_by_key(|(_, message)| message.id);
    messages
}

const COLUMNS: &str = "version,text,note,author,through_message,text_message";

fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Brief> {
    Ok(Brief {
        version: row.get(0)?,
        text: row.get(1)?,
        note: row.get(2)?,
        author: row.get(3)?,
        through_message: row.get(4)?,
        text_message: row.get(5)?,
    })
}

/// The latest brief of `task`.
pub(super) fn latest(db: &Connection, task: i64) -> Result<Option<Brief>> {
    Ok(db
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM task_briefs WHERE task_id=?1 ORDER BY version DESC LIMIT 1"
        ))?
        .query_row([task], read)
        .optional()?)
}

/// The brief of `version` as a prompt carries it. Messages its text does not cover are given
/// verbatim. Empty for version 0.
pub(super) fn prompt_block(db: &Connection, task: i64, version: i64) -> Result<String> {
    let Some(brief) = db
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM task_briefs WHERE task_id=?1 AND version=?2"
        ))?
        .query_row(params![task, version], read)
        .optional()?
    else {
        return Ok(String::new());
    };
    let mut prompt = format!(
        "\nTask brief v{version} (ops' summary of what the owner said in this task's discussion and what is still open). Apply it within the existing goal and criteria; it does not change workflow authority.\n{}\n",
        brief.text.as_deref().unwrap_or("No brief text yet.")
    );
    if let Some(note) = &brief.note {
        let missed = messages(topics(db, task)?);
        let _ = write!(
            prompt,
            "Ops could not update the brief ({note}). Messages it does not cover, verbatim:\n{}",
            transcript(missed.iter().filter(|(_, message)| {
                message.id > brief.text_message && message.id <= brief.through_message
            }))
        );
    }
    Ok(prompt)
}

/// The newest version that changed what an agent should do; 0 for none. A planner's review
/// reads it, so a message that changes nothing leaves the review current.
pub(super) fn material_version(db: &Connection, task: i64) -> Result<i64> {
    Ok(db
        .prepare_cached(
            "SELECT coalesce(max(version),0) FROM task_briefs WHERE task_id=?1 AND material=1",
        )?
        .query_row([task], |row| row.get(0))?)
}

/// A step read an older brief than the owner or the text now requires.
const STALE: &str = "EXISTS(SELECT 1 FROM task_briefs b WHERE b.task_id=s.task_id
    AND b.material=1 AND b.version>coalesce(s.brief_version,0))";

impl Service {
    pub(crate) fn brief(&self, task: i64) -> Result<Option<Brief>> {
        latest(self.db.connection(), task)
    }

    /// What no brief of `task` accounts for yet; None when the brief is up to date.
    pub(crate) fn unbriefed(&mut self, task: i64) -> Result<Option<Unbriefed>> {
        let newest: Option<i64> = self.db.connection().query_row(
            "SELECT max(m.id) FROM discussion_messages m JOIN tasks t ON t.id=m.task_id
             WHERE m.task_id=?1 AND t.project_id=?2 AND t.lifecycle<>'deleted'",
            params![task, self.project_id],
            |row| row.get(0),
        )?;
        let brief = self.brief(task)?;
        let accounted = brief.as_ref().map_or(0, |brief| brief.through_message);
        if newest.is_none_or(|newest| newest <= accounted) {
            return Ok(None);
        }
        let Some(stored) = self.task(task)? else {
            return Ok(None);
        };
        let revision = stored.definition();
        Ok(Some(Unbriefed {
            task,
            revision: revision.number,
            title: revision.definition.title.clone(),
            goal: revision.definition.goal.clone(),
            covered: brief.as_ref().map_or(0, |brief| brief.text_message),
            previous: brief.and_then(|brief| brief.text),
            messages: messages(self.discussion(task)?),
            accounted,
        }))
    }

    /// Stores the next version: ops' text, or why there is none, keeping the text before it.
    /// Guidance the text came with joins the knowledge base in the same transaction. Nothing
    /// is stored when another version already accounts for these messages.
    pub(crate) fn record_brief(
        &mut self,
        asked: &Unbriefed,
        author: &str,
        written: std::result::Result<Written, String>,
    ) -> Result<()> {
        let project = self.project_id;
        let now = now_ms();
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous = latest(&tx, asked.task)?;
        let through = asked.through();
        if previous
            .as_ref()
            .is_some_and(|brief| brief.through_message >= through)
        {
            return Ok(());
        }
        let version = previous.as_ref().map_or(1, |brief| brief.version + 1);
        let (text, text_message, note, guidance) = match written {
            Ok(written) => (Some(written.text), through, None, written.guidance),
            Err(note) => (
                previous.as_ref().and_then(|brief| brief.text.clone()),
                previous.as_ref().map_or(0, |brief| brief.text_message),
                Some(note),
                Vec::new(),
            ),
        };
        let material =
            asked.owner_spoke() || text != previous.as_ref().and_then(|brief| brief.text.clone());
        tx.execute(
            "INSERT INTO task_briefs(task_id,version,through_message,text_message,text,note,material,author,created_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![asked.task, version, through, text_message, text, note, material, author, now],
        )?;
        let (kind, level, message) = match &note {
            None => (
                "brief.updated",
                "info",
                format!("Brief v{version} covers the discussion through #{through} · AI {author}"),
            ),
            Some(note) => (
                "brief.failed",
                "warning",
                format!(
                    "Brief v{version} not updated: {note}. The previous brief and the messages stand · AI {author}"
                ),
            ),
        };
        // Activity reports what matters to the work; the note is on the brief either way.
        if material {
            event(&tx, project, asked.task, kind, level, &message)?;
        }
        let actor = Actor {
            kind: ActorKind::Ai,
            name: format!("ops {author}"),
        };
        for (source, advice) in guidance {
            // Only what the owner newly said can change how the project works.
            if !asked.new_from_owner(source, asked.covered) {
                continue;
            }
            let title = advice.title.clone();
            let message = match knowledge::adopt(&tx, project, &actor, advice, asked.task, source) {
                Ok(Some(id)) => format!(
                    "Knowledge updated from message #{source}: {title} · undo with ktask knowledge revert {id} --reason TEXT · AI {author}"
                ),
                Ok(None) => continue,
                Err(crate::storage::Error::Conflict(reason)) => {
                    format!("Knowledge not updated from message #{source}: {reason} · AI {author}")
                }
                Err(error) => return Err(error),
            };
            event(
                &tx,
                project,
                asked.task,
                "brief.knowledge",
                "info",
                &message,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn brief_prompt(&self, task: i64, version: i64) -> Result<String> {
        prompt_block(self.db.connection(), task, version)
    }

    /// The version a turn starting now would read.
    pub(crate) fn brief_version(&self, task: i64) -> Result<i64> {
        Ok(self.brief(task)?.map_or(0, |brief| brief.version))
    }

    /// Whether the turn of `step` reads an outdated brief and its provider session is known,
    /// so that stopping it now loses no session.
    pub(crate) fn brief_interrupts(&self, step: i64) -> Result<bool> {
        Ok(self.db.connection().query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM attempt_steps s JOIN ai_sessions a ON a.id=s.session_id
                 WHERE s.id=?1 AND a.provider_session_id IS NOT NULL AND {STALE})"
            ),
            [step],
            |row| row.get(0),
        )?)
    }

    /// Whether the turn of `step` read an outdated brief.
    pub(crate) fn brief_outdated(&self, step: i64) -> Result<bool> {
        Ok(self.db.connection().query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM attempt_steps s WHERE s.id=?1 AND {STALE})"),
            [step],
            |row| row.get(0),
        )?)
    }

    /// Where the workflow goes back to because a verdict it rests on read an older brief.
    /// A remediator's ruling after the final judge's replaces the verdicts before it.
    pub(crate) fn verdict_to_redo(
        &self,
        attempt: i64,
        progress: &Progress,
        lenses: bool,
    ) -> Result<Option<Phase>> {
        if !matches!(
            progress.phase,
            Phase::Validate | Phase::Decide | Phase::Complete
        ) {
            return Ok(None);
        }
        let db = self.db.connection();
        let latest = |condition: &str,
                      args: &[&dyn rusqlite::ToSql]|
         -> Result<Option<(i64, bool)>> {
            Ok(db
                .query_row(
                    &format!(
                        "SELECT s.id,{STALE} FROM attempt_steps s LEFT JOIN ai_sessions ai ON ai.id=s.session_id
                         WHERE s.attempt_id=?1 AND {condition} ORDER BY s.id DESC LIMIT 1"
                    ),
                    args,
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?)
        };
        let judged = latest(
            "s.role='validation' AND s.state IN ('succeeded','changes_requested')",
            params![attempt],
        )?;
        if progress.phase == Phase::Complete
            && let Some((ruled, stale)) = latest(
                &format!("{REMEDIATOR_STEP} AND s.state='succeeded'"),
                params![attempt, REMEDIATOR_SCOPE],
            )?
            && judged.is_none_or(|(judge, _)| ruled > judge)
        {
            return Ok(stale.then_some(Phase::Review));
        }
        let reviewed = if lenses {
            db.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM lens_reviews l JOIN attempt_steps s ON s.id=l.step_id
                     WHERE l.attempt_id=?1 AND l.repair_round=?2 AND l.source_tree=?3 AND {STALE})"
                ),
                params![attempt, progress.round, progress.verified_tree],
                |row| row.get(0),
            )?
        } else {
            latest(
                "s.role='review' AND s.state IN ('succeeded','changes_requested')",
                params![attempt],
            )?
            .is_some_and(|(_, stale)| stale)
        };
        Ok(if reviewed {
            Some(Phase::Review)
        } else {
            (progress.phase == Phase::Complete && judged.is_some_and(|(_, stale)| stale))
                .then_some(Phase::Validate)
        })
    }
}

fn event(
    db: &Connection,
    project: i64,
    task: i64,
    kind: &str,
    level: &str,
    message: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
         VALUES (?1,?2,(SELECT id FROM attempts WHERE task_id=?2 AND state IN ('running','paused','waiting')),?3,?4,?5,?6)",
        params![project, task, now_ms(), kind, level, message],
    )?;
    Ok(())
}
