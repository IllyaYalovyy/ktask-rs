//! Persisted progress within an attempt; a review finding is ordinary work.
use super::{
    execution::{REMEDIATOR_SCOPE, REMEDIATOR_STEP, Run, append_output_record},
    repair_round::Start,
    *,
};

/// A decision recorded in the same transaction as the progress that follows from it.
pub(crate) trait Decision {
    fn record(&self, tx: &Transaction<'_>, run: &Run) -> Result<()>;
}

pub const REPAIR_ROUNDS: i64 = 10;
/// Rounds the worker gets for a repair plan from the remediator, when fewer are left.
pub const PLAN_ROUNDS: i64 = 3;
/// Decided remediator turns for one task before it stops for the owner.
pub const REMEDIATOR_TURNS: i64 = 3;
pub(crate) const BASELINE_FAILURE_NOTE: &str = "The starting checks failed before implementation. Repair their cause as the plan says and complete the original task; baseline repair alone does not satisfy the goal.";
pub(crate) const BLOCKING_REVIEW_HEADER: &str =
    "\nReviewers' findings (advice; the final judge decides which block):\n";
pub(crate) const BLOCKING_JUDGE_HEADER: &str =
    "\nBlockers (scope only; not proof of current success):\n";

stored_names! {
    /// Where an attempt stands in its workflow (`attempt_progress.phase`).
    pub enum Phase {
        Baseline => "baseline",
        Implement => "implement",
        Judge => "judge",
        Replanned => "replanned",
        Fix => "fix",
        Integrate => "integrate",
        Check => "check",
        Review => "review",
        Validate => "validate",
        // The supervisor checks the remediator's own fix; a pass completes the task.
        VerifyFix => "verify_fix",
        // Stored by earlier versions only: read back as Validate.
        Decide => "decide",
        // Stored by earlier versions only: read back as Judge.
        FinalJudge => "final_judge",
        Complete => "complete",
    }
}

impl Phase {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Baseline => "Starting checks",
            Self::Implement => "Implement",
            Self::Judge | Self::FinalJudge => "Remediate",
            Self::Fix => "Repair",
            Self::Integrate => "Integrate remote changes",
            Self::Check => "Check",
            Self::Review => "Review",
            Self::Validate | Self::Decide => "Validate",
            Self::VerifyFix => "Check the remediator's fix",
            Self::Replanned | Self::Complete => "Complete",
        }
    }
}

pub(crate) fn display_label(message: &str) -> std::borrow::Cow<'_, str> {
    const LEGACY: &str = "Workflow · Fix · repair round ";
    if let Some(rest) = message.strip_prefix(LEGACY) {
        format!("Workflow · Repair · repair round {rest}").into()
    } else {
        message.into()
    }
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub round: i64,
    pub phase: Phase,
    pub context: String,
    pub evidence: String,
    pub verified_tree: String,
    /// Supervisor explanation for a workflow transition outside the normal repair loop.
    pub why: String,
}

/// The recorded cause and action of a live repair, without its prompts or transcripts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Repair {
    pub phase: Phase,
    pub round: i64,
    pub why: String,
}

pub(super) fn active_repair(db: &Connection, attempt: i64) -> Result<Option<Repair>> {
    Ok(db
        .prepare_cached(
            "SELECT phase,repair_round,why FROM attempt_progress
             WHERE attempt_id=?1 AND phase IN ('fix','judge','final_judge','verify_fix')
               AND trim(why)<>''",
        )?
        .query_row([attempt], |row| {
            Ok(Repair {
                phase: row.get(0)?,
                round: row.get(1)?,
                why: row.get(2)?,
            })
        })
        .optional()?)
}

impl Progress {
    pub(super) fn reserve_repair(&mut self, why: &str) -> Result<()> {
        require(
            self.round < REPAIR_ROUNDS,
            "The repair-round limit is exhausted",
        )?;
        self.round += 1;
        self.why = why.lines().next().unwrap_or_default().to_owned();
        Ok(())
    }

    pub fn label(&self) -> String {
        let label = format!(
            "Workflow · {} · repair round {}/{REPAIR_ROUNDS}",
            self.phase.label(),
            self.round
        );
        match self.why.as_str() {
            "" => label,
            why => format!("{label}\nWhy: {why}"),
        }
    }
}

impl Service {
    pub fn progress(&self, run: &Run) -> Result<Option<Progress>> {
        self.db.connection().query_row(
            "SELECT repair_round,phase,context,evidence,verified_tree,why FROM attempt_progress WHERE attempt_id=?1",
            [run.attempt],
            read_progress,
        ).optional().map_err(Into::into)
    }

