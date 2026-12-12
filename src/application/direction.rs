//! The final judge's call at the end of every round: is the work getting closer to done, and
//! is this the right direction? The call is stored with the verdict that made it and read by
//! task, so it carries across attempts, restarts and replans.
use super::{execution::Run, *};
use std::collections::BTreeMap;

stored_names! {
    pub enum Call {
        /// Fewer or smaller blockers, more criteria met, the change not growing without reason.
        Improving => "improving",
        /// Not improving, or the wrong approach: the worker follows the judge's plan next.
        Redirect => "redirect",
        /// The better direction would change an explicit requirement: the owner decides.
        Question => "question",
    }
}

/// A call as the judge gave it and the supervisor accepted it.
#[derive(Clone, Debug)]
pub(crate) struct Direction {
    pub call: Call,
    pub evidence: String,
    /// The redirect plan; set exactly for a redirect.
    pub plan: Option<String>,
    /// The owner question; set exactly for a question.
    pub question: Option<String>,
}

impl Direction {
    pub(crate) fn report_section(&self) -> String {
        use std::fmt::Write;

        let mut section = format!("\nDirection · {}: {}", self.call, self.evidence);
        if let Some(plan) = &self.plan {
            let _ = write!(section, "\nRedirect plan: {plan}");
        }
        if let Some(question) = &self.question {
            let _ = write!(section, "\nQuestion for the owner: {question}");
        }
        section
    }

    pub(super) fn for_step(db: &Connection, step: i64) -> Result<Option<Self>> {
        Ok(db
            .prepare_cached(
                "SELECT call,evidence,plan,question FROM direction_calls WHERE step_id=?1",
            )?
            .query_row([step], |row| {
                Ok(Self {
                    call: row.get(0)?,
                    evidence: row.get(1)?,
                    plan: row.get(2)?,
                    question: row.get(3)?,
                })
            })
            .optional()?)
    }

    /// The Activity line of the call, without the evidence.
    pub fn headline(&self, round: i64) -> String {
        let evidence = one_line(&self.evidence);
        match self.call {
            Call::Improving => format!("Direction · round {round} · improving: {evidence}"),
            Call::Redirect => format!("Direction · round {round} · redirect: {evidence}"),
            Call::Question => {
                format!("Direction · round {round} · question for the owner: {evidence}")
            }
        }
    }
}

/// One stored call.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Recorded {
    pub attempt: i64,
    pub round: i64,
    #[serde(serialize_with = "serialize_call")]
    pub call: Call,
    pub evidence: String,
    pub plan: Option<String>,
    pub question: Option<String>,
}

fn serialize_call<S: serde::Serializer>(
    call: &Call,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(call.as_str())
}

/// Whitespace collapsed, so a multi-line judgment reads as one line.
pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Verdicts in a row that blocked the same criterion before a redirect is due.
const REPEATED_VERDICTS: usize = 2;

pub(super) fn record(
    tx: &Transaction<'_>,
    step: i64,
    round: i64,
    direction: &Direction,
) -> Result<()> {
    let at = now_ms();
    require(
        tx.execute(
            "INSERT INTO direction_calls(step_id,attempt_id,task_id,repair_round,call,evidence,plan,question,recorded_at_ms)
             SELECT id,attempt_id,task_id,?2,?3,?4,?5,?6,?7 FROM attempt_steps WHERE id=?1 AND role='validation'",
            params![
                step,
                round,
                direction.call,
                direction.evidence,
                direction.plan,
                direction.question,
                at
            ],
        )? == 1,
        "Only a validation step makes a direction call",
    )?;
    // Activity shows the call as it shows every other event of the task.
    tx.execute(
        "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
         SELECT project_id,task_id,attempt_id,?2,'direction.call','info',?3 FROM attempt_steps WHERE id=?1",
        params![step, at, direction.headline(round)],
    )?;
    Ok(())
}

pub(super) fn read(db: &Connection, attempt: i64) -> Result<Vec<Recorded>> {
    let mut statement = db.prepare_cached(
        "SELECT attempt_id,repair_round,call,evidence,plan,question FROM direction_calls
         WHERE attempt_id=?1 ORDER BY step_id",
    )?;
    Ok(statement
        .query_map([attempt], recorded)?
        .collect::<rusqlite::Result<_>>()?)
}

