//! Durable scheduler policy, separate from task and attempt lifecycles.
use super::{
    execution::Run,
    progress::{Decision, Phase, Progress, REPAIR_ROUNDS},
    *,
};

const LAUNCH_CLAIM_GRACE_MS: i64 = 30_000;

pub(crate) const ORPHANED: &str =
    "The supervisor stopped unexpectedly; Resume continues this attempt";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionSession {
    pub generation: i64,
    pub mode: String,
    pub state: String,
    pub reason: String,
    pub(crate) observer_enabled: bool,
    pub(crate) intervention_launch_reserved: bool,
}

pub(crate) struct ObserverAssessment<'a> {
    pub(crate) report: &'a str,
    pub(crate) plan: Option<&'a str>,
    pub(crate) revision: i64,
    pub(crate) key: &'a str,
    pub(crate) retry_at_ms: Option<i64>,
}

pub(super) fn start_session(db: &rusqlite::Connection, project: i64, queue: bool) -> Result<()> {
    let mode = if queue { "queue" } else { "one" };
    db.execute(
        "INSERT INTO execution_sessions(project_id,mode,state,reason,updated_at_ms,observer_enabled)
         VALUES (?1,?2,'running','Run requested',?3,?2='queue')
         ON CONFLICT(project_id) DO UPDATE SET generation=generation+1,mode=excluded.mode,
         state='running',reason='Run requested',updated_at_ms=excluded.updated_at_ms,
         observer_enabled=excluded.observer_enabled,observer_key=NULL,observer_retry_at_ms=NULL,observer_claimed_at_ms=NULL,
         observer_diagnosis_key=NULL,observer_plan=NULL",
        params![project, mode, now_ms()],
    )?;
    Ok(())
}

impl Service {
    pub fn execution_session(&self) -> Result<Option<ExecutionSession>> {
        self.db
            .connection()
            .query_row(
                "SELECT generation,mode,state,reason,
                    mode='queue' AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested')),
                    state='running' AND reason='Intervention resolved; continuing queue' AND updated_at_ms>?2
                 FROM execution_sessions WHERE project_id=?1",
                params![self.project_id, now_ms() - LAUNCH_CLAIM_GRACE_MS],
                |row| {
                    Ok(ExecutionSession {
                        generation: row.get(0)?,
                        mode: row.get(1)?,
                        state: row.get(2)?,
                        reason: row.get(3)?,
                        observer_enabled: row.get(4)?,
                        intervention_launch_reserved: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub(crate) fn observed_projects(db: &Database) -> Result<Vec<(i64, String)>> {
        Ok(db.connection().prepare(
            "SELECT p.id,p.name FROM projects p
             JOIN execution_sessions s ON s.project_id=p.id
             WHERE (s.mode='queue' AND coalesce(s.observer_enabled,s.state IN ('running','waiting','resume_requested')))
                OR EXISTS (SELECT 1 FROM pending_controls c WHERE c.project_id=p.id AND c.state='requested')
                OR EXISTS (SELECT 1 FROM attempts a WHERE a.project_id=p.id AND a.state='running')
             ORDER BY p.id",
        )?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Reserve one launch for this evidence before spawning. A new generation
    /// or a concurrent owner control invalidates the reservation.
    pub(crate) fn claim_observed_launch(
        &self,
        generation: i64,
        task: VersionedTask,
        key: &str,
        delay_ms: Option<i64>,
    ) -> Result<bool> {
        let now = now_ms();
        Ok(self.db.connection().execute(
            "UPDATE execution_sessions SET observer_key=?5,observer_retry_at_ms=?6,observer_claimed_at_ms=?7
             WHERE project_id=?1 AND generation=?2 AND mode='queue'
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
               AND (observer_key IS NOT ?5 OR observer_retry_at_ms<=?7 OR observer_claimed_at_ms<=?8)
               AND NOT (state='running' AND reason='Intervention resolved; continuing queue' AND updated_at_ms>?8)
               AND EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?3 AND row_version=?4)",
            params![self.project_id, generation, task.id, task.version, key, delay_ms.map(|delay| now + delay), now, now - LAUNCH_CLAIM_GRACE_MS],
        )? == 1)
    }

    /// The child checks the claim again while holding the runner and workspace
    /// leases, before any attempt can mutate the repository.
    pub(crate) fn start_observed_launch(&mut self, generation: i64) -> Result<()> {
        require(self.db.connection().execute(
            "UPDATE execution_sessions SET state='running',reason='Instance observer is continuing the queue',updated_at_ms=?3
             WHERE project_id=?1 AND generation=?2 AND observer_claimed_at_ms IS NOT NULL AND mode='queue'
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))",
            params![self.project_id, generation, now_ms()],
        )? == 1, "Queue intent changed before the observer could resume it")
    }

    pub(crate) fn observed_launch_error(&mut self, generation: i64, reason: &str) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET state='waiting',reason=?3,updated_at_ms=?4,observer_claimed_at_ms=NULL
             WHERE project_id=?1 AND generation=?2 AND mode='queue'
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))",
            params![self.project_id, generation, reason, now_ms()],
        )?;
        Ok(())
    }

