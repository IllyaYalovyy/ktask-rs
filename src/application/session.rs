//! Durable scheduler policy, separate from task and attempt lifecycles.
use super::{
    execution::{Run, SUPERVISOR_CUSTODY_EVENTS},
    progress::{Decision, Phase, Progress},
    queue_review::REVIEW_DUE,
    *,
};
use sha2::{Digest, Sha256};

const LAUNCH_CLAIM_GRACE_MS: i64 = 30_000;

pub(crate) const ORPHANED: &str =
    "The supervisor stopped unexpectedly; Resume continues this attempt";
pub(crate) const STOPPED_DURING_STARTUP: &str = "Stopped during startup; no attempt started";
/// An attempt that waited on the owner before questions became discussion messages.
pub(crate) const RETIRED_WAIT: &str =
    "The owner wait moved to the task discussion; Resume continues this attempt";

pub(crate) struct ObservedProject {
    pub id: i64,
    pub name: String,
    pub queue: bool,
    pub knowledge_due: bool,
    pub review_due: bool,
}

/// The observer passes its reservation to the child across exec. A stale child
/// or startup error may act only on the exact reservation it received.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ObservedLaunch {
    generation: i64,
    pub(crate) task: i64,
    pub(crate) version: i64,
    key: String,
    claimed_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionSession {
    pub generation: i64,
    pub state: String,
    pub reason: String,
    pub(crate) stopped_after_task: Option<i64>,
    completion_continuation_task: Option<i64>,
    pub(crate) observer_enabled: bool,
    pub(crate) intervention_launch_reserved: bool,
    event_cursor: i64,
}

impl ExecutionSession {
    pub(crate) fn pause_pending(&self) -> bool {
        self.state == "paused" && self.reason.starts_with("Pause requested;")
    }

    pub(crate) fn completion_stop_applied(&self) -> bool {
        self.stopped_after_task.is_some() && self.completion_continuation_task.is_none()
    }
}

pub(crate) enum ObservedQueueStart {
    Reserved,
    Admitted,
}

pub(crate) struct ObserverAssessment<'a> {
    pub(crate) report: &'a str,
    pub(crate) plan: Option<(&'a str, &'a str)>,
    pub(crate) repair_before_workflow: Option<bool>,
    pub(crate) revision: i64,
    pub(crate) key: &'a str,
    pub(crate) retry_at_ms: Option<i64>,
}

pub(super) fn start_session(db: &rusqlite::Connection, project: i64) -> Result<()> {
    // An approved plan can survive a failed launch. Explicit Pause and Stop
    // revoke the plan in the same transaction that withdraws run intent.
    db.execute(
        "WITH retained_plan AS MATERIALIZED (
             SELECT s.observer_diagnosis_key,s.observer_plan,s.observer_repair_key,
                    s.observer_repair_before_workflow,s.observer_plan_task,s.observer_plan_revision
             FROM execution_sessions s
             JOIN current_tasks t ON t.project_id=s.project_id AND t.id=s.observer_plan_task
                 AND t.revision=s.observer_plan_revision AND t.attempt_revision=t.revision
             JOIN attempts a ON a.id=t.latest_attempt_id
             WHERE s.project_id=?1 AND s.observer_plan IS NOT NULL AND s.observer_diagnosis_key IS NOT NULL
               AND s.state<>'completed'
               AND t.revision_lifecycle='ready' AND t.status IN ('failed','paused','waiting')
               AND (a.observer_handoff IS NULL OR a.observer_handoff IN ('reconsider','reconsider_before_workflow')
                   OR (a.state='paused' AND a.report=?3))
               AND NOT EXISTS(SELECT 1 FROM recovery_repairs r WHERE r.task_id=t.id
                   AND r.revision=t.revision AND r.repair_key=s.observer_repair_key)
         )
         INSERT INTO execution_sessions(project_id,state,reason,updated_at_ms,observer_enabled,
             observer_diagnosis_key,observer_plan,observer_repair_key,observer_repair_before_workflow,
             observer_plan_task,observer_plan_revision)
         SELECT ?1,'running','Run requested',?2,1,
             p.observer_diagnosis_key,p.observer_plan,p.observer_repair_key,p.observer_repair_before_workflow,
             p.observer_plan_task,p.observer_plan_revision
         FROM (SELECT 1) LEFT JOIN retained_plan p ON true WHERE true
         ON CONFLICT(project_id) DO UPDATE SET generation=generation+1,
         state='running',reason='Run requested',updated_at_ms=excluded.updated_at_ms,
         stopped_after_task=NULL,completion_continuation_task=NULL,
         observer_enabled=excluded.observer_enabled,observer_key=NULL,observer_retry_at_ms=NULL,observer_claimed_at_ms=NULL,
         observer_diagnosis_key=excluded.observer_diagnosis_key,observer_plan=excluded.observer_plan,
         observer_repair_key=excluded.observer_repair_key,observer_repair_before_workflow=excluded.observer_repair_before_workflow,
         observer_plan_task=excluded.observer_plan_task,observer_plan_revision=excluded.observer_plan_revision",
        params![project, now_ms(), ORPHANED],
    )?;
    Ok(())
}

/// An owner's control withdraws authority for the observer and any pending plan.
pub(super) fn revoke_observer(
    db: &rusqlite::Connection,
    project: i64,
    task: Option<i64>,
) -> Result<()> {
    db.execute(
        "UPDATE execution_sessions SET observer_enabled=0,observer_key=NULL,observer_retry_at_ms=NULL,
             observer_claimed_at_ms=NULL,observer_diagnosis_key=NULL,observer_plan=NULL,
             observer_repair_key=NULL,observer_repair_before_workflow=NULL,
             observer_plan_task=NULL,observer_plan_revision=NULL
         WHERE project_id=?1 AND (?2 IS NULL OR
             EXISTS(SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?2))",
        params![project, task],
    )?;
    Ok(())
}

