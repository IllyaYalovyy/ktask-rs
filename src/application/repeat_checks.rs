//! Durable progress for one series of fresh full-suite runs.
use super::{
    Service,
    check_report::Report,
    execution::{Check, Run},
    require,
};
use crate::storage::Result;
use rusqlite::params;

#[derive(Clone, Copy)]
pub(crate) struct RepeatCheck {
    pub after_step: i64,
    pub run_number: i64,
}

pub(crate) struct RecordedRepeatCheck {
    pub step: i64,
    pub check_id: i64,
    pub run_number: i64,
    pub tree: Option<String>,
    pub passed: bool,
    pub report: String,
    pub check_report: Report,
    pub pending: Option<PendingRepeatLog>,
}

pub(crate) struct PendingRepeatLog {
    pub output: (i64, i64),
    pub bytes: Option<i64>,
}

impl Service {
    /// A new phase, tree, base or check plan starts a new series. Saving the same
    /// phase on resume leaves the series open, including results awaiting publication.
    pub(crate) fn repeat_check_progress(
        &self,
        run: &Run,
        checks: &[Check],
        source: (&str, &str),
    ) -> Result<(i64, Vec<RecordedRepeatCheck>)> {
        let plan = serde_json::to_string(&(source, run.definition.check_runs, checks))
            .map_err(std::io::Error::other)?;
        let db = self.db.connection();
        let after_step = db.query_row(
            "UPDATE attempt_progress
             SET repeat_check_after_step=CASE WHEN repeat_check_plan=?3 THEN repeat_check_after_step
                 ELSE (SELECT coalesce(max(id),0) FROM attempt_steps WHERE attempt_id=?1) END,
                 repeat_check_plan=?3
             WHERE attempt_id=?1 AND phase IN ('check','verify_fix')
               AND EXISTS (SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running')
             RETURNING repeat_check_after_step",
            params![run.attempt, run.token, plan],
            |row| row.get(0),
        )?;
        let recorded = db.prepare(
            "SELECT s.id,s.project_check_id,s.repeat_check_run,s.source_tree,s.state='succeeded',
                    s.report,s.check_report,p.output_start,p.output_end,p.output_bytes
             FROM attempt_steps s LEFT JOIN pending_transcripts p ON p.step_id=s.id
             WHERE s.attempt_id=?1 AND s.repeat_check_after_step=?2 AND s.id>?2
               AND s.repeat_check_run IS NOT NULL AND s.reused_from_step_id IS NULL
               AND s.exit_code IS NOT NULL AND s.check_report IS NOT NULL
               AND s.state IN ('succeeded','failed')
             ORDER BY s.id",
        )?.query_map(params![run.attempt, after_step], |row| {
            Ok(RecordedRepeatCheck {
                step: row.get(0)?,
                check_id: row.get(1)?,
                run_number: row.get(2)?,
                tree: row.get(3)?,
                passed: row.get(4)?,
                report: row.get(5)?,
                check_report: Report::decode(row.get(6)?)?,
                pending: row.get::<_, Option<i64>>(7)?.zip(row.get::<_, Option<i64>>(8)?).map(
                    |output| Ok::<_, rusqlite::Error>(PendingRepeatLog { output, bytes: row.get(9)? }),
                ).transpose()?,
            })
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((after_step, recorded))
    }
}

impl RecordedRepeatCheck {
    pub(crate) fn matches_position(
        &self,
        check: &Check,
        run_number: i64,
        base: &str,
    ) -> Result<()> {
        require(
            self.check_id == check.id
                && self.run_number == run_number
                && self.check_report.matches_review_base(base),
            "Recorded repeat check does not match its verification plan",
        )
    }
}