fn recorded(row: &rusqlite::Row<'_>) -> rusqlite::Result<Recorded> {
    Ok(Recorded {
        attempt: row.get(0)?,
        round: row.get(1)?,
        call: row.get(2)?,
        evidence: row.get(3)?,
        plan: row.get(4)?,
        question: row.get(5)?,
    })
}

impl Service {
    /// Every call made for `task`, oldest first, across its attempts and revisions.
    pub(crate) fn direction_history(&self, task: i64) -> Result<Vec<Recorded>> {
        let mut statement = self.db.connection().prepare(
            "SELECT attempt_id,repair_round,call,evidence,plan,question FROM direction_calls
             WHERE task_id=?1 ORDER BY step_id",
        )?;
        Ok(statement
            .query_map([task], recorded)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// What the final judge compares the round with: the calls of every earlier round of the
    /// task, and the criteria its last verdicts blocked again and again.
    pub fn direction_digest(&self, run: &Run) -> Result<String> {
        let mut text = String::new();
        let history = self.direction_history(run.task)?;
        if history.is_empty() {
            text.push_str("\nDirection calls of earlier rounds: none; this is the first.");
        } else {
            text.push_str("\nDirection calls of earlier rounds of this task, oldest first:");
            for call in &history {
                text.push_str(&format!(
                    "\n- attempt #{} · round {} · {}: {}",
                    call.attempt,
                    call.round,
                    call.call,
                    one_line(&call.evidence)
                ));
                if let Some(plan) = &call.plan {
                    text.push_str(&format!(" Plan: {}", one_line(plan)));
                }
            }
        }
        for (criterion, rounds) in self.repeated_criteria(run)? {
            text.push_str(&format!(
                "\nSupervisor signal: criterion {criterion} was blocked in each of the last {rounds} verdicts. The same behaviour is blocked again; unless this round proves it is now closer, the direction is not improving."
            ));
        }
        Ok(text)
    }

    /// Criteria of this revision that each of the latest verdicts left unmet, with how many
    /// verdicts in a row, only when that is at least [`REPEATED_VERDICTS`].
    fn repeated_criteria(&self, run: &Run) -> Result<Vec<(i64, usize)>> {
        let db = self.db.connection();
        let verdicts: Vec<i64> = db
            .prepare(
                "SELECT id FROM attempt_steps WHERE task_id=?1 AND revision=?2 AND role='validation'
                 AND state IN ('succeeded','changes_requested') ORDER BY id",
            )?
            .query_map(params![run.task, run.revision], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut unmet: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        let mut statement = db.prepare(
            "SELECT step_id,criterion_ordinal FROM criterion_results
             WHERE task_id=?1 AND revision=?2 AND state='needs_work'",
        )?;
        for row in statement.query_map(params![run.task, run.revision], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })? {
            let (step, criterion) = row?;
            unmet.entry(criterion).or_default().push(step);
        }
        Ok(unmet
            .into_iter()
            .filter_map(|(criterion, steps)| {
                let streak = verdicts
                    .iter()
                    .rev()
                    .take_while(|verdict| steps.contains(verdict))
                    .count();
                (streak >= REPEATED_VERDICTS).then_some((criterion, streak))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_reads_as_one_activity_line() {
        let call = Direction {
            call: Call::Redirect,
            evidence: "Criterion 1 failed\nthree rounds in a row".into(),
            plan: Some("Use Cargo".into()),
            question: None,
        };
        assert_eq!(
            call.headline(2),
            "Direction · round 2 · redirect: Criterion 1 failed three rounds in a row"
        );
    }

    #[test]
    fn every_call_name_is_allowed_by_the_schema() {
        let allowed = include_str!("../../migrations/0001_relational_state.sql")
            .lines()
            .find(|line| line.contains("call TEXT NOT NULL CHECK"))
            .expect("call constraint");
        for &call in Call::ALL {
            assert!(allowed.contains(&format!("'{call}'")), "{call} missing");
        }
        assert_eq!(allowed.matches('\'').count(), 2 * Call::ALL.len());
    }
}