/// Record the marker and pin any continuation to the already admitted task.
/// Called before the completing task leaves the queue, in the same transaction.
pub(super) fn stop_after_completion(
    tx: &Transaction<'_>,
    project: i64,
    task: i64,
    now: i64,
) -> Result<()> {
    let consumed = tx.execute(
        "UPDATE tasks SET stop_after_completion=0 WHERE id=?1 AND project_id=?2 AND stop_after_completion=1",
        params![task, project],
    )?;
    if consumed == 1 {
        tx.execute(
            "UPDATE execution_sessions
             SET completion_continuation_task=CASE WHEN stopped_after_task IS NULL
                 AND (state IN ('running','waiting','resume_requested') OR observer_enabled=1)
                 THEN (SELECT id FROM current_tasks WHERE project_id=?1 AND id<>?2
                       AND status IN ('running','waiting','failed','paused'))
                 ELSE completion_continuation_task END,
                 stopped_after_task=?2, updated_at_ms=?3
             WHERE project_id=?1",
            params![project, task, now],
        )?;
    }
    settle_completion_stop(tx, project, Some(task), consumed == 1, now)
}

/// Once the allowed task leaves current, retire the stop at the admission boundary.
/// A pending Pause keeps its receipt until the runner and workspace leases are released.
/// A settled Pause keeps its reason while a different current attempt can resume.
fn settle_completion_stop(
    tx: &Transaction<'_>,
    project: i64,
    closing: Option<i64>,
    newly_marked: bool,
    now: i64,
) -> Result<()> {
    let changed = tx.execute(
        "UPDATE execution_sessions AS session
         SET reason=CASE WHEN pause.keep THEN session.reason
                    ELSE printf('Stopped after task #%d completed', session.stopped_after_task) END,
             state=CASE WHEN pause.keep THEN session.state ELSE 'stopped' END,
             completion_continuation_task=NULL, updated_at_ms=?4
         FROM (
             SELECT current.id AS current_task,
                    s.state='paused' AND (s.reason LIKE 'Pause requested;%' OR
                       (current.id IS NOT ?2 AND current.status IN ('paused','waiting'))) AS keep
             FROM execution_sessions s LEFT JOIN current_tasks current ON current.project_id=s.project_id
             WHERE s.project_id=?1
         ) AS pause
         WHERE project_id=?1 AND stopped_after_task IS NOT NULL
           AND (completion_continuation_task IS NOT NULL OR ?3
                OR (session.state='paused' AND pause.current_task=?2))
           AND NOT EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1
                           AND id=completion_continuation_task AND id IS NOT ?2)",
        params![project, closing, newly_marked, now],
    )?;
    if changed == 1 {
        revoke_observer(tx, project, None)?;
    }
    Ok(())
}

pub(crate) fn recovery_blocker(report: &str) -> String {
    let diagnostic = super::stop::check_failure_identity(report.trim());
    format!("{:x}", Sha256::digest(diagnostic))
}

pub(crate) fn recovery_repair_key(tree: &str, blocker: &str, plan: &str) -> String {
    let words: Vec<_> = plan
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    let identity = serde_json::json!([tree, blocker, words]);
    format!("{:x}", Sha256::digest(identity.to_string()))
}

pub(super) fn read_session(
    db: &rusqlite::Connection,
    project: i64,
) -> Result<Option<ExecutionSession>> {
    Ok(db.query_row(
        "SELECT generation,state,reason,
            coalesce(observer_enabled,state IN ('running','waiting','resume_requested')),
            state='running' AND reason='Intervention resolved; continuing queue' AND updated_at_ms>?2,
            (SELECT coalesce(max(id),0) FROM events WHERE project_id=s.project_id), stopped_after_task,
            completion_continuation_task
         FROM execution_sessions s WHERE project_id=?1",
        params![project, now_ms() - LAUNCH_CLAIM_GRACE_MS],
        |row| {
            Ok(ExecutionSession {
                generation: row.get(0)?,
                state: row.get(1)?,
                reason: row.get(2)?,
                observer_enabled: row.get(3)?,
                intervention_launch_reserved: row.get(4)?,
                event_cursor: row.get(5)?,
                stopped_after_task: row.get(6)?,
                completion_continuation_task: row.get(7)?,
            })
        },
    ).optional()?)
}

impl Service {
    pub fn execution_session(&self) -> Result<Option<ExecutionSession>> {
        read_session(self.db.connection(), self.project_id)
    }