    /// The process holds the project lease for the whole assessment. Only a
    /// completed decision consumes the evidence key, so a lost process is retryable.
    pub(crate) fn should_assess_observer_evidence(
        &self,
        generation: i64,
        task: VersionedTask,
        key: &str,
    ) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS (
               SELECT 1 FROM execution_sessions WHERE project_id=?1 AND generation=?2
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
               AND observer_diagnosis_key IS NOT ?4
               AND observer_diagnosis_key IS NOT ('unavailable:' || ?4)
               AND (observer_diagnosis_key IS NOT ('deferred:' || ?4) OR observer_retry_at_ms<=?6)
               AND EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?3 AND row_version=?5)
             )",
            params![self.project_id, generation, task.id, key, task.version, now_ms()],
            |r| r.get(0),
        )?)
    }

    /// Record a completed decision, a stable unavailable result, or the next
    /// recheck for a temporary transport failure under the same task and run intent.
    pub(crate) fn record_observer_diagnosis(
        &mut self,
        generation: i64,
        task: VersionedTask,
        assessment: ObserverAssessment<'_>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE execution_sessions
             SET observer_plan=?4,observer_plan_task=?3,observer_plan_revision=?6,
                 observer_diagnosis_key=?7,observer_retry_at_ms=?8
             WHERE project_id=?1 AND generation=?2 AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
             AND (observer_diagnosis_key IS NOT ?7 OR observer_retry_at_ms<=?9)
             AND EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?3 AND row_version=?5)",
            params![self.project_id, generation, task.id, assessment.plan, task.version,
                assessment.revision, assessment.key, assessment.retry_at_ms, now_ms()],
        )? == 1;
        if changed {
            tx.execute(
                "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
                 SELECT project_id,id,latest_attempt_id,?3,'observer.assessed','info',?4
                 FROM current_tasks WHERE project_id=?1 AND id=?2
                   AND (SELECT message FROM events WHERE project_id=?1 AND task_id=?2
                        AND kind='observer.assessed' ORDER BY id DESC LIMIT 1) IS NOT ?4",
                params![self.project_id, task.id, now_ms(), assessment.report],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn observer_plan_key(&self, task: i64, revision: i64) -> Result<Option<String>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT observer_diagnosis_key FROM execution_sessions
             WHERE project_id=?1 AND observer_plan IS NOT NULL
                AND observer_plan_task=?2 AND observer_plan_revision=?3",
                params![self.project_id, task, revision],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub(crate) fn observer_repair_was_tried(
        &self,
        task: i64,
        revision: i64,
        plan: &str,
    ) -> Result<bool> {
        let mut previous = self.db.connection().prepare(
            "SELECT step.report FROM attempt_steps step JOIN attempts a ON a.id=step.attempt_id
             WHERE a.project_id=?1 AND a.task_id=?2 AND a.revision=?3
               AND step.role='remediation' AND step.state='succeeded'
               AND instr(step.report,'Authorized repair plan:')>0
             UNION ALL
             SELECT e.message FROM events e JOIN attempts a ON a.id=e.attempt_id
             WHERE e.project_id=?1 AND e.task_id=?2 AND a.revision=?3
               AND e.kind='observer.assessed' AND e.message LIKE 'Instance observer approves an in-scope recovery:%'",
        )?;
        let same = |prior: &str| {
            prior
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .eq(plan.split_whitespace().map(str::to_ascii_lowercase))
        };
        for report in previous.query_map(params![self.project_id, task, revision], |row| {
            row.get::<_, String>(0)
        })? {
            let report = report?;
            let prior = report
                .split_once("Authorized repair plan:\n")
                .or_else(|| report.split_once('\n'));
            if prior.is_some_and(|(_, text)| same(text)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn observer_repair_round(&self, attempt: i64) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT coalesce((SELECT p.repair_round FROM attempt_progress p
               JOIN attempts a ON a.id=p.attempt_id WHERE a.project_id=?1 AND p.attempt_id=?2),0)",
            params![self.project_id, attempt],
            |r| r.get(0),
        )?)
    }

    /// Adopt the plan in the ordinary Fix phase and acknowledge the scheduler
    /// message in the same transaction as the phase transition.
    pub(crate) fn install_observer_plan(&mut self, run: &Run) -> Result<()> {
        let plan = self
            .db
            .connection()
            .query_row(
                "SELECT generation,observer_plan FROM execution_sessions
             WHERE project_id=?1 AND observer_plan IS NOT NULL AND observer_plan_task=?2
               AND observer_plan_revision=?3
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))",
                params![self.project_id, run.task, run.revision],
                |r| {
                    Ok(ObserverPlan {
                        generation: r.get(0)?,
                        text: r.get(1)?,
                    })
                },
            )
            .optional()?;
        let Some(plan) = plan else {
            return Ok(());
        };
        let mut progress = match self.progress(run)? {
            Some(existing) => existing,
            None => self.prior_progress(run)?.unwrap_or(Progress {
                round: 0,
                phase: Phase::Fix,
                context: String::new(),
                evidence: String::new(),
                verified_tree: String::new(),
                verified_environment: String::new(),
                why: String::new(),
            }),
        };
        require(
            progress.round < REPAIR_ROUNDS,
            "Observer cannot extend the repair-round limit",
        )?;
        progress.round += 1;
        progress.phase = Phase::Fix;
        progress.why = plan.text.lines().next().unwrap_or_default().to_owned();
        progress.context.push_str(&format!("\n{}", plan.text));
        self.save_decision(run, &progress, &plan)
    }

    pub(crate) fn disable_observer(&mut self) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET observer_enabled=0 WHERE project_id=?1",
            [self.project_id],
        )?;
        Ok(())
    }

    pub(crate) fn instance_needs_observer(&self) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS (
                SELECT 1 FROM execution_sessions s WHERE s.mode='queue'
                 AND coalesce(s.observer_enabled,s.state IN ('running','waiting','resume_requested'))
                UNION ALL
                SELECT 1 FROM pending_controls WHERE state='requested'
            )",
            [],
            |r| r.get(0),
        )?)
    }

    /// Explicit Run begins a new execution session. The caller must already own the
    /// workspace lease, so another window cannot replace a live supervisor's policy.
    pub fn start_execution_session(&mut self, queue: bool) -> Result<()> {
        start_session(self.db.connection(), self.project_id, queue)
    }

    /// Claim an intervention marker exactly once. A paused session must receive
    /// an explicit Run, including after a late CLI answer.
    pub fn resume_execution_session(&mut self) -> Result<bool> {
        let now = now_ms();
        Ok(self.db.connection().execute(
            "UPDATE execution_sessions SET state='running',reason='Intervention resolved; continuing queue',
                updated_at_ms=?2,observer_claimed_at_ms=NULL
             WHERE project_id=?1 AND mode='queue' AND state='resume_requested'
                AND (observer_claimed_at_ms IS NULL OR observer_claimed_at_ms<=?3)",
            params![self.project_id, now, now - LAUNCH_CLAIM_GRACE_MS],
        )? == 1)
    }

    /// Record the intervention before inspecting the supervisor lease. Either
    /// the exiting supervisor sees this marker, or the caller sees its released
    /// lease and claims the continuation itself.
    pub fn request_execution_continuation(&mut self) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET state='resume_requested',reason='Intervention resolved; waiting for supervisor handoff',updated_at_ms=?2
             WHERE project_id=?1 AND mode='queue' AND state IN ('running','waiting')
               AND reason!='Intervention resolved; continuing queue'
               AND EXISTS (SELECT 1 FROM current_tasks current
                   WHERE current.project_id=?1 AND current.kind IN ('ai','docs')
                     AND current.revision_lifecycle='ready'
                     AND current.status IN ('ready','failed','waiting','paused')
                     AND NOT EXISTS (SELECT 1 FROM questions question
                         WHERE question.attempt_id=current.latest_attempt_id
                           AND question.state='open'))",
            params![self.project_id, now_ms()],
        )?;
        Ok(())
    }

    /// The lease owner has taken responsibility for the next attempt. Clear a
    /// handoff marker it consumed itself, or the reservation used to launch it.
    pub fn supervisor_continuing_queue(&mut self) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET state='running',reason='Queue supervisor active',updated_at_ms=?2,
                 observer_claimed_at_ms=NULL
             WHERE project_id=?1 AND mode='queue'
               AND (state='resume_requested' OR (state='running' AND
                  (reason='Intervention resolved; continuing queue' OR observer_claimed_at_ms IS NOT NULL)))",
            params![self.project_id, now_ms()],
        )?;
        Ok(())
    }

    /// Retain a continuation error without replacing Pause or another Run.
    /// A handoff request stays claimable if its old supervisor is still alive.
    pub fn continuation_error(&mut self, reason: &str) -> Result<()> {
        require(!reason.trim().is_empty(), "Continuation error is required")?;
        self.db.connection().execute(
            "UPDATE execution_sessions SET reason=?2,updated_at_ms=?3
             WHERE project_id=?1 AND mode='queue'
               AND (state IN ('waiting','resume_requested')
                    OR (state='running' AND reason='Intervention resolved; continuing queue'))",
            params![self.project_id, reason, now_ms()],
        )?;
        Ok(())
    }

    /// A final Human acknowledgment or resolution can empty the queue without
    /// starting another supervisor. Do not overwrite Pause or newly added work.
    pub fn complete_execution_session_if_empty(&mut self) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET state='completed',reason='Queue complete',updated_at_ms=?2,observer_enabled=0
             WHERE project_id=?1 AND mode='queue'
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
               AND NOT EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1)",
            params![self.project_id, now_ms()],
        )?;
        Ok(())
    }

    /// Answering a Run one question never authorizes another automatic run.
    pub fn single_intervention_resolved(&mut self) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions
             SET state=CASE WHEN EXISTS(SELECT 1 FROM current_tasks WHERE project_id=?1)
                            THEN 'stopped' ELSE 'completed' END,
                 reason=CASE WHEN EXISTS(SELECT 1 FROM current_tasks WHERE project_id=?1)
                             THEN 'Intervention resolved; Run one awaits explicit Run or Resume'
                             ELSE 'Queue complete' END,
                 updated_at_ms=?2
             WHERE project_id=?1 AND mode='one'
               AND (state IN ('waiting','stopped')
                    OR (state='running' AND EXISTS (
                        SELECT 1 FROM current_tasks current
                        JOIN questions question ON question.attempt_id=current.latest_attempt_id
                        WHERE current.project_id=?1 AND current.status='waiting'
                          AND question.state='answered'))) ",
            params![self.project_id, now_ms()],
        )?;
        Ok(())
    }

    /// A failed launch may only return its own reservation to waiting. A
    /// concurrent explicit Run can replace it while the child starts.
    pub fn continuation_launch_failed(&mut self, reason: &str) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET state='waiting',reason=?2,updated_at_ms=?3
             WHERE project_id=?1 AND mode='queue' AND state='running'
               AND reason='Intervention resolved; continuing queue'",
            params![self.project_id, reason, now_ms()],
        )?;
        Ok(())
    }

    pub fn execution_state(&mut self, state: &str, reason: &str) -> Result<()> {
        require(
            matches!(
                state,
                "running" | "waiting" | "paused" | "stopped" | "completed"
            ),
            "Invalid execution state",
        )?;
        require(!reason.trim().is_empty(), "Execution reason is required")?;
        self.db.connection().execute(
            "UPDATE execution_sessions SET state=?2,reason=?3,updated_at_ms=?4
             WHERE project_id=?1 AND (state!='paused' OR ?2='paused')",
            params![self.project_id, state, reason, now_ms()],
        )?;
        Ok(())
    }

    /// Finish while the workspace lease is held. The intervention marker and
    /// final state serialize in one SQLite write transaction.
    /// The supervisor finished a requested pause: the session reason stops promising it.
    pub fn pause_settled(&mut self) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET reason=CASE reason
               WHEN 'Pause requested; stopping worker' THEN 'Paused; worker stopped, Resume continues the same attempt'
               ELSE 'Paused; no later task started' END,
             updated_at_ms=?2
             WHERE project_id=?1 AND state='paused' AND reason LIKE 'Pause requested;%'",
            params![self.project_id, now_ms()],
        )?;
        Ok(())
    }
    pub fn settle_execution_session(&mut self, state: &str, reason: &str) -> Result<bool> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before: Option<(String, String)> = tx
            .query_row(
                "SELECT state,reason FROM execution_sessions WHERE project_id=?1",
                [self.project_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let requested = before
            .as_ref()
            .is_some_and(|(state, _)| state == "resume_requested");
        let intervention_stopped = before.as_ref().is_some_and(|(state, reason)| {
            state == "stopped"
                && reason == "Intervention resolved; Run one awaits explicit Run or Resume"
        });
        if !matches!(
            before.as_ref().map(|(state, _)| state.as_str()),
            Some("paused" | "resume_requested" | "completed")
        ) && !intervention_stopped
        {
            tx.execute("UPDATE execution_sessions SET state=?2,reason=?3,updated_at_ms=?4,observer_claimed_at_ms=NULL,
                observer_enabled=CASE WHEN ?2='completed' THEN 0 ELSE observer_enabled END WHERE project_id=?1", params![self.project_id,state,reason,now_ms()])?;
        }
        tx.commit()?;
        Ok(requested)
    }
}

struct ObserverPlan {
    generation: i64,
    text: String,
}

impl Decision for ObserverPlan {
    fn record(&self, tx: &Transaction<'_>, run: &Run) -> Result<()> {
        require(
            tx.execute(
                "UPDATE execution_sessions SET observer_plan=NULL
             WHERE project_id=(SELECT project_id FROM attempts WHERE id=?1)
               AND generation=?2 AND observer_plan_task=?3 AND observer_plan_revision=?4
               AND observer_plan=?5
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))",
                params![
                    run.attempt,
                    self.generation,
                    run.task,
                    run.revision,
                    self.text
                ],
            )? == 1,
            "Observer repair changed before it entered the workflow",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observer_reclaims_launch_lost_before_a_task_was_adopted() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let project = scratch.path().join("project");
        std::fs::create_dir(&project)?;
        let mut service = Service::open(
            Database::open_in(&scratch.path().join("state"))?,
            &project,
            None,
        )?;
        service.create(
            &[Definition {
                title: "Unadopted launch".into(),
                goal: "A lost launcher must leave a recoverable reservation".into(),
                kind: Kind::Ai,
                category: None,
                lenses: None,
                criteria: vec!["Keep the authorized queue intent".into()],
                models: Default::default(),
                attempt_limit: Some(1),
                timeout_ms: None,
                stage_timeout_ms: None,
            }],
            None,
            true,
        )?;
        let task = service.current_task()?.expect("current task");
        let target = VersionedTask {
            id: task.id,
            version: task.version,
        };
        service.start_execution_session(true)?;
        let generation = service
            .execution_session()?
            .expect("queue intent")
            .generation;
        let key = "unchanged-ready-task";
        assert!(service.claim_observed_launch(generation, target, key, None)?);
        service.start_observed_launch(generation)?;
        assert!(!service.claim_observed_launch(generation, target, key, None)?);
        // Simulate the runner going away before begin_run, then the lease's grace elapsed.
        service.db.connection().execute(
            "UPDATE execution_sessions SET observer_claimed_at_ms=0 WHERE project_id=?1",
            [service.project_id],
        )?;
        assert!(service.claim_observed_launch(generation, target, key, None)?);
        service.start_observed_launch(generation)?;
        service.settle_execution_session("waiting", "Deterministic blocker recorded")?;
        assert!(!service.claim_observed_launch(generation, target, key, None)?);

        service.request_execution_continuation()?;
        assert!(service.resume_execution_session()?);
        let new_key = "newly-resolved-intervention";
        assert!(!service.claim_observed_launch(generation, target, new_key, None)?);
        service.db.connection().execute(
            "UPDATE execution_sessions SET updated_at_ms=0 WHERE project_id=?1",
            [service.project_id],
        )?;
        assert!(service.claim_observed_launch(generation, target, new_key, None)?);

        service.start_execution_session(true)?;
        let generation = service
            .execution_session()?
            .expect("queue intent")
            .generation;
        service.request_execution_continuation()?;
        assert!(service.claim_observed_launch(generation, target, new_key, None)?);
        assert!(!service.resume_execution_session()?);
        service.db.connection().execute(
            "UPDATE execution_sessions SET observer_claimed_at_ms=0 WHERE project_id=?1",
            [service.project_id],
        )?;
        assert!(service.resume_execution_session()?);
        Ok(())
    }
}
