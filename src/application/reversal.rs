//! Before a task runs the planner checks it against what was already decided: done work, the
//! decision documents, the knowledge base and the task's discussion. Every written revision is
//! due for the check; the verdict is recorded on it with its evidence. The planner settles a
//! reversal itself and only what it cannot tell goes to the owner, as every question does.
use super::{
    Actor, ActorKind, Definition, Revision, Service, VersionedTask, brief, bump, commands,
    escalation::{self, Escalation},
    event,
    execution::{end_attempt, latest_attempt, start_over},
    knowledge, now_ms, queries, require,
};
use crate::storage::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

/// How the criterion that carries an intended change through begins.
const PROPAGATION: &str = "Carry this change of direction through";
const EVIDENCE_CHARS: usize = 2000;
const HISTORY_TASKS: usize = 40;
const HISTORY_CHARS: usize = 30_000;
const CRITERION_CHARS: usize = 300;
const KNOWLEDGE_ENTRIES: usize = 60;
const DISCUSSION_CHARS: usize = 8000;

/// What the planner found.
#[derive(Debug, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Judged {
    Clear,
    /// A deliberate change of direction: what still states the old behaviour.
    Intended {
        evidence: String,
        documents: Vec<String>,
        knowledge: Vec<String>,
        code: Vec<String>,
    },
    /// A reversal by error: the task without it.
    Mistake {
        evidence: String,
        title: String,
        goal: String,
        criteria: Vec<String>,
    },
    Undecidable {
        evidence: String,
        concern: String,
        question: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    Intended,
    Mistake,
    Undecidable,
    Unavailable,
}

impl Verdict {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "intended" => Self::Intended,
            "mistake" => Self::Mistake,
            "undecidable" => Self::Undecidable,
            "unavailable" => Self::Unavailable,
            _ => return None,
        })
    }
}

/// A verdict worth showing: a revision that passed has none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Record {
    pub verdict: Verdict,
    pub evidence: String,
    /// The planning model asked, an AI.
    pub planner: String,
}

impl Record {
    pub(crate) fn label(&self) -> &'static str {
        match self.verdict {
            Verdict::Intended => "Intended change of direction",
            Verdict::Mistake => "Reversal by mistake, revised",
            Verdict::Undecidable => "Possible reversal, asked you",
            Verdict::Unavailable => "Not checked against earlier decisions",
        }
    }

    pub(super) fn read(db: &Connection, task: i64, revision: i64) -> Result<Option<Self>> {
        let found: Option<(String, Option<String>, Option<String>)> = db
            .prepare_cached(
                "SELECT verdict, evidence, planner FROM reversal_checks
                 WHERE task_id=?1 AND revision=?2",
            )?
            .query_row(params![task, revision], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?;
        Ok(found.and_then(|(verdict, evidence, planner)| {
            Some(Self {
                verdict: Verdict::parse(&verdict)?,
                evidence: evidence?,
                planner: planner?,
            })
        }))
    }
}

/// A revision the planner is to check.
pub(crate) struct Due {
    pub task: VersionedTask,
    pub revision: Revision,
    /// The version of the task's brief the planner reads; 0 for none.
    pub brief_version: i64,
}

/// What a verdict did to its task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settled {
    /// The task changed meanwhile; the verdict was about something else.
    Stale,
    /// It runs as it is.
    Passed,
    /// It has a new revision.
    Revised,
    /// It is a draft with a question for the owner.
    Asked,
}

/// Marks a written revision as due, or as already checked when it repeats a checked text.
pub(super) fn open(db: &Connection, task: i64, revision: i64) -> Result<()> {
    const CRITERIA: &str = "(SELECT group_concat(description, char(31)) FROM
        (SELECT description FROM acceptance_criteria c
         WHERE c.task_id=r.task_id AND c.revision=r.revision ORDER BY ordinal))";
    db.execute(
        &format!(
            "WITH texts AS (
                 SELECT r.revision, r.title, r.goal, {CRITERIA} AS criteria
                 FROM task_revisions r WHERE r.task_id=?1
             )
             INSERT INTO reversal_checks(task_id,revision,verdict,evidence,planner,brief_version)
             SELECT ?1, ?2, coalesce(prior.verdict,'due'), prior.evidence, prior.planner,
                    prior.brief_version
             FROM (SELECT 1) LEFT JOIN (
                 SELECT k.* FROM reversal_checks k
                 JOIN texts old ON old.revision=k.revision
                 JOIN texts new ON new.revision=?2
                 WHERE k.task_id=?1 AND k.revision<?2 AND k.verdict<>'unavailable'
                   AND old.title=new.title AND old.goal=new.goal AND old.criteria IS new.criteria
                 ORDER BY k.revision DESC LIMIT 1
             ) prior"
        ),
        params![task, revision],
    )?;
    Ok(())
}