    /// A task may leave current without completing (for example, by being superseded).
    /// Recheck the boundary before a supervisor, intervention, or observer can move on.
    pub(crate) fn session_before_admission(&mut self) -> Result<Option<ExecutionSession>> {
        let session = self.execution_session()?;
        let Some(task) = session
            .as_ref()
            .and_then(|s| s.completion_continuation_task)
        else {
            return Ok(session);
        };
        if self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?2)",
            params![self.project_id, task],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(session);
        }
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        settle_completion_stop(&tx, self.project_id, None, false, now_ms())?;
        tx.commit()?;
        self.execution_session()
    }

    /// A queue already shown by the terminal can own a competing launch. Only the
    /// supervisor's normal readiness receipt proves work was admitted.
    pub(crate) fn observed_queue_start(
        &self,
        previous: &ExecutionSession,
    ) -> Result<Option<ObservedQueueStart>> {
        if !previous.observer_enabled {
            return Ok(None);
        }
        let status: Option<(bool, bool)> = self.db.connection().query_row(
            "SELECT observer_claimed_at_ms IS NOT NULL AND
                      (observer_claimed_at_ms>?4 OR (state='running' AND reason='Instance observer is continuing the queue')), EXISTS (
                SELECT 1 FROM events WHERE project_id=s.project_id AND id>?3 AND kind='launch' AND level='info'
             ) FROM execution_sessions s
             WHERE project_id=?1 AND generation=?2 AND observer_key IS NOT NULL
               AND state<>'paused' AND (state='completed' OR
                   coalesce(observer_enabled,state IN ('running','waiting','resume_requested')))",
            params![self.project_id, previous.generation, previous.event_cursor, now_ms() - LAUNCH_CLAIM_GRACE_MS],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        Ok(match status {
            Some((_, true)) => Some(ObservedQueueStart::Admitted),
            Some((true, false)) => Some(ObservedQueueStart::Reserved),
            _ => None,
        })
    }

    pub(crate) fn observed_projects(db: &Database) -> Result<Vec<ObservedProject>> {
        Ok(db.connection().prepare(&format!(
            "WITH work AS (
               SELECT p.id,p.name,
                 (s.project_id IS NOT NULL AND (
                    coalesce(s.observer_enabled,s.state IN ('running','waiting','resume_requested'))
                    OR (s.state='paused' AND s.reason LIKE 'Pause requested;%')
                    OR EXISTS (SELECT 1 FROM pending_controls c WHERE c.project_id=p.id AND c.state='requested')
                    OR EXISTS (SELECT 1 FROM attempts a WHERE a.project_id=p.id AND a.state='running')
                 )) AS queue,
                 (coalesce(k.interval_ms,0)>0) AS scheduled,
                 coalesce(k.due_at_ms<=?1,0) AS due,
                 EXISTS (SELECT 1 FROM queue_tasks t WHERE t.project_id=p.id AND {REVIEW_DUE}) AS review
               FROM projects p LEFT JOIN execution_sessions s ON s.project_id=p.id
               LEFT JOIN knowledge_catalogs k ON k.project_id=p.id
             )
             SELECT id,name,queue,scheduled AND due,review FROM work
             WHERE queue OR scheduled OR review ORDER BY id"
        ))?.query_map([now_ms()], |r| Ok(ObservedProject {
            id:r.get(0)?, name:r.get(1)?, queue:r.get(2)?, knowledge_due:r.get(3)?,
            review_due:r.get(4)?,
        }))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Reserve one launch for this evidence before spawning. A new generation
    /// or a concurrent owner control invalidates the reservation.
    pub(crate) fn claim_observed_launch(
        &self,
        generation: i64,
        task: VersionedTask,
        key: &str,
        delay_ms: Option<i64>,
        settled_startup_blocker: Option<&str>,
    ) -> Result<Option<ObservedLaunch>> {
        let now = now_ms();
        let claimed = self.db.connection().execute(
            "UPDATE execution_sessions SET observer_key=?5,observer_retry_at_ms=?6,observer_claimed_at_ms=?7
             WHERE project_id=?1 AND generation=?2
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
               AND (stopped_after_task IS NULL OR completion_continuation_task=?3)
               AND (observer_key IS NOT ?5 OR observer_retry_at_ms<=?7 OR observer_claimed_at_ms<=?8
                    OR (observer_retry_at_ms IS NULL AND observer_claimed_at_ms IS NULL
                        AND state IN ('waiting','stopped') AND reason=?9))
               AND NOT (state='running' AND reason='Intervention resolved; continuing queue' AND updated_at_ms>?8)
               AND EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?3 AND row_version=?4)",
            params![self.project_id, generation, task.id, task.version, key, delay_ms.map(|delay| now + delay), now, now - LAUNCH_CLAIM_GRACE_MS, settled_startup_blocker],
        )? == 1;
        Ok(claimed.then(|| ObservedLaunch {
            generation,
            task: task.id,
            version: task.version,
            key: key.to_owned(),
            claimed_at_ms: now,
        }))
    }

    /// Keep a failed startup probe retryable even when the child settles the session
    /// before its parent can read the failure. Attempt admission clears the claim.
    pub(crate) fn defer_observed_launch(
        &self,
        claim: &ObservedLaunch,
        retry_at: i64,
    ) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET observer_retry_at_ms=?5
             WHERE project_id=?1 AND generation=?2 AND observer_claimed_at_ms=?3 AND observer_key=?4
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))",
            params![
                self.project_id,
                claim.generation,
                claim.claimed_at_ms,
                claim.key,
                retry_at
            ],
        )?;
        Ok(())
    }

    /// The child checks the claim again while holding the runner and workspace
    /// leases, before any attempt can mutate the repository.
    pub(crate) fn start_observed_launch(&mut self, claim: &ObservedLaunch) -> Result<()> {
        require(self.db.connection().execute(
            "UPDATE execution_sessions SET state='running',reason='Instance observer is continuing the queue',updated_at_ms=?3
             WHERE project_id=?1 AND generation=?2 AND observer_claimed_at_ms=?4 AND observer_key=?5
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
               AND (stopped_after_task IS NULL OR completion_continuation_task=?6)
               AND EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?6 AND row_version=?7)",
            params![self.project_id, claim.generation, now_ms(), claim.claimed_at_ms, claim.key, claim.task, claim.version],
        )? == 1, "Queue intent changed before the observer could resume it")
    }

    pub(crate) fn observed_launch_error(
        &mut self,
        claim: &ObservedLaunch,
        reason: &str,
        recheck_at: Option<i64>,
    ) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET state='waiting',reason=?3,updated_at_ms=?4,observer_claimed_at_ms=NULL,
             observer_retry_at_ms=coalesce(?9,observer_retry_at_ms)
             WHERE project_id=?1 AND generation=?2
               AND observer_claimed_at_ms=?5 AND observer_key=?6
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
               AND (stopped_after_task IS NULL OR completion_continuation_task=?7)
               AND EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?7 AND row_version=?8)",
            params![self.project_id, claim.generation, reason, now_ms(), claim.claimed_at_ms, claim.key, claim.task, claim.version,recheck_at],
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
               AND (stopped_after_task IS NULL OR completion_continuation_task=?3)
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
        let (plan, repair_key) = assessment.plan.unzip();
        let before_workflow = plan.and(assessment.repair_before_workflow);
        let changed = tx.execute(
            "UPDATE execution_sessions
             SET observer_plan=?4,observer_plan_task=?3,observer_plan_revision=?6,
                 observer_diagnosis_key=?7,observer_retry_at_ms=?8,observer_repair_key=?10,
                 observer_repair_before_workflow=?11
             WHERE project_id=?1 AND generation=?2
             AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
             AND (stopped_after_task IS NULL OR completion_continuation_task=?3)
             AND (observer_diagnosis_key IS NOT ?7 OR observer_retry_at_ms<=?9)
             AND EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?3 AND row_version=?5)",
            params![self.project_id, generation, task.id, plan, task.version,
                assessment.revision, assessment.key, assessment.retry_at_ms, now_ms(), repair_key, before_workflow],
        )? == 1;
        if changed {
            let kind = if plan.is_some() {
                "observer.repair_approved"
            } else {
                "observer.assessed"
            };
            tx.execute(
                "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
                 SELECT project_id,id,latest_attempt_id,?3,?5,'info',?4
                 FROM current_tasks WHERE project_id=?1 AND id=?2
                   AND (SELECT message FROM events WHERE project_id=?1 AND task_id=?2
                        AND kind=?5 ORDER BY id DESC LIMIT 1) IS NOT ?4",
                params![self.project_id, task.id, now_ms(), assessment.report, kind],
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
                AND observer_plan_task=?2 AND observer_plan_revision=?3
                AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))",
                params![self.project_id, task, revision],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub(crate) fn recovery_repair_was_authorized(
        &self,
        task: i64,
        revision: i64,
        key: &str,
    ) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_repairs r JOIN tasks t ON t.id=r.task_id
             WHERE t.project_id=?1 AND r.task_id=?2 AND r.revision=?3 AND r.repair_key=?4)",
            params![self.project_id, task, revision, key],
            |row| row.get(0),
        )?)
    }

    /// Earlier observer approvals contain only a plan report. The observer also compares
    /// the ordinary workflow's authorized plans before commissioning a second opinion fix.
    pub(crate) fn recorded_repair_plan(
        &self,
        task: i64,
        revision: i64,
        plan: &str,
        include_workflow: bool,
    ) -> Result<bool> {
        let mut previous = self.db.connection().prepare(
            "SELECT step.report FROM attempt_steps step JOIN attempts a ON a.id=step.attempt_id
             WHERE ?4 AND a.project_id=?1 AND a.task_id=?2 AND a.revision=?3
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
        for report in previous.query_map(
            params![self.project_id, task, revision, include_workflow],
            |row| row.get::<_, String>(0),
        )? {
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

    /// Acknowledge the scheduler and reserve one worker round atomically. When
    /// the delivery gate is blocked, the worker must repair it before the workflow opens.
    pub(crate) fn install_observer_plan(
        &mut self,
        run: &Run,
        resume_progress: impl FnOnce(&mut Service) -> Result<Progress>,
    ) -> Result<()> {
        let plan = self
            .db
            .connection()
            .query_row(
                "SELECT generation,observer_plan,observer_repair_key,
                    coalesce(observer_repair_before_workflow,
                        NOT EXISTS(SELECT 1 FROM attempt_delivery WHERE attempt_id=?4 AND stage<>'preparing'))
             FROM execution_sessions
             WHERE project_id=?1 AND observer_plan IS NOT NULL AND observer_plan_task=?2
               AND observer_plan_revision=?3
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))",
                params![self.project_id, run.task, run.revision, run.attempt],
                |r| {
                    Ok(ObserverPlan {
                        generation: r.get(0)?,
                        text: r.get(1)?,
                        key: r.get(2)?,
                        before_workflow: r.get(3)?,
                    })
                },
            )
            .optional()?;
        let Some(plan) = plan else {
            return Ok(());
        };
        let mut progress = resume_progress(self)?;
        progress.reserve_repair(&plan.text)?;
        if !plan.before_workflow {
            progress.phase = Phase::Fix;
        }
        progress.context.push_str(&format!("\n{}", plan.text));
        self.save_decision(run, &progress, &plan)
    }

    pub(crate) fn disable_observer(&mut self) -> Result<()> {
        revoke_observer(self.db.connection(), self.project_id, None)
    }

    pub(crate) fn instance_needs_observer(&self) -> Result<bool> {
        Ok(self.db.connection().query_row(
            &format!("SELECT EXISTS (
                SELECT 1 FROM execution_sessions s
                WHERE coalesce(s.observer_enabled,s.state IN ('running','waiting','resume_requested'))
                   OR (s.state='paused' AND s.reason LIKE 'Pause requested;%')
                UNION ALL
                SELECT 1 FROM pending_controls WHERE state='requested'
                UNION ALL
                SELECT 1 FROM knowledge_catalogs WHERE interval_ms>0
                UNION ALL
                SELECT 1 FROM queue_tasks t WHERE {REVIEW_DUE}
            )"),
            [],
            |r| r.get(0),
        )?)
    }

    /// Explicit Run begins a new execution session. The caller must already own the
    /// workspace lease, so another window cannot replace a live supervisor's policy.
    pub fn start_execution_session(&mut self) -> Result<()> {
        start_session(self.db.connection(), self.project_id)
    }

    /// Claim an intervention marker exactly once. A paused session must receive
    /// an explicit Run, including after a late CLI answer.
    pub fn resume_execution_session(&mut self) -> Result<bool> {
        let now = now_ms();
        Ok(self.db.connection().execute(
            "UPDATE execution_sessions SET state='running',reason='Intervention resolved; continuing queue',
                updated_at_ms=?2,observer_claimed_at_ms=NULL
             WHERE project_id=?1 AND state='resume_requested'
                AND (stopped_after_task IS NULL OR EXISTS (
                    SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=completion_continuation_task))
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
             WHERE project_id=?1 AND state IN ('running','waiting')
               AND reason!='Intervention resolved; continuing queue'
               AND EXISTS (SELECT 1 FROM current_tasks current
                   WHERE current.project_id=?1 AND current.kind IN ('ai','docs')
                     AND (stopped_after_task IS NULL OR completion_continuation_task=current.id)
                     AND current.revision_lifecycle='ready'
                     AND current.status IN ('ready','failed','waiting','paused'))",
            params![self.project_id, now_ms()],
        )?;
        Ok(())
    }

    /// The lease owner has taken responsibility for the next attempt. Clear a
    /// handoff marker it consumed itself, or the reservation used to launch it.
    pub fn supervisor_continuing_queue(&mut self) -> Result<()> {
        self.supervisor_continuing_queue_with_launch(None)
    }

    /// Publish readiness and release the reservation together, so a terminal
    /// following the same intent always sees the reservation or the receipt.
    pub(crate) fn supervisor_continuing_queue_with_launch(
        &mut self,
        task: Option<i64>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE execution_sessions SET state='running',reason='Queue supervisor active',updated_at_ms=?2,
                 observer_claimed_at_ms=NULL
             WHERE project_id=?1
               AND (state='resume_requested' OR (state='running' AND
                  (reason='Intervention resolved; continuing queue' OR observer_claimed_at_ms IS NOT NULL)))",
            params![self.project_id, now_ms()],
        )?;
        if let Some(task) = task {
            super::queries::record_launch_result(&tx, self.project_id, task, "")?;
        }
        tx.commit().map_err(Into::into)
    }

    /// Retain a continuation error without replacing Pause or another Run.
    /// A handoff request stays claimable if its old supervisor is still alive.
    pub fn continuation_error(&mut self, reason: &str) -> Result<()> {
        require(!reason.trim().is_empty(), "Continuation error is required")?;
        self.db.connection().execute(
            "UPDATE execution_sessions SET reason=?2,updated_at_ms=?3
             WHERE project_id=?1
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
             WHERE project_id=?1
               AND stopped_after_task IS NULL
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))
               AND NOT EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1)",
            params![self.project_id, now_ms()],
        )?;
        Ok(())
    }

    /// A failed launch may only return its own reservation to waiting. A
    /// concurrent explicit Run can replace it while the child starts.
    pub fn continuation_launch_failed(&mut self, reason: &str) -> Result<()> {
        self.db.connection().execute(
            "UPDATE execution_sessions SET state='waiting',reason=?2,updated_at_ms=?3
             WHERE project_id=?1 AND state='running'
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
             WHERE project_id=?1 AND (stopped_after_task IS NULL OR completion_continuation_task IS NOT NULL)
               AND (state!='paused' OR ?2='paused')",
            params![self.project_id, state, reason, now_ms()],
        )?;
        Ok(())
    }

    /// With no checkout to inspect, rely on recorded proof the workspace had no live worker.
    pub(crate) fn pause_settled(
        &mut self,
        generation: i64,
        missing_checkout: bool,
    ) -> Result<bool> {
        Ok(self.db.connection().execute(
            &format!("UPDATE execution_sessions SET reason=CASE reason
               WHEN 'Pause requested; stopping worker' THEN 'Paused; worker stopped, Resume continues the same attempt'
               ELSE 'Paused; no later task started' END,
             updated_at_ms=?2
             WHERE project_id=?1 AND generation=?3 AND state='paused' AND reason LIKE 'Pause requested;%'
               AND NOT EXISTS(SELECT 1 FROM attempts WHERE project_id=?1 AND state='running')
               AND (NOT ?4 OR (reason='Pause requested; no later task will start'
                   AND NOT EXISTS(SELECT 1 FROM attempts WHERE project_id=?1 AND state='waiting'))
                 OR (reason='Pause requested; stopping worker' AND EXISTS (
                     SELECT 1 FROM attempts a WHERE a.project_id=?1 AND a.state IN ('paused','waiting')
                       AND a.id=(SELECT attempt_id FROM events WHERE project_id=?1 AND kind='runner.pause'
                                ORDER BY id DESC LIMIT 1)
                       AND (SELECT kind FROM events WHERE attempt_id=a.id AND kind IN {SUPERVISOR_CUSTODY_EVENTS}
                            ORDER BY id DESC LIMIT 1)='supervisor.released'
                       AND NOT EXISTS(SELECT 1 FROM attempts WHERE project_id=?1 AND state='waiting' AND id<>a.id)
                 )))"),
            params![self.project_id, now_ms(), generation, missing_checkout],
        )? == 1)
    }
    pub fn settle_execution_session(&mut self, state: &str, reason: &str) -> Result<bool> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before: Option<String> = tx
            .query_row(
                "SELECT state FROM execution_sessions WHERE project_id=?1",
                [self.project_id],
                |r| r.get(0),
            )
            .optional()?;
        let requested = before.as_deref() == Some("resume_requested");
        if !matches!(
            before.as_deref(),
            Some("paused" | "resume_requested" | "completed")
        ) {
            tx.execute("UPDATE execution_sessions SET state=?2,reason=?3,updated_at_ms=?4,observer_claimed_at_ms=NULL,
                observer_enabled=CASE WHEN ?2='completed' THEN 0 ELSE observer_enabled END
                WHERE project_id=?1 AND (stopped_after_task IS NULL OR completion_continuation_task IS NOT NULL)", params![self.project_id,state,reason,now_ms()])?;
        }
        tx.commit()?;
        Ok(requested)
    }
}

