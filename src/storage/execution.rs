//! Transactional execution records only. No processes, scheduler, cleanup, or provider calls.
//! The future runner must satisfy workspace safety before recording a start.
use super::{Database, Error, Result};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

pub struct StartAttempt<'a> {
    pub task_id: i64,
    pub expected_version: i64,
    pub execution_token: &'a str,
    pub now_ms: i64,
}

fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::Conflict(message.into()))
    }
}

fn require_queue_admission(tx: &Transaction<'_>, task: i64) -> Result<()> {
    let halted: bool = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM execution_sessions s JOIN tasks t ON t.project_id=s.project_id
             WHERE t.id=?1 AND (s.state='paused' OR
                 (s.stopped_after_task IS NOT NULL AND s.completion_continuation_task IS NOT t.id))
         )",
        [task],
        |row| row.get(0),
    )?;
    require(
        !halted,
        "Queue was paused or stopped before attempt admission",
    )
}

fn changed(tx: &Transaction<'_>, task: i64, now: i64, kind: &str, message: &str) -> Result<()> {
    tx.execute(
        "UPDATE tasks SET row_version = row_version + 1, updated_at_ms = ?2 WHERE id = ?1",
        params![task, now],
    )?;
    tx.execute("INSERT INTO events(project_id, task_id, attempt_id, occurred_at_ms, kind, level, message)
        SELECT project_id, id, latest_attempt_id, ?2, ?3, 'info', ?4 FROM task_details WHERE id = ?1",
        params![task, now, kind, message])?;
    Ok(())
}

impl Database {
    /// Records a start; it is NOT permission to spawn a worker or discard workspace changes.
    pub fn start_attempt(&mut self, command: StartAttempt<'_>) -> Result<i64> {
        self.start_attempt_with_base(command, None, false, false, false)
    }
    pub(crate) fn start_attempt_with_base(
        &mut self,
        command: StartAttempt<'_>,
        base: Option<&str>,
        restart_limits: bool,
        recheck: bool,
        setup_only: bool,
    ) -> Result<i64> {
        let tx = self
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let task: Option<(i64, i64, String)> = tx
            .query_row(
                "SELECT project_id, revision, kind FROM current_tasks
             WHERE id = ?1 AND row_version = ?2 AND lifecycle = 'ready'
               AND (status IN ('ready','failed') OR (?4 AND status='dependency_wait'))
               AND revision_lifecycle = 'ready'
               AND (?3 OR status='failed' OR attempt_limit IS NULL OR attempts_used < attempt_limit)",
                params![command.task_id, command.expected_version, restart_limits, recheck],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (project, revision, kind) = task.ok_or_else(|| {
            Error::Conflict(
                "task is stale, not current, not ready, or its attempt budget is exhausted".into(),
            )
        })?;
        require_queue_admission(&tx, command.task_id)?;
        require(
            kind != "human",
            "Human tasks require acknowledgment, not AI execution",
        )?;
        let configured: i64 = tx.query_row(
            "SELECT count(*) FROM revision_models WHERE task_id = ?1 AND revision = ?2",
            params![command.task_id, revision],
            |r| r.get(0),
        )?;
        require(
            configured == 4,
            "configure every task model role before execution",
        )?;
        require(tx.query_row("SELECT EXISTS(SELECT 1 FROM acceptance_criteria WHERE task_id = ?1 AND revision = ?2)",
            params![command.task_id, revision], |r| r.get(0))?, "task has no acceptance criteria")?;
        if restart_limits {
            tx.execute(
                "UPDATE tasks SET counted_from=(SELECT count(*) FROM attempts WHERE task_id=?1) WHERE id=?1",
                [command.task_id],
            )?;
        }
        tx.execute(
            "INSERT INTO attempts(project_id, task_id, revision, number, state, execution_token, started_at_ms, base_commit, observer_handoff)
             VALUES (?1, ?2, ?3, (SELECT coalesce(max(number), 0) + 1 FROM attempts WHERE task_id = ?2), 'running', ?4, ?5, ?6, 'retained')",
            params![project, command.task_id, revision, command.execution_token, command.now_ms,base])?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO attempt_output_usage(attempt_id,bytes,rows) VALUES (?1,0,0)",
            [id],
        )?;
        tx.execute(
            "UPDATE tasks SET reset_pending=0,reset_worktree=NULL WHERE id=?1",
            [command.task_id],
        )?;
        changed(
            &tx,
            command.task_id,
            command.now_ms,
            "attempt.started",
            "Current task attempt recorded",
        )?;
        if setup_only {
            tx.execute(
                "UPDATE events SET workflow_key='setup_only'
                 WHERE attempt_id=?1 AND kind='attempt.started'",
                [id],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Resumes the existing attempt once its timed wait is over; an owner ends it first.
    pub fn resume_attempt(&mut self, command: StartAttempt<'_>) -> Result<()> {
        self.resume_attempt_for(command, false)
    }

    pub(crate) fn resume_attempt_for(
        &mut self,
        command: StartAttempt<'_>,
        recheck: bool,
    ) -> Result<()> {
        let tx = self
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_queue_admission(&tx, command.task_id)?;
        let changed_rows = tx.execute(
            "UPDATE attempts SET state = 'running', wait_reason = NULL, waiting_since_ms = NULL, resume_at_ms = NULL,
                 observer_handoff = 'retained', observer_blocker = NULL
             WHERE task_id = ?1 AND execution_token = ?3 AND state IN ('waiting', 'paused')
               AND (waiting_since_ms IS NULL OR waiting_since_ms <= ?4)
               AND (resume_at_ms IS NULL OR resume_at_ms <= ?4)
               AND NOT EXISTS (SELECT 1 FROM questions WHERE attempt_id = attempts.id AND state = 'open')
               AND ((?5 AND wait_reason='dependency') OR (NOT ?5 AND wait_reason IS NOT 'dependency'))
               AND id IN (SELECT latest_attempt_id FROM current_tasks WHERE id = ?1 AND row_version = ?2)
               AND EXISTS (SELECT 1 FROM task_revisions r WHERE r.task_id = attempts.task_id
                   AND r.revision = attempts.revision
                   AND (?5 OR r.attempt_timeout_ms IS NULL OR attempts.active_ms < r.attempt_timeout_ms))",
            params![command.task_id, command.expected_version, command.execution_token, command.now_ms, recheck])?;
        require(
            changed_rows == 1,
            "attempt is stale, not current, still waiting, or out of active time",
        )?;
        changed(
            &tx,
            command.task_id,
            command.now_ms,
            "attempt.resumed",
            "Existing attempt resumed",
        )?;
        tx.commit()?;
        Ok(())
    }
}
