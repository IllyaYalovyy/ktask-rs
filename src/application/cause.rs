//! Why work was lost: every failed check, blocker, remediation turn, failed attempt and owner
//! escalation carries one cause from the short fixed list below, tagged by the ops model from
//! the evidence, so the time and cost lost can be summed per cause. The list is defined here
//! once and documented in docs/STORAGE.md (`failure_causes`). A record ops cannot tag gets
//! [`Cause::Unknown`]; tagging never stops work.
use super::{ModelConfig, Service, now_ms};
use crate::storage::Result;
use rusqlite::{Connection, params};
use serde::Serialize;
use std::collections::BTreeMap;

/// What cost the time: the one cause of a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Cause {
    /// The task's own change is wrong or incomplete.
    TaskDefect,
    /// A test the task did not touch fails every time.
    UnrelatedTest,
    /// A test fails intermittently.
    FlakyTest,
    /// The machine, network or tooling failed outside the work.
    Environment,
    /// A login, quota or rate limit stopped the provider.
    LoginOrLimit,
    /// An agent broke the reply, report or callback protocol.
    Protocol,
    /// The task or a review asked for more or less than its goal.
    Scope,
    /// A required tool or capability was missing.
    Prerequisite,
    /// Ops could not tell.
    Unknown,
}

impl Cause {
    pub(crate) const ALL: [Self; 9] = [
        Self::TaskDefect,
        Self::UnrelatedTest,
        Self::FlakyTest,
        Self::Environment,
        Self::LoginOrLimit,
        Self::Protocol,
        Self::Scope,
        Self::Prerequisite,
        Self::Unknown,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::TaskDefect => "task_defect",
            Self::UnrelatedTest => "unrelated_test",
            Self::FlakyTest => "flaky_test",
            Self::Environment => "environment",
            Self::LoginOrLimit => "login_or_limit",
            Self::Protocol => "protocol",
            Self::Scope => "scope",
            Self::Prerequisite => "prerequisite",
            Self::Unknown => "unknown",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cause| cause.as_str() == text)
    }

    /// What the cause means, as ops is told it.
    pub(crate) fn meaning(self) -> &'static str {
        match self {
            Self::TaskDefect => "the task's own change is wrong, incomplete or untested",
            Self::UnrelatedTest => "a test or check the task did not touch fails every time",
            Self::FlakyTest => "a test fails intermittently, by timing or ordering",
            Self::Environment => "the machine, network, disk or tooling failed outside the work",
            Self::LoginOrLimit => "a login, quota, rate limit or time limit stopped the work",
            Self::Protocol => "an agent broke the reply, report or callback format",
            Self::Scope => "the task or a review asked for more or less than the goal",
            Self::Prerequisite => "a required tool, capability or setup was missing",
            Self::Unknown => "the evidence does not say",
        }
    }
}

/// What kind of record carries the cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Source {
    /// A check step that failed.
    Check,
    /// A review or validation step that requested changes.
    Blocker,
    /// A remediator turn.
    Remediation,
    /// An attempt that failed.
    Attempt,
    /// A question the work asked the owner.
    Escalation,
}

impl Source {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Blocker => "blocker",
            Self::Remediation => "remediation",
            Self::Attempt => "attempt",
            Self::Escalation => "escalation",
        }
    }
}

/// A record nobody has tagged yet, with what ops reads to tag it.
pub(crate) struct Untagged {
    pub source: Source,
    /// The step, attempt or discussion message the cause belongs to.
    pub id: i64,
    pub attempt: Option<i64>,
    pub evidence: String,
}

/// One cause ops (or, when it could not tag, ktask) gave to a record.
pub(crate) struct Tag<'a> {
    pub record: &'a Untagged,
    pub cause: Cause,
    pub reason: &'a str,
}

/// A tagged record as `ktask show` reports it. Time and cost lost are the record's own.
#[derive(Clone, Debug, Serialize)]
pub struct Tagged {
    pub source: String,
    pub cause: String,
    pub reason: String,
    pub author: String,
    pub attempt: Option<i64>,
    pub step: Option<i64>,
    pub message: Option<i64>,
    pub lost_ms: i64,
    pub cost_microusd: Option<i64>,
}

/// What one cause cost in a project.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Loss {
    pub records: i64,
    pub lost_ms: i64,
    pub cost_microusd: Option<i64>,
}