struct ObserverPlan {
    generation: i64,
    text: String,
    key: Option<String>,
    before_workflow: bool,
}

impl Decision for ObserverPlan {
    fn record(&self, tx: &Transaction<'_>, run: &Run) -> Result<()> {
        require(
            tx.execute(
                "UPDATE execution_sessions SET observer_plan=NULL,observer_repair_key=NULL,observer_repair_before_workflow=NULL
             WHERE project_id=(SELECT project_id FROM attempts WHERE id=?1)
               AND generation=?2 AND observer_plan_task=?3 AND observer_plan_revision=?4
               AND observer_plan=?5 AND observer_repair_key IS ?6
               AND coalesce(observer_enabled,state IN ('running','waiting','resume_requested'))",
                params![
                    run.attempt,
                    self.generation,
                    run.task,
                    run.revision,
                    self.text,
                    self.key
                ],
            )? == 1,
            "Observer repair changed before it entered the workflow",
        )?;
        if let Some(key) = &self.key {
            authorize_recovery_repair(tx, run, key)?;
        }
        if self.before_workflow {
            // The ordinary Fix phase runs after Git preparation. Hand this plan
            // to the runner's existing pre-workflow repair worker exactly once.
            super::execution::reserve_supervisor_worker(tx, run, &self.text)?;
        }
        Ok(())
    }
}