/// The owner replied: what could not be told before is checked again, with their reply.
pub(super) fn reopen_answered(db: &Connection, task: i64, revision: i64) -> Result<()> {
    db.execute(
        "UPDATE reversal_checks
         SET verdict='due', evidence=NULL, planner=NULL, brief_version=NULL
         WHERE task_id=?1 AND revision=?2 AND verdict='undecidable'",
        params![task, revision],
    )?;
    Ok(())
}

/// Archives what an accepted change of direction superseded.
pub(super) fn retire_superseded(
    tx: &Transaction<'_>,
    project: i64,
    task: i64,
    revision: i64,
) -> Result<()> {
    let entries: Vec<String> = tx
        .prepare(
            "SELECT s.entry_id FROM superseded_knowledge s
             JOIN acceptance_criteria c ON c.task_id=s.task_id AND c.revision=?2
                 AND c.description=s.criterion
             WHERE s.task_id=?1",
        )?
        .query_map(params![task, revision], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let actor = Actor {
        kind: ActorKind::Ai,
        name: "planner".into(),
    };
    let reason = format!("Task #{task} changed this direction on purpose");
    for entry in entries {
        knowledge::supersede(tx, project, &entry, &actor, &reason)?;
        event(
            tx,
            project,
            task,
            now_ms(),
            "reversal.knowledge",
            &format!("Knowledge entry {entry} archived: {reason}"),
        )?;
    }
    Ok(())
}

impl Service {
    /// Unstarted tasks whose newest revision has not been checked, in execution order.
    pub(crate) fn reversal_checks_due(&self) -> Result<Vec<i64>> {
        Ok(self
            .db
            .connection()
            .prepare_cached(
                "SELECT t.id FROM queue_tasks t
                 JOIN reversal_checks k ON k.task_id=t.id
                     AND k.revision=coalesce(t.pending_revision,t.revision)
                 WHERE t.project_id=?1 AND t.status IN ('new','ready') AND t.escalation IS NULL
                     AND k.verdict='due'
                 ORDER BY t.order_key",
            )?
            .query_map([self.project_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The check `task` needs. `starting` is the runner about to open an attempt: it also
    /// covers a revision never marked due and one the planner could not check before.
    pub(crate) fn due_reversal_check(&self, task: i64, starting: bool) -> Result<Option<Due>> {
        let tx = self.db.connection().unchecked_transaction()?;
        let due = due(&tx, self.project_id, task, starting)?;
        tx.commit()?;
        Ok(due)
    }

    /// What the project decided before, as far as the database knows it: done work with its
    /// criteria and commits, and active knowledge.
    pub(crate) fn decided_before(&self) -> Result<String> {
        let history = done_work(self.db.connection(), self.project_id)?;
        let knowledge =
            knowledge::active_lines(self.db.connection(), self.project_id, KNOWLEDGE_ENTRIES)?;
        Ok(format!(
            "Done work, newest first:\n{}\n\nActive knowledge entries:\n{}",
            or_none(history),
            or_none(knowledge.join("\n")),
        ))
    }

    /// What was said about the task itself.
    pub(crate) fn said_about(&self, due: &Due) -> Result<String> {
        let mut discussion = String::new();
        for topic in self.discussion(due.task.id)? {
            topic.write_transcript(&mut discussion, str::to_owned, "");
        }
        Ok(format!(
            "The task's discussion:\n{}\n{}",
            or_none(last_chars(&discussion, DISCUSSION_CHARS)),
            self.brief_prompt(due.task.id, due.brief_version)?,
        ))
    }

    /// Applies a verdict in one transaction. `stash` names where the caller saved the work of
    /// an attempt a question ends.
    pub(crate) fn settle_reversal_check(
        &mut self,
        checked: &Due,
        judged: &Judged,
        planner: &Actor,
        stash: Option<&str>,
    ) -> Result<Settled> {
        let project = self.project_id;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !current(&tx, project, checked)? {
            return Ok(Settled::Stale);
        }
        let verdict = Verdicts {
            tx: &tx,
            project,
            checked,
            planner,
        };
        let settled = match judged {
            Judged::Clear => {
                verdict.record(checked.revision.number, "clear", None)?;
                Settled::Passed
            }
            Judged::Intended {
                evidence,
                documents,
                knowledge,
                code,
            } => verdict.carry_through(evidence, documents, knowledge, code)?,
            Judged::Mistake {
                evidence,
                title,
                goal,
                criteria,
            } => {
                let definition = Definition {
                    title: title.trim().into(),
                    goal: goal.trim().into(),
                    criteria: criteria.iter().map(|c| c.trim().to_owned()).collect(),
                    ..checked.revision.definition.clone()
                };
                require(
                    definition.title != checked.revision.definition.title
                        || definition.goal != checked.revision.definition.goal
                        || definition.criteria != checked.revision.definition.criteria,
                    "The planner called the task a mistake and left it unchanged",
                )?;
                verdict.revise(&definition, "mistake", evidence)?;
                Settled::Revised
            }
            Judged::Undecidable {
                evidence,
                concern,
                question,
            } => verdict.ask(evidence, concern, question, stash)?,
        };
        tx.commit()?;
        Ok(settled)
    }

    /// The planner could not check it: the task is not held, and the next start tries again.
    pub(crate) fn record_unchecked(
        &mut self,
        checked: &Due,
        planner: &Actor,
        why: &str,
    ) -> Result<()> {
        let project = self.project_id;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !current(&tx, project, checked)? {
            return Ok(());
        }
        let verdict = Verdicts {
            tx: &tx,
            project,
            checked,
            planner,
        };
        // A retry that fails again is not news.
        let known = checked
            .revision
            .reversal
            .as_ref()
            .is_some_and(|record| record.verdict == Verdict::Unavailable);
        verdict.record(checked.revision.number, "unavailable", Some(why))?;
        if !known {
            event(
                &tx,
                project,
                checked.task.id,
                now_ms(),
                "reversal.unchecked",
                &format!(
                    "#{} Not checked against earlier decisions: {}",
                    checked.task.id,
                    why.lines().next().unwrap_or_default()
                ),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The verdict shown for the newest revision of `task`.
    pub(crate) fn reversal_record(&self, task: i64) -> Result<Option<(i64, Record)>> {
        let revision: Option<i64> = self
            .db
            .connection()
            .query_row(
                "SELECT coalesce(pending_revision,revision) FROM task_details
                 WHERE project_id=?1 AND id=?2",
                params![self.project_id, task],
                |row| row.get(0),
            )
            .optional()?;
        let Some(revision) = revision else {
            return Ok(None);
        };
        Ok(Record::read(self.db.connection(), task, revision)?.map(|record| (revision, record)))
    }
}

fn due(db: &Connection, project: i64, task: i64, starting: bool) -> Result<Option<Due>> {
    let found: Option<(i64, i64, String, Option<String>)> = db
        .query_row(
            "SELECT t.row_version, coalesce(t.pending_revision,t.revision), t.status, k.verdict
             FROM queue_tasks t
             LEFT JOIN reversal_checks k ON k.task_id=t.id
                 AND k.revision=coalesce(t.pending_revision,t.revision)
             WHERE t.project_id=?1 AND t.id=?2 AND t.escalation IS NULL",
            params![project, task],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((version, revision, status, verdict)) = found else {
        return Ok(None);
    };
    let wanted = if starting {
        status != "running" && matches!(verdict.as_deref(), None | Some("due" | "unavailable"))
    } else {
        matches!(status.as_str(), "new" | "ready") && verdict.as_deref() == Some("due")
    };
    if !wanted {
        return Ok(None);
    }
    Ok(Some(Due {
        task: VersionedTask { id: task, version },
        revision: queries::revision_at(db, task, revision)?,
        brief_version: brief::material_version(db, task)?,
    }))
}

/// Whether the task and its brief are still what the planner read.
fn current(db: &Connection, project: i64, checked: &Due) -> Result<bool> {
    Ok(due(db, project, checked.task.id, true)?.is_some_and(|now| {
        now.task == checked.task
            && now.revision.number == checked.revision.number
            && now.brief_version == checked.brief_version
    }))
}

/// One verdict being written.
struct Verdicts<'a> {
    tx: &'a Transaction<'a>,
    project: i64,
    checked: &'a Due,
    planner: &'a Actor,
}

impl Verdicts<'_> {
    fn record(&self, revision: i64, verdict: &str, evidence: Option<&str>) -> Result<()> {
        let evidence = evidence.map(|text| first_chars(text.trim(), EVIDENCE_CHARS));
        require(
            evidence.as_deref() != Some(""),
            "The planner gave no evidence for its verdict",
        )?;
        self.tx.execute(
            "INSERT INTO reversal_checks(task_id,revision,verdict,evidence,planner,brief_version)
             VALUES (?1,?2,?3,?4,?5,nullif(?6,0))
             ON CONFLICT(task_id,revision) DO UPDATE SET verdict=excluded.verdict,
                 evidence=excluded.evidence, planner=excluded.planner,
                 brief_version=excluded.brief_version",
            params![
                self.checked.task.id,
                revision,
                verdict,
                evidence,
                self.planner.name,
                self.checked.brief_version
            ],
        )?;
        Ok(())
    }

    /// An intended reversal runs with a criterion to update everything that states the old
    /// behaviour.
    fn carry_through(
        &self,
        evidence: &str,
        documents: &[String],
        entries: &[String],
        code: &[String],
    ) -> Result<Settled> {
        let listed = |items: &[String]| {
            items
                .iter()
                .map(|item| item.trim())
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (documents, code) = (listed(documents), listed(code));
        let mut named = Vec::new();
        for id in entries {
            let id = id.trim();
            let title = knowledge::active_title(self.tx, self.project, id)?;
            require(
                title.is_some(),
                &format!("The planner named an unknown knowledge entry: {id}"),
            )?;
            named.push((id, format!("{} ({id})", title.unwrap_or_default())));
        }
        require(
            !documents.is_empty() || !code.is_empty() || !named.is_empty(),
            "The planner named nothing that states the old behaviour",
        )?;
        let or_none = |text: &str| if text.is_empty() { "none" } else { text }.to_owned();
        let knowledge = if named.is_empty() {
            "none".into()
        } else {
            format!(
                "{} (ktask archives them when this task is accepted)",
                named
                    .iter()
                    .map(|(_, name)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let criterion = format!(
            "{PROPAGATION} everything that still states the old behaviour, so that nothing states it afterwards. Documents: {}. Code: {}. Knowledge entries: {knowledge}.",
            or_none(&documents),
            or_none(&code),
        );
        for (id, _) in &named {
            self.tx.execute(
                "INSERT INTO superseded_knowledge(task_id,entry_id,criterion) VALUES (?1,?2,?3)
                 ON CONFLICT(task_id,entry_id) DO UPDATE SET criterion=excluded.criterion",
                params![self.checked.task.id, id, criterion],
            )?;
        }
        let mut definition = self.checked.revision.definition.clone();
        if definition.criteria.contains(&criterion) {
            self.record(self.checked.revision.number, "intended", Some(evidence))?;
            return Ok(Settled::Passed);
        }
        definition
            .criteria
            .retain(|old| !old.starts_with(PROPAGATION));
        definition.criteria.push(criterion);
        self.revise(&definition, "intended", evidence)?;
        Ok(Settled::Revised)
    }

    /// The planner's own revision, ready or draft as the one it replaces.
    fn revise(&self, definition: &Definition, verdict: &str, evidence: &str) -> Result<()> {
        let task = self.checked.task.id;
        let old = &self.checked.revision;
        let ready = old.lifecycle == "ready";
        let now = now_ms();
        let next: i64 = self.tx.query_row(
            "SELECT max(revision)+1 FROM task_revisions WHERE task_id=?1",
            [task],
            |row| row.get(0),
        )?;
        commands::write_revision(
            self.tx,
            task,
            next,
            definition,
            (ready, self.planner),
            now,
            (old.category.as_ref(), &old.lenses),
        )?;
        self.record(next, verdict, Some(evidence))?;
        let reason = Record {
            verdict: Verdict::parse(verdict).unwrap_or(Verdict::Unavailable),
            evidence: first_chars(evidence.trim(), EVIDENCE_CHARS),
            planner: self.planner.name.clone(),
        };
        let reason = format!("{}: {}", reason.label(), reason.evidence);
        self.tx.execute(
            "UPDATE task_revisions SET change_reason=?3 WHERE task_id=?1 AND revision=?2",
            params![task, next, reason],
        )?;
        self.tx.execute(
            "DELETE FROM reversal_checks WHERE task_id=?1 AND revision=?2",
            params![task, old.number],
        )?;
        if !ready {
            // A prepared draft stays prepared.
            self.tx.execute(
                "INSERT INTO draft_preparations(task_id,revision,decision,reason,merge_task_id,planner,brief_version)
                 SELECT task_id,?3,decision,reason,merge_task_id,planner,brief_version
                 FROM draft_preparations WHERE task_id=?1 AND revision=?2",
                params![task, old.number, next],
            )?;
            self.tx.execute(
                "UPDATE task_revisions SET lifecycle='retired',
                     decided_at_ms=max(created_at_ms,?3),decided_by_kind='ai',decided_by=?4
                 WHERE task_id=?1 AND revision=?2",
                params![task, old.number, now, self.planner.name],
            )?;
        }
        bump(self.tx, self.checked.task, now)?;
        event(
            self.tx,
            self.project,
            task,
            now,
            "revision.created",
            &format!(
                "#{task} revision {next} saved by {}: {reason}",
                self.planner.name
            ),
        )
    }

    /// Only what the agents cannot tell is the owner's, and only once: after their reply the
    /// reply stands.
    fn ask(
        &self,
        evidence: &str,
        concern: &str,
        question: &str,
        stash: Option<&str>,
    ) -> Result<Settled> {
        let task = self.checked.task.id;
        let number = self.checked.revision.number;
        let answered: bool = self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM reversal_checks WHERE task_id=?1 AND verdict='undecidable')
                 AND EXISTS(SELECT 1 FROM task_revisions WHERE task_id=?1 AND revision=?2
                     AND change_reason LIKE 'Owner reply #%')",
            params![task, number],
            |row| row.get(0),
        )?;
        if answered {
            self.record(
                number,
                "undecidable",
                Some(&format!(
                    "Still unclear after your reply, so the task runs as your reply left it. {evidence}"
                )),
            )?;
            return Ok(Settled::Passed);
        }
        // Recorded first: the draft the question writes repeats this text and carries it.
        self.record(number, "undecidable", Some(evidence))?;
        let now = now_ms();
        if let Some((attempt, state)) = latest_attempt(self.tx, task)? {
            let reason = "Asked the owner about an earlier decision";
            end_attempt(
                self.tx,
                self.project,
                task,
                Some((attempt, state)),
                now,
                reason,
            )?;
            start_over(self.tx, self.project, task, Some(attempt))?;
        }
        escalation::ask(
            self.tx,
            self.project,
            task,
            &Escalation {
                author: self.planner.name.clone(),
                concern: format!("{}\n\nEvidence: {}", concern.trim(), evidence.trim()),
                question: question.trim().into(),
                setup_problem: None,
            },
            stash,
        )?;
        bump(self.tx, self.checked.task, now)?;
        Ok(Settled::Asked)
    }
}

/// The latest delivered tasks with the criteria they met and their commits.
fn done_work(db: &Connection, project: i64) -> Result<String> {
    let tasks: Vec<(i64, String, Option<i64>, Option<String>)> = db
        .prepare(
            "SELECT t.id, t.title, coalesce(a.revision,t.revision), a.head_commit
             FROM history_tasks t
             LEFT JOIN attempts a ON a.id=(SELECT max(id) FROM attempts
                 WHERE task_id=t.id AND state='succeeded')
             WHERE t.project_id=?1 AND t.lifecycle IN ('succeeded','succeeded_override')
             ORDER BY t.closed_at_ms DESC, t.id DESC LIMIT ?2",
        )?
        .query_map(params![project, HISTORY_TASKS as i64], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut criteria = db.prepare(
        "SELECT description FROM acceptance_criteria WHERE task_id=?1 AND revision=?2
         ORDER BY ordinal",
    )?;
    let mut text = String::new();
    for (id, title, revision, commit) in tasks {
        let commit = commit.map_or_else(String::new, |commit| {
            format!(" · commit {}", first_chars(&commit, 12))
        });
        text.push_str(&format!("#{id} {title}{commit}\n"));
        for criterion in criteria.query_map(params![id, revision], |row| row.get::<_, String>(0))? {
            text.push_str(&format!(
                "  - {}\n",
                first_chars(&criterion?, CRITERION_CHARS)
            ));
        }
        if text.len() > HISTORY_CHARS {
            break;
        }
    }
    Ok(text)
}

fn or_none(text: String) -> String {
    if text.is_empty() { "none".into() } else { text }
}

fn first_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn last_chars(text: &str, limit: usize) -> String {
    let skip = text.chars().count().saturating_sub(limit);
    text.chars().skip(skip).collect()
}