impl Loss {
    fn add(&mut self, tagged: &Tagged) {
        self.records += 1;
        self.lost_ms = self.lost_ms.saturating_add(tagged.lost_ms);
        if let Some(cost) = tagged.cost_microusd {
            self.cost_microusd = Some(self.cost_microusd.unwrap_or(0).saturating_add(cost));
        }
    }
}

/// One cause's totals. A failed attempt includes the failed checks and turns inside it, so the
/// kinds of record overlap in time and cost: each kind is summed on its own and never added
/// to another.
#[derive(Clone, Debug, Serialize)]
pub struct CauseTotals {
    pub cause: String,
    pub meaning: String,
    pub records: i64,
    pub by_source: BTreeMap<String, Loss>,
}

/// Time and cost lost for each tagged record, read from the record itself: a step's own
/// duration and calls, an attempt's active time and the calls of its steps, and an
/// escalation's wait for the owner.
const TAGGED: &str =
    "SELECT f.source,f.cause,f.reason,f.author,f.attempt_id,f.step_id,f.message_id,
    coalesce(CASE f.source
      WHEN 'attempt' THEN (SELECT active_ms FROM attempts WHERE id=f.attempt_id)
      WHEN 'escalation' THEN (SELECT w.ended_at_ms-w.started_at_ms FROM owner_waits w
          JOIN discussion_messages m ON m.id=f.message_id
          WHERE w.task_id=f.task_id AND w.started_at_ms>=m.created_at_ms-5000
          ORDER BY w.started_at_ms LIMIT 1)
      ELSE (SELECT finished_at_ms-started_at_ms FROM attempt_steps WHERE id=f.step_id)
    END,0),
    CASE f.source
      WHEN 'attempt' THEN (SELECT sum(c.cost_microusd) FROM model_calls c
          JOIN attempt_steps s ON s.id=c.step_id WHERE s.attempt_id=f.attempt_id)
      WHEN 'escalation' THEN NULL
      ELSE (SELECT sum(cost_microusd) FROM model_calls WHERE step_id=f.step_id)
    END
  FROM failure_causes f";

fn tagged(db: &Connection, filter: &str, key: i64) -> Result<Vec<Tagged>> {
    let mut statement = db.prepare_cached(&format!("{TAGGED} WHERE {filter} ORDER BY f.id"))?;
    Ok(statement
        .query_map([key], tagged_row)?
        .collect::<rusqlite::Result<_>>()?)
}

/// Every tagged record of one project, or of all of them.
pub(super) fn tagged_in(db: &Connection, project: Option<i64>) -> Result<Vec<Tagged>> {
    let mut statement = db.prepare_cached(&format!(
        "{TAGGED} WHERE (?1 IS NULL OR f.project_id=?1) ORDER BY f.id"
    ))?;
    Ok(statement
        .query_map([project], tagged_row)?
        .collect::<rusqlite::Result<_>>()?)
}

fn tagged_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Tagged> {
    Ok(Tagged {
        source: row.get(0)?,
        cause: row.get(1)?,
        reason: row.get(2)?,
        author: row.get(3)?,
        attempt: row.get(4)?,
        step: row.get(5)?,
        message: row.get(6)?,
        lost_ms: row.get(7)?,
        cost_microusd: row.get(8)?,
    })
}

pub(super) fn of_task(db: &Connection, task: i64) -> Result<Vec<Tagged>> {
    tagged(db, "f.task_id=?1", task)
}

/// Evidence beyond this is cut: ops reads many records in one turn.
const EVIDENCE_CHARS: usize = 1200;