pub(super) fn authorize_recovery_repair(tx: &Transaction<'_>, run: &Run, key: &str) -> Result<()> {
    require(
        tx.execute(
            "INSERT INTO recovery_repairs(task_id,revision,repair_key,attempt_id)
             VALUES (?1,?2,?3,?4) ON CONFLICT(task_id,revision,repair_key) DO NOTHING",
            params![run.task, run.revision, key, run.attempt],
        )? == 1,
        "This repair was already authorized on the same evidence",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue_stop_task() -> Definition {
        Definition {
            title: "Queue stop boundary".into(),
            goal: "Revoke launch authorization when marked work completes".into(),
            kind: Kind::Ai,
            category: None,
            lenses: None,
            criteria: vec!["The next attempt cannot start without an explicit Run".into()],
            models: std::array::from_fn(|_| {
                Some(ModelConfig {
                    provider: "codex".into(),
                    model: "fixture".into(),
                    effort: None,
                })
            }),
            attempt_limit: Some(1),
            timeout_ms: None,
            stage_timeout_ms: None,
            check_runs: 1,
        }
    }

    fn target(service: &Service, id: i64) -> Result<VersionedTask> {
        Ok(VersionedTask {
            id,
            version: service.db.connection().query_row(
                "SELECT row_version FROM tasks WHERE id=?1",
                [id],
                |row| row.get(0),
            )?,
        })
    }

    #[test]
    fn late_startup_controls_cannot_change_a_new_run() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let root = scratch.path().join("project");
        std::fs::create_dir(&root)?;
        let db = Database::open_in(&scratch.path().join("state"))?;
        let mut service = Service::open(db, &root, None)?;
        service.create(&[queue_stop_task()], None, true)?;
        service.start_execution_session()?;
        let first = service.execution_session()?.unwrap().generation;
        service.request_startup_control(first, false)?;
        service.start_execution_session()?;
        let retried = service.execution_session()?.unwrap();
        assert_ne!(retried.generation, first);
        for stop in [false, true] {
            let error = service.request_startup_control(first, stop).unwrap_err();
            assert_eq!(
                error.to_string(),
                "command conflict: The startup session changed"
            );
            assert_eq!(service.execution_session()?, Some(retried.clone()));
        }
        Ok(())
    }

    #[test]
    fn marked_success_revokes_observer_claim_and_attempt_admission_across_restart() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let root = scratch.path().join("project");
        let state = scratch.path().join("state");
        std::fs::create_dir(&root)?;
        let open = || Service::open(Database::open_in(&state)?, &root, None);
        let mut runner = open()?;
        let definition = queue_stop_task();
        runner.create(&[definition.clone(), definition], None, true)?;
        let current = |service: &mut Service| -> Result<VersionedTask> {
            let task = service.current_task()?.expect("current task");
            Ok(VersionedTask {
                id: task.id,
                version: task.version,
            })
        };
        let first = current(&mut runner)?;
        runner.set_stop_after(first, true)?;
        runner.start_execution_session()?;
        let observer = open()?;
        let generation = observer.execution_session()?.unwrap().generation;
        let old_claim = observer
            .claim_observed_launch(generation, first, "reserved before completion", None, None)?
            .expect("in-flight claim");
        let failed = runner.begin_run(first, "first", "base", true)?;
        runner.finish_run(&failed, "failed", Some("check"), "retryable", None)?;
        drop(runner);

        let mut runner = open()?;
        assert!(runner.task(first.id)?.unwrap().stop_after_completion);
        let retry = current(&mut runner)?;
        let run = runner.begin_run(retry, "retry", "base", true)?;
        let mut terminal = open()?;
        let running = terminal.snapshot_brief()?;
        assert_eq!(running.queue[0].id, first.id);
        assert!(running.queue[0].stop_after_completion);
        assert!(running.session.unwrap().stopped_after_task.is_none());
        runner.finish_run(&run, "succeeded", None, "done", None)?;
        // Interrupt between the committed completion and any runner handoff or settlement.
        drop(runner);

        assert!(terminal.externally_changed()?);
        let stopped = terminal.snapshot_brief()?;
        assert_ne!(stopped.queue[0].id, first.id);
        assert_eq!(stopped.history[0].id, first.id);
        assert_eq!(stopped.session.unwrap().stopped_after_task, Some(first.id));

        let mut observer = open()?;
        let session = observer.execution_session()?.unwrap();
        assert_eq!(session.generation, generation);
        assert_eq!(session.state, "stopped");
        assert_eq!(session.stopped_after_task, Some(first.id));
        assert!(!session.observer_enabled);
        assert!(!observer.task(first.id)?.unwrap().stop_after_completion);
        let next = current(&mut observer)?;
        assert_ne!(next.id, first.id);
        assert!(observer.start_observed_launch(&old_claim).is_err());
        assert!(
            observer
                .claim_observed_launch(generation, next, "successor", None, None)?
                .is_none()
        );
        // No planner is configured here, so the observer would put the reviews aside.
        observer.defer_planner_reviews()?;
        assert!(Service::observed_projects(&observer.db)?.is_empty());
        let error = match observer.begin_run(next, "stale runner", "base", true) {
            Ok(_) => panic!("Attempt started after the queue stop"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("paused or stopped"), "{error}");
        assert!(observer.task(next.id)?.unwrap().attempts.is_empty());

        observer.start_execution_session()?;
        assert!(
            observer
                .execution_session()?
                .unwrap()
                .stopped_after_task
                .is_none()
        );
        observer.begin_run(next, "explicit run", "base", true)?;
        Ok(())
    }

    #[test]
    fn marking_a_later_task_done_preserves_only_the_current_tasks_retry() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let root = scratch.path().join("project");
        let state = scratch.path().join("state");
        std::fs::create_dir(&root)?;
        let open = || Service::open(Database::open_in(&state)?, &root, None);
        let mut runner = open()?;
        let ids = runner.create(
            &[queue_stop_task(), queue_stop_task(), queue_stop_task()],
            None,
            true,
        )?;
        let [first, next, marked] = ids[..] else {
            panic!("expected three tasks")
        };
        runner.start_execution_session()?;
        let run = runner.begin_run(target(&runner, first)?, "first", "base", true)?;
        let mut owner = open()?;
        owner.set_stop_after(target(&owner, marked)?, true)?;
        owner.mark_done(target(&owner, marked)?, "already complete")?;
        runner.finish_run(&run, "failed", Some("transport"), "retryable", None)?;
        drop(runner);

        let mut runner = open()?;
        let session = runner.session_before_admission()?.unwrap();
        assert_eq!(session.state, "running");
        assert_eq!(session.stopped_after_task, Some(marked));
        assert_eq!(session.completion_continuation_task, Some(first));
        assert!(session.observer_enabled);

        // A queue edit can race the scheduler's read. The admission transaction
        // still rejects a different current task before the stop is settled.
        owner.move_before(target(&owner, next)?, Some(first))?;
        let next_target = target(&owner, next)?;
        let error = runner
            .begin_run(next_target, "racing launch", "base", true)
            .err()
            .expect("different task was admitted");
        assert!(error.to_string().contains("paused or stopped"), "{error}");
        assert!(
            owner
                .claim_observed_launch(
                    session.generation,
                    next_target,
                    "racing observer",
                    None,
                    None
                )?
                .is_none()
        );
        owner.move_before(next_target, None)?;
        let retry = runner.begin_run(target(&runner, first)?, "repair", "base", false)?;
        runner.finish_run(&retry, "succeeded", None, "repaired", None)?;
        drop(runner);

        let session = owner.execution_session()?.unwrap();
        assert!(session.completion_stop_applied());
        assert_eq!(session.state, "stopped");
        assert_eq!(
            session.reason,
            format!("Stopped after task #{marked} completed")
        );
        assert!(!session.observer_enabled);
        assert!(
            owner
                .begin_run(target(&owner, next)?, "stale runner", "base", true)
                .is_err()
        );
        owner.start_execution_session()?;
        owner.begin_run(target(&owner, next)?, "owner Run", "base", true)?;
        Ok(())
    }

    #[test]
    fn marked_success_preserves_a_pending_pause_until_its_receipt() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let root = scratch.path().join("project");
        let state = scratch.path().join("state");
        std::fs::create_dir(&root)?;
        let open = || Service::open(Database::open_in(&state)?, &root, None);
        let mut runner = open()?;
        let ids = runner.create(&[queue_stop_task(), queue_stop_task()], None, true)?;
        let first = ids[0];
        runner.set_stop_after(target(&runner, first)?, true)?;
        runner.start_execution_session()?;
        let run = runner.begin_run(target(&runner, first)?, "first", "base", true)?;
        let mut owner = open()?;
        owner.request_current_pause()?;
        let pending = owner.execution_session()?.unwrap();
        assert!(pending.pause_pending());
        runner.finish_run(&run, "succeeded", None, "done", None)?;
        drop(runner);

        let mut owner = open()?;
        let after_completion = owner.execution_session()?.unwrap();
        assert!(after_completion.pause_pending());
        assert_eq!(after_completion.reason, pending.reason);
        assert_eq!(after_completion.generation, pending.generation);
        assert_eq!(after_completion.stopped_after_task, Some(first));
        let next = target(&owner, ids[1])?;
        assert!(
            owner
                .begin_run(next, "while pausing", "base", true)
                .is_err()
        );
        assert!(owner.pause_settled(pending.generation, false)?);
        let paused = owner.execution_session()?.unwrap();
        assert!(!paused.pause_pending());
        assert_eq!(paused.state, "paused");
        assert_eq!(paused.stopped_after_task, Some(first));
        owner.start_execution_session()?;
        owner.begin_run(next, "owner Run", "base", true)?;
        Ok(())
    }

    #[test]
    fn marking_a_later_task_done_preserves_a_settled_pause() -> Result<()> {
        for (attempt_state, resume) in [("paused", true), ("waiting", true), ("paused", false)] {
            let scratch =
                crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
            let root = scratch.path().join("project");
            let state = scratch.path().join("state");
            std::fs::create_dir(&root)?;
            let open = || Service::open(Database::open_in(&state)?, &root, None);
            let mut runner = open()?;
            let ids = runner.create(&[queue_stop_task(), queue_stop_task()], None, true)?;
            let (first, marked) = (ids[0], ids[1]);
            runner.start_execution_session()?;
            let run = runner.begin_run(target(&runner, first)?, "first", "base", true)?;
            if attempt_state == "waiting" {
                runner.rate_wait(&run, None)?;
            }
            let mut owner = open()?;
            owner.request_current_pause()?;
            if attempt_state == "paused" {
                runner.finish_run(&run, "paused", None, "worker stopped", None)?;
            }
            drop(runner);

            let generation = owner.execution_session()?.unwrap().generation;
            assert!(owner.pause_settled(generation, false)?);
            let paused = owner.execution_session()?.unwrap();
            owner.set_stop_after(target(&owner, marked)?, true)?;
            owner.mark_done(target(&owner, marked)?, "already complete")?;
            drop(owner);

            let mut owner = open()?;
            let session = owner.session_before_admission()?.unwrap();
            assert_eq!(session.state, "paused", "{attempt_state} attempt");
            assert_eq!(session.reason, paused.reason);
            assert_eq!(session.generation, generation);
            assert_eq!(session.stopped_after_task, Some(marked));
            assert!(session.completion_stop_applied());
            assert!(!session.observer_enabled);
            assert!(!owner.task(marked)?.unwrap().stop_after_completion);
            let current = owner.current_task()?.unwrap();
            assert_eq!(current.id, first);
            assert_eq!(current.status, attempt_state);
            assert!(
                owner
                    .begin_run(target(&owner, first)?, "stale runner", "base", false)
                    .is_err()
            );

            if resume {
                owner.start_execution_session()?;
                owner.end_limit_wait()?;
                let resumed =
                    owner.begin_run(target(&owner, first)?, "owner Resume", "base", false)?;
                assert_eq!(resumed.attempt, run.attempt);
            } else {
                owner.mark_done(target(&owner, first)?, "completed while paused")?;
                let session = owner.execution_session()?.unwrap();
                assert_eq!(session.state, "stopped");
                assert_eq!(
                    session.reason,
                    format!("Stopped after task #{marked} completed")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn marking_the_current_task_done_after_a_settled_pause_stops_the_queue() -> Result<()> {
        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let root = scratch.path().join("project");
        let state = scratch.path().join("state");
        std::fs::create_dir(&root)?;
        let open = || Service::open(Database::open_in(&state)?, &root, None);
        let mut runner = open()?;
        let ids = runner.create(&[queue_stop_task(), queue_stop_task()], None, true)?;
        let first = ids[0];
        runner.start_execution_session()?;
        let run = runner.begin_run(target(&runner, first)?, "first", "base", true)?;
        let mut owner = open()?;
        owner.request_current_pause()?;
        runner.finish_run(&run, "paused", None, "worker stopped", None)?;
        drop(runner);

        let generation = owner.execution_session()?.unwrap().generation;
        assert!(owner.pause_settled(generation, false)?);
        assert_eq!(
            owner.execution_session()?.unwrap().reason,
            "Paused; worker stopped, Resume continues the same attempt"
        );
        owner.set_stop_after(target(&owner, first)?, true)?;
        owner.mark_done(target(&owner, first)?, "already complete")?;
        drop(owner);

        let mut owner = open()?;
        assert!(!owner.pause_settled(generation, false)?);
        let session = owner.execution_session()?.unwrap();
        assert_eq!(session.state, "stopped");
        assert_eq!(
            session.reason,
            format!("Stopped after task #{first} completed")
        );
        assert_eq!(session.stopped_after_task, Some(first));
        assert_eq!(owner.task(first)?.unwrap().attempts[0].state, "interrupted");
        let next = target(&owner, ids[1])?;
        assert!(owner.begin_run(next, "stale runner", "base", true).is_err());
        owner.start_execution_session()?;
        owner.begin_run(next, "owner Run", "base", true)?;
        Ok(())
    }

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
                check_runs: 1,
            }],
            None,
            true,
        )?;
        let task = service.current_task()?.expect("current task");
        let target = VersionedTask {
            id: task.id,
            version: task.version,
        };
        service.start_execution_session()?;
        let terminal_snapshot = service.execution_session()?.expect("queue intent");
        let generation = terminal_snapshot.generation;
        let key = "unchanged-ready-task";
        let claim = service
            .claim_observed_launch(generation, target, key, None, None)?
            .expect("reserved observer launch");
        assert!(matches!(
            service.observed_queue_start(&terminal_snapshot)?,
            Some(ObservedQueueStart::Reserved)
        ));
        service.db.connection().execute(
            "UPDATE execution_sessions SET observer_claimed_at_ms=0 WHERE project_id=?1",
            [service.project_id],
        )?;
        assert!(service.observed_queue_start(&terminal_snapshot)?.is_none());
        let claim = service
            .claim_observed_launch(generation, target, &claim.key, None, None)?
            .expect("reclaimed expired reservation");
        service.start_observed_launch(&claim)?;
        assert!(
            service
                .claim_observed_launch(generation, target, key, None, None)?
                .is_none()
        );
        // A live child that has adopted the reservation may take longer than the
        // unadopted deadline. The runner layer still requires its registration.
        service.db.connection().execute(
            "UPDATE execution_sessions SET observer_claimed_at_ms=0 WHERE project_id=?1",
            [service.project_id],
        )?;
        assert!(matches!(
            service.observed_queue_start(&terminal_snapshot)?,
            Some(ObservedQueueStart::Reserved)
        ));
        // Once its registration has gone away, the observer can reclaim the reservation.
        let claim = service
            .claim_observed_launch(generation, target, key, None, None)?
            .expect("reserved observer launch");
        service.start_observed_launch(&claim)?;
        service.settle_execution_session("waiting", "Deterministic blocker recorded")?;
        assert!(service.observed_queue_start(&terminal_snapshot)?.is_none());
        assert!(
            service
                .claim_observed_launch(generation, target, key, None, None)?
                .is_none()
        );

        service.request_execution_continuation()?;
        assert!(service.resume_execution_session()?);
        let new_key = "newly-resolved-intervention";
        assert!(
            service
                .claim_observed_launch(generation, target, new_key, None, None)?
                .is_none()
        );
        service.db.connection().execute(
            "UPDATE execution_sessions SET updated_at_ms=0 WHERE project_id=?1",
            [service.project_id],
        )?;
        assert!(
            service
                .claim_observed_launch(generation, target, new_key, None, None)?
                .is_some()
        );

        service.start_execution_session()?;
        let generation = service
            .execution_session()?
            .expect("queue intent")
            .generation;
        service.request_execution_continuation()?;
        assert!(
            service
                .claim_observed_launch(generation, target, new_key, None, None)?
                .is_some()
        );
        assert!(!service.resume_execution_session()?);
        service.db.connection().execute(
            "UPDATE execution_sessions SET observer_claimed_at_ms=0 WHERE project_id=?1",
            [service.project_id],
        )?;
        assert!(service.resume_execution_session()?);

        // A late observer child and its error both belong to the task version
        // seen by its parent. Another decision can win before the child starts.
        service.start_execution_session()?;
        let generation = service.execution_session()?.unwrap().generation;
        let stale = service
            .claim_observed_launch(generation, target, key, None, None)?
            .unwrap();
        service.db.connection().execute(
            "UPDATE tasks SET row_version=row_version+1 WHERE id=?1",
            [target.id],
        )?;
        assert!(service.start_observed_launch(&stale).is_err());
        service.observed_launch_error(&stale, "late error from stale claim", None)?;
        assert_eq!(
            service.execution_session()?.unwrap().reason,
            "Run requested"
        );
        let updated = VersionedTask {
            id: target.id,
            version: target.version + 1,
        };
        let current = service
            .claim_observed_launch(generation, updated, "replacement", None, None)?
            .unwrap();
        assert!(service.start_observed_launch(&stale).is_err());
        service.observed_launch_error(&stale, "superseded child exited", None)?;
        service.start_observed_launch(&current)?;
        service.observed_launch_error(&current, "current child could not start", None)?;
        assert_eq!(
            service.execution_session()?.unwrap().reason,
            "current child could not start"
        );

        let terminal_snapshot = service.execution_session()?.unwrap();
        let ready = service
            .claim_observed_launch(generation, updated, "ready child", None, None)?
            .unwrap();
        service.start_observed_launch(&ready)?;
        service.supervisor_continuing_queue_with_launch(Some(updated.id))?;
        assert!(matches!(
            service.observed_queue_start(&terminal_snapshot)?,
            Some(ObservedQueueStart::Admitted)
        ));
        let seen = service.execution_session()?.unwrap();
        assert!(service.observed_queue_start(&seen)?.is_none());
        service.request_pause(updated)?;
        assert!(service.observed_queue_start(&terminal_snapshot)?.is_none());
        Ok(())
    }
}