    pub fn prior_progress(&self, run: &Run) -> Result<Option<Progress>> {
        self.db
            .connection()
            .query_row(
                "SELECT p.repair_round,p.phase,p.context,p.evidence,p.verified_tree,p.why
             FROM attempt_progress p JOIN attempts a ON a.id=p.attempt_id
             LEFT JOIN attempt_delivery d ON d.attempt_id=a.id
             WHERE (a.task_id=?1 OR d.repair_origin_task=?1) AND a.id<?2 ORDER BY a.id DESC LIMIT 1",
                params![run.task, run.attempt],
                read_progress,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Whether this attempt ran anything but the remediator: if not, the remediator that
    /// opens it takes over from the task's previous failed attempt.
    pub fn attempt_worked(&self, run: &Run) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM attempt_steps WHERE attempt_id=?1 AND role<>'remediation')",
            [run.attempt],
            |r| r.get(0),
        )?)
    }

    /// Whether this attempt is still at its starting state: it opened with the starting
    /// checks and no worker has begun the task in it (a turn on a failing start is not the
    /// task's work). A remediator called then is settling the start, not the task's work. (An attempt that opens with the remediator
    /// carries the work of the attempt before it.)
    pub fn at_starting_state(&self, run: &Run) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM attempt_steps WHERE attempt_id=?1 AND role='execution'
                 AND workflow_phase IS NOT 'baseline')
               AND coalesce((SELECT role='check' AND (?2=1 OR workflow_phase='baseline')
                   FROM attempt_steps WHERE attempt_id=?1 ORDER BY id LIMIT 1),0)",
            params![run.attempt, run.definition.check_runs],
            |r| r.get(0),
        )?)
    }

    /// Whether the final judge has ruled on this attempt's work at least once. Work the
    /// remediator settles before that has had no independent review yet.
    pub fn attempt_was_judged(&self, run: &Run) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM attempt_steps WHERE attempt_id=?1 AND role='validation'
             AND state IN ('succeeded','changes_requested'))",
            [run.attempt],
            |r| r.get(0),
        )?)
    }

    /// Supervisor check rounds that failed in a row since the work was last reviewed or the
    /// remediator last decided: the largest count of failures of one check. It says whether
    /// a task that stopped did so on its checks or on its review.
    pub fn consecutive_check_failures(&self, run: &Run) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT coalesce(max(failures),0) FROM (SELECT count(*) AS failures FROM attempt_steps
             WHERE attempt_id=?1 AND role='check' AND state='failed'
               AND id>coalesce((SELECT max(id) FROM attempt_steps WHERE attempt_id=?1
                 AND role IN ('review','validation','remediation')),0)
             GROUP BY project_check_id)",
            [run.attempt],
            |r| r.get(0),
        )?)
    }

    /// Remediator turns that reached a decision for this task since it was last started
    /// or retried. A question for the owner is not counted.
    pub fn remediator_turns(&self, run: &Run) -> Result<i64> {
        Ok(self.db.connection().query_row(
            &format!(
                "SELECT count(*) FROM attempt_steps s
             JOIN attempts a ON a.id=s.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN ai_sessions ai ON ai.id=s.session_id
             WHERE a.task_id=?1 AND a.number>t.counted_from AND {REMEDIATOR_STEP}
               AND s.state='succeeded' AND s.final_question IS NULL"
            ),
            params![run.task, REMEDIATOR_SCOPE],
            |r| r.get(0),
        )?)
    }

    /// The completed remediator turn that preceded verification of its fix.
    pub(crate) fn remediator_report(&self, run: &Run) -> Result<Option<String>> {
        self.db
            .connection()
            .query_row(
                &format!(
                    "SELECT s.report FROM attempt_steps s JOIN ai_sessions ai ON ai.id=s.session_id
                     WHERE s.attempt_id=?1 AND {REMEDIATOR_STEP} AND s.state='succeeded'
                     ORDER BY s.ordinal DESC LIMIT 1"
                ),
                params![run.attempt, REMEDIATOR_SCOPE],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(Into::into)
    }

    /// Whether the task's latest attempt ended in a judge's replan, so its next attempt is
    /// the supervisor's repair and keeps the task's repair-round count.
    pub fn replan_pending(&self, task: i64) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM attempt_progress WHERE phase=?2 AND attempt_id=(SELECT max(id) FROM attempts WHERE task_id=?1))",
            params![task, Phase::Replanned],
            |r| r.get(0),
        )?)
    }

    /// Only the supervisor that applied a judge's replan can authorize its next worker.
    pub fn replan_applied(&self, run: &Run) -> Result<()> {
        require(self.db.connection().execute(
            "UPDATE attempt_progress SET phase=?3 WHERE attempt_id=?1 AND phase=?4
             AND EXISTS (SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?2 AND state='interrupted')",
            params![run.attempt,run.token,Phase::Replanned,Phase::Judge],
        )? == 1, "Replanned attempt changed before handoff")
    }

    /// The runner owns this row through its attempt token, including during resume.
    pub fn save_progress(&mut self, run: &Run, progress: &Progress) -> Result<()> {
        self.save_workflow(run, progress, None, None)
    }

    pub(crate) fn save_repair_round(
        &mut self,
        run: &Run,
        progress: &Progress,
        start: &Start<'_>,
        decision: Option<&dyn Decision>,
    ) -> Result<()> {
        self.save_workflow(run, progress, decision, Some(start))
    }

    /// Saves the workflow together with the decision it follows, in one transaction.
    pub(crate) fn save_decision(
        &mut self,
        run: &Run,
        progress: &Progress,
        decision: &dyn Decision,
    ) -> Result<()> {
        self.save_workflow(run, progress, Some(decision), None)
    }

    fn save_workflow(
        &mut self,
        run: &Run,
        progress: &Progress,
        decision: Option<&dyn Decision>,
        start: Option<&Start<'_>>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let label = progress.label();
        require(tx.execute(
            "UPDATE attempts SET report=?3 WHERE id=?1 AND execution_token=?2 AND state='running'",
            params![run.attempt,run.token,label],
        )? == 1, "Attempt ownership lost")?;
        let close_repair = start.is_some()
            || !matches!(progress.phase, Phase::Fix | Phase::Integrate | Phase::Check)
                && (progress.phase != Phase::Review || run.runs_checks());
        // A resource diagnosis can reserve another round without leaving Repair.
        tx.execute(
            "UPDATE repair_rounds SET closed=1 WHERE closed=0 AND (round<>?2 OR ?3)
             AND event_id IN (SELECT id FROM events WHERE attempt_id=?1 AND kind='workflow.progress')",
            params![run.attempt, progress.round, close_repair],
        )?;
        tx.execute(
            "INSERT INTO attempt_progress(attempt_id,repair_round,phase,context,evidence,verified_tree,why)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(attempt_id) DO UPDATE SET repair_round=excluded.repair_round,
                 repeat_check_plan=CASE WHEN phase=excluded.phase THEN repeat_check_plan END,
                 phase=excluded.phase,context=excluded.context,evidence=excluded.evidence,
                 verified_tree=excluded.verified_tree,why=excluded.why",
            params![
                run.attempt,
                progress.round,
                progress.phase,
                progress.context,
                progress.evidence,
                progress.verified_tree,
                progress.why
            ],
        )?;
        tx.execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message,workflow_key)
             VALUES (?1,?2,?3,?4,'workflow.progress','info',?5,?6)",
            params![self.project_id, run.task, run.attempt, now_ms(), label, progress.phase],
        )?;
        if let Some(start) = start {
            let event = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO repair_rounds(event_id,round,stage,check_name,summary,timeout_reason)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    event,
                    progress.round,
                    start.stage,
                    start.check,
                    start.summary,
                    start.timeout_reason
                ],
            )?;
            // The bounded workflow marker uses the log's order even at its producer limit.
            let sequence =
                append_output_record(&tx, run.attempt, "system", &start.log_line(progress.round))?;
            tx.execute(
                "INSERT INTO repair_round_output(event_id,attempt_id,sequence) VALUES (?1,?2,?3)",
                params![event, run.attempt, sequence],
            )?;
        }
        if let Some(decision) = decision {
            decision.record(&tx, run)?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn read_progress(r: &rusqlite::Row<'_>) -> rusqlite::Result<Progress> {
    // Phases only earlier versions stored continue as their present equivalents.
    let phase = match r.get(1)? {
        Phase::Decide => Phase::Validate,
        Phase::FinalJudge => Phase::Judge,
        phase => phase,
    };
    Ok(Progress {
        round: r.get(0)?,
        phase,
        context: r.get(2)?,
        evidence: r.get(3)?,
        verified_tree: r.get(4)?,
        why: r.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::Phase;

    #[test]
    fn every_phase_name_round_trips_and_is_allowed_by_the_schema() {
        let allowed = include_str!("../../migrations/0001_relational_state.sql")
            .lines()
            .find(|line| line.contains("phase TEXT NOT NULL CHECK"))
            .expect("phase constraint");
        for &phase in Phase::ALL {
            assert_eq!(Phase::parse(phase.as_str()), Some(phase));
            assert!(
                allowed.contains(&format!("'{phase}'")),
                "{phase} missing from schema"
            );
        }
        assert_eq!(allowed.matches('\'').count(), 2 * Phase::ALL.len());
        assert_eq!(Phase::parse("unknown"), None);
    }
}