fn clip(text: Option<String>) -> String {
    let text = text.unwrap_or_default();
    let text = text.trim();
    match text.char_indices().nth(EVIDENCE_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

impl Service {
    /// Finished records of `task` that carry no cause yet, at most `limit`, oldest first.
    pub(crate) fn untagged_causes(&self, task: i64, limit: usize) -> Result<Vec<Untagged>> {
        let db = self.db.connection();
        let mut found = Vec::new();
        let mut steps = db.prepare_cached(
            "SELECT s.id,s.attempt_id,s.role,s.state,s.check_name,s.exit_code,s.report,s.final_question
             FROM attempt_steps s
             WHERE s.task_id=?1 AND s.state<>'running'
               AND ((s.role='check' AND s.state='failed')
                 OR (s.role IN ('review','validation') AND s.state='changes_requested')
                 OR s.role='remediation')
               AND NOT EXISTS (SELECT 1 FROM failure_causes f WHERE f.step_id=s.id)
             ORDER BY s.id",
        )?;
        for row in steps.query_map([task], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<i64>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })? {
            let (id, attempt, role, state, check, exit, report, question) = row?;
            let (source, head) = match role.as_str() {
                "check" => (
                    Source::Check,
                    format!(
                        "check {} failed, exit code {}",
                        check.unwrap_or_default(),
                        exit.map_or_else(|| "none".into(), |code| code.to_string())
                    ),
                ),
                "remediation" => (Source::Remediation, format!("remediator turn {state}")),
                _ => (Source::Blocker, format!("{role} requested changes")),
            };
            let mut evidence = format!("{head}\n{}", clip(report));
            if let Some(question) = question {
                evidence.push_str(&format!("\nIt asked the owner: {}", clip(Some(question))));
            }
            found.push(Untagged {
                source,
                id,
                attempt: Some(attempt),
                evidence,
            });
        }
        let mut attempts = db.prepare_cached(
            "SELECT a.id,a.failure_category,a.outcome FROM attempts a
             WHERE a.task_id=?1 AND a.state='failed'
               AND NOT EXISTS (SELECT 1 FROM failure_causes f WHERE f.attempt_id=a.id AND f.source='attempt')
             ORDER BY a.id",
        )?;
        for row in attempts.query_map([task], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })? {
            let (id, category, outcome) = row?;
            found.push(Untagged {
                source: Source::Attempt,
                id,
                attempt: Some(id),
                evidence: format!(
                    "attempt failed, category {}\n{}",
                    category.unwrap_or_default(),
                    clip(outcome)
                ),
            });
        }
        let mut asks = db.prepare_cached(
            "SELECT e.message_id,e.question,e.setup_problem FROM escalations e
             WHERE e.task_id=?1
               AND NOT EXISTS (SELECT 1 FROM failure_causes f WHERE f.message_id=e.message_id)
             ORDER BY e.message_id",
        )?;
        for row in asks.query_map([task], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })? {
            let (id, question, problem) = row?;
            let mut evidence = format!("the work asked the owner: {}", clip(Some(question)));
            if let Some(problem) = problem {
                evidence.push_str(&format!("\nSetup problem: {}", clip(Some(problem))));
            }
            found.push(Untagged {
                source: Source::Escalation,
                id,
                attempt: None,
                evidence,
            });
        }
        found.truncate(limit);
        Ok(found)
    }

    /// Stores the causes in one transaction. `model` is the ops model that tagged them, or
    /// None when ops could not and every cause is [`Cause::Unknown`], written by ktask.
    pub(crate) fn record_causes(
        &mut self,
        task: i64,
        model: Option<&ModelConfig>,
        tags: &[Tag<'_>],
    ) -> Result<()> {
        let author = model.map_or_else(
            || "ktask".to_owned(),
            |model| format!("{}/{}", model.provider, model.model),
        );
        let now = now_ms();
        let tx = self.db.connection().unchecked_transaction()?;
        for tag in tags {
            let record = tag.record;
            let (step, attempt, message) = match record.source {
                Source::Attempt => (None, Some(record.id), None),
                Source::Escalation => (None, None, Some(record.id)),
                _ => (Some(record.id), record.attempt, None),
            };
            tx.execute(
                "INSERT OR IGNORE INTO failure_causes(project_id,task_id,source,attempt_id,step_id,message_id,cause,reason,author,recorded_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![
                    self.project_id,
                    task,
                    record.source.as_str(),
                    attempt,
                    step,
                    message,
                    tag.cause.as_str(),
                    tag.reason,
                    author,
                    now
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// What each cause cost in this project, every cause of the list in its order.
    pub fn cause_totals(&self) -> Result<Vec<CauseTotals>> {
        let rows = tagged(self.db.connection(), "f.project_id=?1", self.project_id)?;
        Ok(Cause::ALL
            .into_iter()
            .map(|cause| {
                let mut totals = CauseTotals {
                    cause: cause.as_str().into(),
                    meaning: cause.meaning().into(),
                    records: 0,
                    by_source: BTreeMap::new(),
                };
                for row in rows.iter().filter(|row| row.cause == totals.cause) {
                    totals.records += 1;
                    totals
                        .by_source
                        .entry(row.source.clone())
                        .or_default()
                        .add(row);
                }
                totals
            })
            .collect())
    }
}
