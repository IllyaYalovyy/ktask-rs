//! Runner-facing commands. Attempts own live state; clients request control through events.
use super::check_report::Report as CheckReport;
use super::commands::{allowed, labelled, reason_or};
use super::interventions::{self, Intervention};
use super::lifecycle::Action;
use super::progress::{Decision, Progress};
use super::prompt::TemplateHash;
use super::{delivery::Stage, *};
use crate::resource::{Breach, Limit};
use crate::storage::{execution::StartAttempt, usage::TokenUsage};
use std::{
    ffi::OsString,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};

pub(super) const SUPERVISOR_CUSTODY_EVENTS: &str = "('attempt.started','attempt.resumed','attempt.paused','attempt.waiting','supervisor.released')";
pub(super) const ORPHANED_PAUSE: &str = "orphaned";

pub(super) fn legacy_orphan_report(report: &str) -> bool {
    matches!(
        report,
        super::session::ORPHANED | super::dependency::UNVERIFIED_RESUME
    )
}

/// The current task can be admitted by the scheduler, including an answered
/// question or an attempt parked at a provider limit.
pub(super) fn current_can_launch(
    db: &rusqlite::Connection,
    project: i64,
    task: i64,
) -> Result<bool> {
    use lifecycle::State;
    let eligible = db.query_row(
        "SELECT t.status,t.wait_reason,EXISTS(
            SELECT 1 FROM questions q JOIN attempts a ON a.id=q.attempt_id
            WHERE a.task_id=t.id AND q.state='open'
         ) FROM current_tasks t
         WHERE t.project_id=?1 AND t.id=?2 AND t.kind IN ('ai','docs') AND t.revision_lifecycle='ready'",
        params![project, task],
        |row| {
            let status: String = row.get(0)?;
            let wait_reason: Option<String> = row.get(1)?;
            let has_question: bool = row.get(2)?;
            Ok(match State::of(&status, wait_reason.as_deref()) {
                State::Failed | State::NeedsInput => !has_question,
                State::Running => status == "waiting",
                state => matches!(state.forward(), Some(Action::Run | Action::Resume)),
            })
        },
    ).optional()?;
    Ok(eligible.unwrap_or(false))
}

stored_names! {
    /// The supervisor's explicit disposition for a stopped attempt.
    pub enum ObserverHandoff {
        Retained => "retained",
        Reconsider => "reconsider",
        ReconsiderBeforeWorkflow => "reconsider_before_workflow",
        RetryTransport => "retry_transport",
        Final => "final",
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ObserverStop<'a> {
    pub(crate) handoff: ObserverHandoff,
    pub(crate) blocker: Option<&'a str>,
}

impl ObserverStop<'_> {
    pub(crate) const RETAINED: Self = Self {
        handoff: ObserverHandoff::Retained,
        blocker: None,
    };
}

/// Usage counters for attempts recorded before they existed, from their retained rows. New
/// attempts start with a zero row and triggers keep every row current, so after the one
/// backfill at open no command sums output content again.
const BACKFILL_OUTPUT_USAGE: &str = "INSERT INTO attempt_output_usage(attempt_id,bytes,rows) SELECT a.id,(SELECT coalesce(sum(length(CAST(o.content AS BLOB))),0) FROM attempt_output o WHERE o.attempt_id=a.id),(SELECT count(*) FROM attempt_output o WHERE o.attempt_id=a.id) FROM attempts a WHERE NOT EXISTS (SELECT 1 FROM attempt_output_usage u WHERE u.attempt_id=a.id) AND (?1 IS NULL OR a.id=?1)";

/// Backfill every attempt's counters once, in one write transaction, when storage opens.
pub(super) fn backfill_output_usage(db: &rusqlite::Connection) -> Result<()> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a WHERE NOT EXISTS (SELECT 1 FROM attempt_output_usage u WHERE u.attempt_id=a.id))",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    tx.execute(BACKFILL_OUTPUT_USAGE, [rusqlite::types::Null])?;
    tx.commit()?;
    Ok(())
}

fn reserve_output(tx: &Transaction<'_>, attempt: i64, bytes: u64, rows: u64) -> Result<()> {
    // An attempt another binary recorded after this one opened has no counters yet.
    tx.execute(BACKFILL_OUTPUT_USAGE, [attempt])?;
    let (used_bytes, used_rows): (i64, i64) = tx.query_row(
        "SELECT bytes,rows FROM attempt_output_usage WHERE attempt_id=?1",
        [attempt],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let byte_limit = super::resource_breach::effective_limit(tx, attempt, Limit::OutputBytes)?;
    let row_limit = super::resource_breach::effective_limit(tx, attempt, Limit::OutputRows)?;
    let total_bytes = (used_bytes as u64).saturating_add(bytes);
    let total_rows = (used_rows as u64).saturating_add(rows);
    let (limit, configured, measured) = if total_bytes > byte_limit {
        (Limit::OutputBytes, byte_limit, total_bytes)
    } else if total_rows > row_limit {
        (Limit::OutputRows, row_limit, total_rows)
    } else {
        return Ok(());
    };
    let (cause, summary) = output_diagnosis(tx, attempt)?;
    Err(Error::Breach(Box::new(Breach {
        limit,
        configured,
        measured,
        cause,
        summary,
        reason: format!(
            "Resource limit: attempt output exceeds {byte_limit} bytes or {row_limit} rows; captured output retained. Raise the limit or free capacity, then resume"
        ),
    })))
}

/// What filled an attempt's output: its totals per stream and the line it repeats most.
fn output_diagnosis(tx: &Transaction<'_>, attempt: i64) -> Result<(String, String)> {
    let mut text = String::from("Persisted output by stream:");
    let mut streams = tx.prepare(
        "SELECT stream,count(*),coalesce(sum(length(CAST(content AS BLOB))),0) FROM attempt_output WHERE attempt_id=?1 GROUP BY stream ORDER BY 3 DESC",
    )?;
    for row in streams.query_map([attempt], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })? {
        let (stream, rows, bytes) = row?;
        text.push_str(&format!(" {stream} {rows} rows {bytes} bytes;"));
    }
    let repeated: Option<(String, i64)> = tx
        .query_row(
            "SELECT substr(content,1,120),count(*) FROM attempt_output WHERE attempt_id=?1 GROUP BY 1 ORDER BY 2 DESC LIMIT 1",
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((line, count)) = repeated else {
        return Ok(("empty".into(), text));
    };
    text.push_str(&format!(" most repeated row ({count} times): {line:?}"));
    Ok((crate::resource::normalized(&line), text))
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub id: i64,
    pub name: String,
    pub command: String,
    pub directory: String,
    pub quick: bool,
    pub report_required: bool,
    pub timeout_ms: i64,
}
/// A finished check whose transcript is still only in the retained output.
pub(crate) struct PendingTranscript {
    pub step: i64,
    pub relative: String,
    pub output: (i64, i64),
    pub bytes: Option<i64>,
    pub passed: bool,
    pub report: String,
    pub check_report: Option<CheckReport>,
}

pub(crate) struct DeferredCheckLog {
    pub step: i64,
    pub attempt: i64,
    pub token: String,
    pub name: String,
    pub relative: String,
    pub tree: String,
    pub output: (i64, i64),
    pub bytes: Option<i64>,
    sizing: TranscriptSizing,
}

#[derive(Clone, Copy)]
struct TranscriptSizing {
    sequence: Option<i64>,
    row_bytes: i64,
    bytes: i64,
}

pub(crate) struct TranscriptSizePage {
    pub spent: u64,
    pub bytes: Option<i64>,
}

#[derive(Default)]
pub(crate) struct CheckOutput {
    pub stdout: String,
    pub stderr: String,
    pub bytes: i64,
}

pub(crate) struct CheckResult<'a> {
    pub passed: bool,
    pub report: &'a str,
    pub exit: Option<i32>,
    /// Used only when no structured report is available.
    pub counts: Option<CheckCounts>,
    pub check_report: Option<&'a CheckReport>,
}

fn save_check_result(
    db: &rusqlite::Connection,
    step: &Step,
    result: CheckResult<'_>,
    tree: Option<&str>,
) -> Result<()> {
    let CheckResult {
        passed,
        report,
        exit,
        counts,
        check_report,
    } = result;
    let counts = match check_report {
        Some(report) => report.counts(),
        None => counts,
    };
    let encoded = check_report
        .map(serde_json::to_string)
        .transpose()
        .map_err(std::io::Error::other)?;
    require(
        db.execute(
            "UPDATE attempt_steps SET state=?2, report=?3, finished_at_ms=?4, exit_code=?5,
                passed_count=?6, failed_count=?7, ignored_count=?8, source_tree=?9, check_report=?10
             WHERE id=?1 AND role='check' AND state='running'",
            params![
                step.id,
                if passed { "succeeded" } else { "failed" },
                report,
                now_ms(),
                exit,
                counts.map(|c| c.passed),
                counts.map(|c| c.failed),
                counts.map(|c| c.ignored),
                tree,
                encoded,
            ],
        )? == 1,
        "Check step changed before its result was recorded",
    )
}

/// The ktask release recording a step: the one that runs it, or that reused its result.
const KTASK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How an AI step opens its provider session.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Opening {
    /// Resumes the role's open session, or starts one.
    Continuing,
    /// Asks the same session again after a blocked answer.
    Nudge,
    /// Always a session of its own.
    Independent,
}

pub(crate) struct ReusedCheck {
    pub step: i64,
    pub attempt: i64,
    pub transcript: PathBuf,
    pub counts: Option<CheckCounts>,
    pub check_report: CheckReport,
}
#[derive(Clone)]
pub struct Run {
    pub attempt: i64,
    pub task: i64,
    pub revision: i64,
    pub token: String,
    pub definition: Definition,
    /// The category and templates pinned by the revision this attempt runs.
    pub category: Option<super::categories::Category>,
    /// The review lenses pinned by that revision; none means the ordinary single review.
    pub lenses: Vec<super::lenses::Lens>,
    pub active_ms: i64,
}
impl Run {
    pub fn runs_checks(&self) -> bool {
        self.category.as_ref().is_some_and(|c| c.checks)
    }
    /// The pinned category; a run restored without one takes its kind's built-in category.
    pub fn effective_category(&self) -> super::categories::Category {
        self.category
            .clone()
            .or_else(|| super::categories::Category::for_kind(self.definition.kind))
            .expect("only AI-run revisions are executed")
    }
}
pub struct Step {
    pub id: i64,
    pub session: Option<i64>,
    pub provider_session: Option<String>,
}

pub(crate) enum AssessmentNote<'a> {
    Review(&'a str),
    /// The final judge's direction call, stored with its verdict.
    Direction {
        round: i64,
        direction: &'a super::direction::Direction,
    },
    Repair {
        claim: &'a str,
        summary: Option<&'a str>,
    },
}
pub struct PendingControl {
    pub task: i64,
    pub attempt: i64,
    pub action: String,
    pub reason: String,
    pub actor: super::Actor,
    pub stash: Option<String>,
    pub stash_checked: bool,
    pub completed: bool,
}

pub(crate) struct PauseRequest {
    pub(crate) task: Option<i64>,
    pub(crate) generation: Option<i64>,
}

impl Service {
    pub fn pending_control(&self) -> Result<Option<PendingControl>> {
        self.db.connection().query_row(
            "SELECT task_id,attempt_id,action,reason,actor_kind,actor,stash,state,stash_checked FROM pending_controls WHERE project_id=?1",
            [self.project_id], |r| {
                let kind: String = r.get(4)?;
                let state: String = r.get(7)?;
                Ok(PendingControl { task:r.get(0)?, attempt:r.get(1)?, action:r.get(2)?, reason:r.get(3)?, actor:super::Actor { kind:if kind=="ai" {super::ActorKind::Ai} else {super::ActorKind::Human}, name:r.get(5)? }, stash:r.get(6)?, completed:state=="completed", stash_checked:r.get::<_,i64>(8)? != 0 })
            }
        ).optional().map_err(Into::into)
    }
    pub fn record_control_stash(&mut self, attempt: i64, stash: Option<&str>) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(tx.execute(
            "UPDATE pending_controls SET stash=?3,stash_checked=1 WHERE project_id=?1 AND attempt_id=?2 AND state='requested'",
            params![self.project_id,attempt,stash],
        )? == 1, "Control request changed while saving work")?;
        if let Some(label) = stash {
            let task: i64 = tx.query_row(
                "SELECT task_id FROM pending_controls WHERE project_id=?1",
                [self.project_id],
                |r| r.get(0),
            )?;
            tx.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'task.stash','info',?5)", params![self.project_id,task,attempt,now_ms(),format!("Uncommitted changes saved as git stash \"{label}\"")])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn record_preserved_commit(
        &self,
        task: i64,
        attempt: i64,
        commit: &str,
    ) -> Result<()> {
        self.db.connection().execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'workspace.preserved','info',?5)",
            params![self.project_id, task, attempt, now_ms(), format!("Recorded unfinished work at {commit}")],
        )?;
        Ok(())
    }

    pub(crate) fn is_preserved_commit(&self, commit: &str) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE project_id=?1 AND kind='workspace.preserved' AND message=?2)",
            params![self.project_id, format!("Recorded unfinished work at {commit}")],
            |row| row.get(0),
        )?)
    }

    pub fn record_stash_event(&mut self, task: i64, attempt: i64, label: &str) -> Result<()> {
        self.db.connection().execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'task.stash','info',?5)", params![self.project_id,task,attempt,now_ms(),format!("Uncommitted changes saved as git stash \"{label}\"")])?;
        Ok(())
    }
    pub fn complete_control(&mut self, attempt: i64) -> Result<Option<String>> {
        let Some(control) = self.pending_control()? else {
            return Ok(None);
        };
        if control.attempt != attempt || control.completed {
            return Ok(None);
        }
        let task = self
            .task(control.task)?
            .ok_or_else(|| Error::Conflict("Controlled task disappeared".into()))?;
        let previous = std::mem::replace(&mut self.actor, control.actor);
        let result = if control.action == "stop" {
            if task.state() == super::lifecycle::State::Pending {
                Ok(())
            } else {
                self.stop_as(
                    VersionedTask {
                        id: task.id,
                        version: task.version,
                    },
                    &control.reason,
                    None,
                )
            }
        } else if matches!(task.state(), super::lifecycle::State::Done) {
            Ok(())
        } else {
            self.done_as(
                VersionedTask {
                    id: task.id,
                    version: task.version,
                },
                &control.reason,
                None,
            )
        };
        self.actor = previous;
        result?;
        let version = self
            .task(control.task)?
            .ok_or_else(|| Error::Conflict("Controlled task disappeared".into()))?
            .version;
        require(self.db.connection().execute(
            "UPDATE pending_controls SET state='completed',completed_version=?3 WHERE project_id=?1 AND attempt_id=?2 AND state='requested'",
            params![self.project_id,attempt,version],
        )? == 1, "Control request changed while completing")?;
        Ok(control.stash)
    }
    pub fn attempt_base(&self, task: i64) -> Result<Option<String>> {
        Ok(self.db.connection().query_row("SELECT base_commit FROM attempts WHERE project_id=?1 AND task_id=?2 ORDER BY number DESC LIMIT 1",params![self.project_id,task],|r|r.get(0)).optional()?.flatten())
    }
    /// Setup-only admission never grants custody of edits. A legacy attempt can
    /// lack a baseline and still own work, so absence of a baseline is insufficient.
    pub(crate) fn setup_only_attempt(&self, attempt: i64) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts a JOIN events e ON e.attempt_id=a.id
              WHERE a.project_id=?1 AND a.id=?2 AND a.base_commit IS NULL
                AND e.kind='attempt.started' AND e.workflow_key='setup_only')",
            params![self.project_id, attempt],
            |row| row.get(0),
        )?)
    }
    /// The last attempt to start or resume owns checkout edits. A resumed attempt keeps
    /// its ID, so attempt creation order cannot identify the latest workspace handoff.
    /// Queue insertion and selection do not hand the workspace to an unstarted task.
    pub fn workspace_owner_attempt(&self) -> Result<Option<i64>> {
        self.db
            .connection()
            .query_row(
                "SELECT attempt_id FROM events WHERE project_id=?1 AND kind IN ('attempt.started','attempt.resumed') ORDER BY id DESC LIMIT 1",
                [self.project_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }
    pub fn supervisor_released(&self, attempt: i64) -> Result<bool> {
        let kind: Option<String> = self.db.connection().query_row(
            &format!("SELECT kind FROM events WHERE attempt_id=?1 AND kind IN {SUPERVISOR_CUSTODY_EVENTS}
                    ORDER BY id DESC LIMIT 1"),
            [attempt],
            |r| r.get(0),
        ).optional()?;
        Ok(kind.as_deref() == Some("supervisor.released"))
    }

    /// Recover a pre-handoff supervisor stop from its recorded workflow and read-only turn.
    pub(crate) fn legacy_observer_stop(&self, attempt: i64, stalled_checks: bool) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT a.supervisor_repair_prompt IS NULL
              AND NOT EXISTS (SELECT 1 FROM check_timeouts t JOIN attempt_steps s ON s.id=t.step_id
                              WHERE s.attempt_id=a.id AND (t.decision IS NULL OR t.decision IN ('reconsider','escalate')))
              AND NOT EXISTS (SELECT 1 FROM resource_breaches b
                              WHERE b.attempt_id=a.id AND (b.decision IS NULL OR b.decision='escalate'))
              AND (?3 OR EXISTS (SELECT 1 FROM attempt_steps s JOIN ai_sessions ai ON ai.id=s.session_id
                                 WHERE s.attempt_id=a.id AND s.role='remediation' AND ai.provider_scope LIKE '%#supervisor-diagnosis')
                      OR EXISTS (SELECT 1 FROM attempt_output o WHERE o.attempt_id=a.id AND o.stream='system'
                                 AND o.content GLOB 'Supervisor needs remediation:*'))
             FROM attempts a WHERE a.id=?1 AND a.project_id=?2",
            params![attempt, self.project_id, stalled_checks],
            |r| r.get(0),
        )?)
    }

    /// Record a deliberate handoff after the worker and its scratch have been cleaned.
    pub fn release_supervisor(&mut self, run: &Run) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(tx.execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             SELECT ?1,?2,id,?4,'supervisor.released','info','Supervisor yielded this attempt for resume'
             FROM attempts WHERE id=?3 AND execution_token=?5 AND state IN ('paused','waiting')",
            params![self.project_id, run.task, run.attempt, now_ms(), run.token],
        )? == 1, "Attempt changed before supervisor handoff")?;
        tx.commit()?;
        Ok(())
    }
    /// A supervisor that died leaves its attempt marked running. Once the caller holds the
    /// workspace lease (so no supervisor or worker owns it), it becomes Paused unless
    /// a dependency has independent confirmation. A legacy wait based solely on a worker
    /// request becomes Paused so Resume can diagnose it without accepting it first.
    pub fn settle_orphan(&mut self) -> Result<bool> {
        let legacy_dependency_wait = self.has_legacy_worker_dependency_wait()?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let orphan: Option<(i64, i64)> = tx
            .query_row(
                "SELECT a.id, a.task_id FROM attempts a WHERE a.project_id=?1
                 AND (a.state='running' OR (a.state='waiting' AND
                    (a.wait_reason NOT IN ('question','dependency') OR
                     (?2 AND a.wait_reason='dependency'))))",
                params![self.project_id, legacy_dependency_wait],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((attempt, task)) = orphan else {
            return Ok(false);
        };
        let now = now_ms();
        if let Some(reason) = super::dependency::confirmed_dependency_reason(&tx, attempt)? {
            let reason = if super::dependency::interrupted_dependency_turn(&tx, attempt)? {
                format!("{} {reason}", super::dependency::INTERRUPTED_RECHECK)
            } else {
                reason
            };
            super::dependency::settle_dependency_wait(
                &tx,
                self.project_id,
                attempt,
                task,
                now,
                &reason,
                true,
            )?;
            tx.execute("UPDATE execution_sessions SET state='waiting',reason=?2,updated_at_ms=?3 WHERE project_id=?1 AND state IN ('running','waiting','resume_requested')",params![self.project_id,reason,now])?;
            tx.commit()?;
            return Ok(true);
        }
        let report = if legacy_dependency_wait {
            tx.execute(
                "UPDATE task_requirements SET state='unverified' WHERE attempt_id=?1
                   AND requested_by_kind='ai' AND necessity IS NULL AND state='waiting'",
                [attempt],
            )?;
            super::dependency::UNVERIFIED_RESUME
        } else {
            super::session::ORPHANED
        };
        tx.execute("UPDATE attempts SET state='paused',report=?2,wait_reason=NULL,waiting_since_ms=NULL,resume_at_ms=NULL,observer_handoff='retained',observer_blocker=NULL WHERE id=?1", params![attempt,report])?;
        // active_ms already contains the last supervisor heartbeat. Recovery can
        // record when the pause was discovered, but cannot date the interruption.
        close_unfinished(&tx, attempt, None, report, "interrupted")?;
        tx.execute(
            "UPDATE tasks SET row_version=row_version+1, updated_at_ms=max(updated_at_ms,?2) WHERE id=?1",
            params![task, now],
        )?;
        tx.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message,workflow_key) VALUES (?1,?2,?3,?4,'attempt.paused','warning',?5,?6)", params![self.project_id,task,attempt,now,report,ORPHANED_PAUSE])?;
        tx.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'supervisor.released','info',?5)", params![self.project_id,task,attempt,now,report])?;
        tx.execute("UPDATE execution_sessions SET state='paused',reason=?2,updated_at_ms=?3,observer_enabled=coalesce(observer_enabled,1) WHERE project_id=?1 AND state IN ('running','waiting','resume_requested')", params![self.project_id,report,now])?;
        tx.commit()?;
        Ok(true)
    }
    /// Stop: end the task's open attempt and return it to Pending; the next Run starts fresh
    /// with full limits. The caller holds the workspace lease, so no worker is alive, and has
    /// already saved the attempt's uncommitted changes.
    pub fn stop_task(&mut self, target: VersionedTask, reason: &str) -> Result<()> {
        self.stop_as(target, reason, Some(Intervention::Stop))
    }
    /// The Stop that begins a Restart, which counts as that one action.
    pub(crate) fn stop_for_restart(&mut self, target: VersionedTask, reason: &str) -> Result<()> {
        self.stop_as(target, reason, Some(Intervention::Restart))
    }
    /// `action` is None when completing a control the owner's request already recorded.
    fn stop_as(
        &mut self,
        target: VersionedTask,
        reason: &str,
        action: Option<Intervention>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(&tx, self.project_id, target, Action::Stop)?;
        let attempt = latest_attempt(&tx, target.id)?;
        let now = now_ms();
        let reason = labelled(reason, "Stopped", &self.actor);
        let attempt_id = attempt.as_ref().map(|(id, _)| *id);
        end_attempt(&tx, self.project_id, target.id, attempt, now, &reason)?;
        // A recheck can put a prerequisite discovered in an older attempt back into wait.
        tx.execute(
            "DELETE FROM task_requirements WHERE task_id=?1 AND attempt_id IS NOT NULL
               AND (state='waiting' OR (attempt_id=?2 AND state<>'satisfied'))",
            params![target.id, attempt_id],
        )?;
        tx.execute(
            "UPDATE task_requirements SET state='unverified',install_tree=NULL
             WHERE task_id=?1 AND attempt_id IS NULL AND state='waiting'",
            [target.id],
        )?;
        tx.execute("UPDATE ai_sessions SET state='closed' WHERE project_id=?1 AND task_id=?2 AND state='open'", params![self.project_id,target.id])?;
        tx.execute(
            "UPDATE tasks SET reset_pending=1, reset_worktree=NULL WHERE id=?1",
            [target.id],
        )?;
        tx.execute("UPDATE execution_sessions SET state='stopped',reason=?2,updated_at_ms=?3,
            completion_continuation_task=NULL WHERE project_id=?1 AND EXISTS (SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?4)", params![self.project_id,reason,now,target.id])?;
        super::session::revoke_observer(&tx, self.project_id, Some(target.id))?;
        event(
            &tx,
            self.project_id,
            target.id,
            now,
            "task.stopped",
            "Back to Pending; the next Run starts fresh",
        )?;
        bump(&tx, target, now)?;
        if let Some(action) = action {
            interventions::record(&tx, self.project_id, target.id, &self.actor, action)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Shared guard for CLI and TUI Restart before Stop takes ownership of the worker.
    pub fn require_restart(&mut self, target: VersionedTask) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(&tx, self.project_id, target, Action::Restart)?;
        let current: Option<i64> = tx
            .query_row(
                "SELECT id FROM current_tasks WHERE project_id=?1",
                [self.project_id],
                |r| r.get(0),
            )
            .optional()?;
        require(
            current == Some(target.id),
            "Only the current task can restart",
        )?;
        tx.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,(SELECT latest_attempt_id FROM current_tasks WHERE project_id=?1 AND id=?2),?3,'task.restart_requested','info',?4)",params![self.project_id,target.id,now_ms(),format!("Restart requested by {} {}",self.actor.kind.as_str(),self.actor.name)])?;
        tx.commit().map_err(Into::into)
    }
    /// A provider-limit wait that the owner paused becomes Paused; Resume tries at once.
    pub fn pause_wait(&mut self, run: &Run, reason: &str) -> Result<()> {
        let now = now_ms();
        require(self.db.connection().execute("UPDATE attempts SET state='paused',report=?3,wait_reason=NULL,waiting_since_ms=NULL,resume_at_ms=NULL WHERE id=?1 AND execution_token=?2 AND state='waiting'", params![run.attempt,run.token,reason])? == 1, "Attempt changed during its provider limit wait")?;
        self.db.connection().execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'attempt.paused','info',?5)", params![self.project_id,run.task,run.attempt,now,reason])?;
        Ok(())
    }
    /// The task was edited while stopped: its open attempt ends so the work continues in a
    /// new attempt with the new revision. The caller holds the workspace lease.
    pub fn end_for_new_revision(&mut self, target: VersionedTask) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempt = latest_attempt(&tx, target.id)?;
        let now = now_ms();
        end_attempt(
            &tx,
            self.project_id,
            target.id,
            attempt,
            now,
            "Task edited while stopped; the work continues in a new attempt with the new revision",
        )?;
        bump(&tx, target, now)?;
        tx.commit()?;
        Ok(())
    }
    /// Mark done from any unfinished state: the owner's judgment overrides the supervisor's.
    /// An open attempt ends first; the caller holds the workspace lease, as for Stop.
    pub fn mark_done(&mut self, target: VersionedTask, reason: &str) -> Result<()> {
        self.done_as(target, reason, Some(Intervention::MarkDone))
    }
    fn done_as(
        &mut self,
        target: VersionedTask,
        reason: &str,
        action: Option<Intervention>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(&tx, self.project_id, target, Action::MarkDone)?;
        let now = now_ms();
        let attempt = latest_attempt(&tx, target.id)?;
        let was_current: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM current_tasks WHERE project_id=?1 AND id=?2)",
            params![self.project_id, target.id],
            |r| r.get(0),
        )?;
        end_attempt(
            &tx,
            self.project_id,
            target.id,
            attempt,
            now,
            &labelled(reason, "Marked done", &self.actor),
        )?;
        let reason = reason_or(reason, "Marked done", &self.actor);
        tx.execute("UPDATE ai_sessions SET state='closed' WHERE project_id=?1 AND task_id=?2 AND state='open'", params![self.project_id,target.id])?;
        let human: bool = tx.query_row(
            "SELECT kind='human' FROM task_details WHERE id=?1",
            [target.id],
            |r| r.get(0),
        )?;
        require(
            !human || !matches!(self.actor.kind, super::ActorKind::Ai),
            "Only the owner can mark Human work done",
        )?;
        super::session::stop_after_completion(&tx, self.project_id, target.id, now)?;
        super::commands::close(
            &tx,
            self.project_id,
            &self.actor,
            target,
            if human {
                "succeeded"
            } else {
                "succeeded_override"
            },
            &reason,
            now,
        )?;
        if was_current {
            tx.execute(
                "UPDATE execution_sessions SET state=CASE WHEN EXISTS(SELECT 1 FROM current_tasks WHERE project_id=?1) THEN 'stopped' ELSE 'completed' END,reason=?2,updated_at_ms=?3 WHERE project_id=?1 AND state='paused' AND stopped_after_task IS NULL",
                params![self.project_id,reason,now],
            )?;
        }
        if let Some(action) = action {
            interventions::record(&tx, self.project_id, target.id, &self.actor, action)?;
        }
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn project_registrations(db: &Database) -> Result<Vec<(i64, String, PathBuf)>> {
        let mut statement = db
            .connection()
            .prepare("SELECT id,name,root_path FROM projects ORDER BY id")?;
        let registrations = statement.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                PathBuf::from(OsString::from_vec(row.get(2)?)),
            ))
        })?;
        Ok(registrations.collect::<rusqlite::Result<_>>()?)
    }

    pub fn project_root(&self) -> Result<PathBuf> {
        let bytes = self.db.connection().query_row(
            "SELECT root_path FROM projects WHERE id = ?1",
            [self.project_id],
            |r| r.get::<_, Vec<u8>>(0),
        )?;
        Ok(PathBuf::from(OsString::from_vec(bytes)))
    }
    pub fn current_task(&mut self) -> Result<Option<Task>> {
        self.current_id()?
            .map(|id| self.task(id))
            .transpose()
            .map(Option::flatten)
    }

    pub(crate) fn current_id(&self) -> Result<Option<i64>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT id FROM current_tasks WHERE project_id = ?1",
                [self.project_id],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub(crate) fn current_can_launch(&self, task: i64) -> Result<bool> {
        current_can_launch(self.db.connection(), self.project_id, task)
    }
    /// The current task's id and when its latest attempt may resume, without loading the task:
    /// what a provider-limit wait polls.
    pub fn limit_wait(&self) -> Result<Option<(i64, Option<i64>)>> {
        Ok(self
            .db
            .connection()
            .prepare_cached("SELECT id, resume_at_ms FROM current_tasks WHERE project_id = ?1")?
            .query_row([self.project_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?)
    }
    pub fn checks(&self) -> Result<Vec<Check>> {
        Ok(self.db.connection().prepare("SELECT id, name, command, working_directory, timeout_ms, quick, report_required FROM project_checks WHERE project_id = ?1 AND enabled = 1 ORDER BY id")?.query_map([self.project_id], |r| Ok(Check { id: r.get(0)?, name: r.get(1)?, command: r.get(2)?, directory: r.get(3)?, timeout_ms: r.get(4)?, quick: r.get(5)?, report_required: r.get(6)? }))?.collect::<rusqlite::Result<_>>()?)
    }
    pub fn set_check(&mut self, name: &str, command: &str, timeout_ms: i64) -> Result<()> {
        self.configure_check(name, command, Some(timeout_ms), None, None)
    }

    pub fn configure_check(
        &mut self,
        name: &str,
        command: &str,
        timeout_ms: Option<i64>,
        quick: Option<bool>,
        report_required: Option<bool>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(bool, i64, bool)> = tx
            .query_row(
                "SELECT quick,timeout_ms,report_required FROM project_checks WHERE project_id=?1 AND name=?2",
                params![self.project_id, name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let quick = quick.or(existing.map(|check| check.0)).unwrap_or(matches!(
            name,
            "quick" | "quick-check" | "check-quick" | "lint" | "format"
        ));
        let report_required =
            report_required.unwrap_or_else(|| existing.is_some_and(|check| check.2));
        let defaults = super::user_defaults::read_user_defaults(&tx)?;
        let timeout_ms = timeout_ms
            .or(existing.filter(|c| c.0 == quick).map(|c| c.1))
            .unwrap_or_else(|| defaults.timeout_for_check(quick));
        require(
            !name.trim().is_empty() && !command.trim().is_empty() && timeout_ms > 0,
            "Check needs a name, command and positive timeout",
        )?;
        super::configuration::require_checks_idle(&tx, self.project_id)?;
        tx.execute("INSERT INTO project_checks(project_id,name,command,working_directory,timeout_ms,enabled,quick,report_required) VALUES (?1,?2,?3,'.',?4,1,?5,?6) ON CONFLICT(project_id,name) DO UPDATE SET command=excluded.command, timeout_ms=excluded.timeout_ms, enabled=1, quick=excluded.quick, report_required=excluded.report_required", params![self.project_id,name,command,timeout_ms,quick,report_required])?;
        tx.commit()?;
        Ok(())
    }
    /// Sets this project's default for `role`, and with `new_projects` also the default that
    /// projects registered later start with.
    pub fn set_default(
        &mut self,
        role: &str,
        model: &ModelConfig,
        new_projects: bool,
    ) -> Result<()> {
        require(
            configuration::MODEL_ROLES.contains(&role),
            "Unknown model role",
        )?;
        self.validate_model(role, model)?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO project_models(project_id,role,provider,model,effort) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(project_id,role) DO UPDATE SET provider=excluded.provider, model=excluded.model, effort=excluded.effort", params![self.project_id,role,model.provider,model.model,model.effort])?;
        if new_projects {
            let mut values: configuration::Defaults = Default::default();
            if let Some(index) = configuration::MODEL_ROLES.iter().position(|r| *r == role) {
                values[index] = Some(model.clone());
            }
            configuration::update_default_models(&tx, &values, true)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Called only after the supervisor owns both project/workspace leases and passes preflight.
    /// Start or resume current. `restart_limits` (Run and Retry) counts the task's attempt
    /// and time limits again from this attempt; the supervisor's own repairs keep counting.
    pub fn begin_run(
        &mut self,
        target: VersionedTask,
        token: &str,
        base: &str,
        restart_limits: bool,
    ) -> Result<Run> {
        self.begin_run_for(target, token, Some(base), restart_limits, false)
    }

    pub(crate) fn begin_run_for(
        &mut self,
        target: VersionedTask,
        token: &str,
        base: Option<&str>,
        restart_limits: bool,
        recheck: bool,
    ) -> Result<Run> {
        if recheck {
            self.require_dependency_recheck(target)?;
        }
        let task = self
            .current_task()?
            .ok_or_else(|| Error::Conflict("Queue is empty".into()))?;
        require(
            task.id == target.id && task.version == target.version,
            "Current task changed before execution",
        )?;
        require(
            task.status != "failed" || self.open_question(task.id)?.is_none(),
            "Answer the owner question before retrying",
        )?;
        let resume = matches!(task.status.as_str(), "paused" | "waiting");
        let effective =
            if resume {
                let revision: i64 = self.db.connection().query_row(
                "SELECT revision FROM attempts WHERE task_id=?1 AND state IN ('paused','waiting')",
                [task.id], |row| row.get(0))?;
                &task
                    .revisions
                    .iter()
                    .find(|r| r.number == revision)
                    .expect("attempt FK")
                    .definition
            } else {
                &task.definition().definition
            };
        // Review, validation and remediation always run with the project's current defaults.
        let definition = self.inheriting_oversight(effective)?;
        for (role, model) in ROLES.iter().zip(&definition.models) {
            let model = model.as_ref().ok_or_else(|| {
                Error::Conflict(format!("Configure {role} provider/model before running"))
            })?;
            self.validate_model(role, model)?;
        }
        let (attempt, revision, token, active_ms) = if resume {
            let (id, rev, saved, active) = self.db.connection().query_row("SELECT id,revision,execution_token,active_ms FROM attempts WHERE task_id=?1 AND state IN ('paused','waiting')", [task.id], |r| Ok((r.get(0)?,r.get(1)?,r.get::<_,String>(2)?,r.get(3)?)))?;
            self.db.resume_attempt_for(
                StartAttempt {
                    task_id: task.id,
                    expected_version: task.version,
                    execution_token: &saved,
                    now_ms: now_ms(),
                },
                recheck,
            )?;
            self.clear_resource_pause(id)?;
            // The owner may have committed on top while the attempt was paused; its own
            // change, and so its review, starts at the current HEAD. Delivery keeps its base.
            self.db.connection().execute(
                "UPDATE attempts SET base_commit=coalesce(?2,base_commit) WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM attempt_delivery WHERE attempt_id=?1 AND stage<>?3)",
                params![id, base, Stage::Work],
            )?;
            (id, rev, saved, active)
        } else {
            let id = self.db.start_attempt_with_base(
                StartAttempt {
                    task_id: task.id,
                    expected_version: task.version,
                    execution_token: token,
                    now_ms: now_ms(),
                },
                base,
                restart_limits,
                recheck,
                base.is_none(),
            )?;
            (id, task.definition().number, token.to_owned(), 0)
        };
        let pinned = task
            .revisions
            .iter()
            .find(|r| r.number == revision)
            .expect("attempt FK");
        Ok(Run {
            attempt,
            task: task.id,
            revision,
            token,
            definition,
            category: pinned.category.clone(),
            lenses: pinned.lenses.clone(),
            active_ms,
        })
    }
    /// A supervisor message about work that has already ended. It is bookkeeping: when the
    /// output budget or the storage reserve has no room, it is dropped, never a pause.
    pub(crate) fn note(&self, run: &Run, text: &str) -> Result<()> {
        match self.output(run, "system", text) {
            Err(Error::Breach(breach)) => {
                note!("note dropped ({}): {text}", breach.limit);
                Ok(())
            }
            Err(Error::Capacity(refusal)) => {
                note!("note dropped ({}): {text}", refusal.reason);
                Ok(())
            }
            other => other,
        }
    }
    /// A retry on unchanged evidence, or a repair authorized before shared tracking.
    pub(crate) fn tried_recovery(&self, task: i64, revision: i64, key: &str) -> Result<bool> {
        Ok(self.db.connection().query_row("SELECT EXISTS(SELECT 1 FROM events e JOIN attempts a ON a.id=e.attempt_id WHERE e.project_id=?1 AND e.task_id=?2 AND a.revision=?3 AND e.kind='recovery.tried' AND e.message=?4)", params![self.project_id,task,revision,key], |row| row.get(0))?)
    }
    pub(crate) fn record_tried_recovery(&self, run: &Run, key: &str) -> Result<()> {
        self.db.connection().execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES(?1,?2,?3,?4,'recovery.tried','info',?5)", params![self.project_id,run.task,run.attempt,now_ms(),key])?;
        Ok(())
    }
    pub(crate) fn pending_supervisor_repair(&self, run: &Run) -> Result<Option<String>> {
        Ok(self.db.connection().query_row(
            "SELECT supervisor_repair_prompt FROM attempts WHERE id=?1 AND execution_token=?2",
            params![run.attempt, run.token],
            |row| row.get(0),
        )?)
    }

    /// Retain the authorized plan together with its dedupe key before the worker starts.
    pub(crate) fn start_supervisor_repair(
        &mut self,
        run: &Run,
        mut progress: Progress,
        why: &str,
        key: &str,
        prompt: &str,
    ) -> Result<()> {
        progress.reserve_repair(why)?;
        self.save_decision(run, &progress, &SupervisorRepair { key, prompt })
    }

    pub(crate) fn finish_supervisor_repair(&self, run: &Run) -> Result<()> {
        require(self.db.connection().execute(
            "UPDATE attempts SET supervisor_repair_prompt=NULL WHERE id=?1 AND execution_token=?2
              AND state='running' AND supervisor_repair_prompt IS NOT NULL",
            params![run.attempt,run.token],
        )? == 1, "The attempt changed during supervisor repair")
    }

    pub fn output(&self, run: &Run, stream: &str, text: &str) -> Result<()> {
        let tx = Transaction::new_unchecked(self.db.connection(), TransactionBehavior::Immediate)?;
        if let Err(error) = reserve_output(&tx, run.attempt, text.len() as u64, 1) {
            // Keep the one-time upgraded counter even when admission is denied.
            tx.commit()?;
            return Err(error);
        }
        if let Err(error) = super::retention::admit_capacity(
            &tx,
            super::retention::measure_known_bytes(&self.db)?,
            text.len() as u64,
            1,
            0,
            0,
        ) {
            tx.commit()?;
            return Err(error);
        }
        tx.execute("INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content) SELECT ?1,coalesce(max(sequence),0)+1,?2,?3,?4 FROM attempt_output WHERE attempt_id=?1", params![run.attempt,stream,now_ms(),text])?;
        tx.commit()?;
        Ok(())
    }

    /// Appends (stream, text) rows to the attempt's output in one transaction, so output that
    /// queued while other projects held the shared database costs one disk flush, not one each.
    pub fn output_rows(&mut self, run: &Run, rows: &[(String, String)]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let measured = super::retention::measure_known_bytes(&self.db)?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Err(error) = reserve_output(
            &tx,
            run.attempt,
            rows.iter().map(|(_, text)| text.len() as u64).sum(),
            rows.len() as u64,
        ) {
            tx.commit()?;
            return Err(error);
        }
        if let Err(error) = super::retention::admit_capacity(
            &tx,
            measured,
            rows.iter().map(|(_, text)| text.len() as u64).sum(),
            rows.len() as u64,
            0,
            0,
        ) {
            tx.commit()?;
            return Err(error);
        }
        let last: i64 = tx.query_row(
            "SELECT coalesce(max(sequence),0) FROM attempt_output WHERE attempt_id=?1",
            [run.attempt],
            |r| r.get(0),
        )?;
        let now = now_ms();
        for (offset, (stream, text)) in rows.iter().enumerate() {
            tx.execute(
                "INSERT INTO attempt_output(attempt_id,sequence,stream,recorded_at_ms,content) VALUES (?1,?2,?3,?4,?5)",
                params![run.attempt, last + 1 + offset as i64, stream, now, text],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn output_cursor(&self, run: &Run) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT coalesce(max(sequence),0) FROM attempt_output WHERE attempt_id=?1",
            [run.attempt],
            |r| r.get(0),
        )?)
    }
    pub fn write_output_since(
        &self,
        run: &Run,
        cursor: i64,
        writer: &mut impl std::io::Write,
    ) -> Result<()> {
        self.write_output_range(run.attempt, (cursor, i64::MAX), writer)
    }

    pub(crate) fn write_output_range(
        &self,
        attempt: i64,
        range: (i64, i64),
        writer: &mut impl std::io::Write,
    ) -> Result<()> {
        self.visit_output_range(attempt, range, |_, content| {
            writer.write_all(content.as_bytes())?;
            Ok(())
        })
    }

    /// Keep report streams separate so stderr cannot split a stdout record.
    pub(crate) fn check_output(&self, run: &Run, range: (i64, i64)) -> Result<CheckOutput> {
        let mut output = CheckOutput::default();
        self.visit_output_range(run.attempt, range, |stream, content| {
            output.bytes += content.len() as i64;
            match stream {
                "stdout" => output.stdout.push_str(content),
                "stderr" => output.stderr.push_str(content),
                _ => {}
            }
            Ok(())
        })?;
        Ok(output)
    }

    fn visit_output_range(
        &self,
        attempt: i64,
        (start, end): (i64, i64),
        mut visit: impl FnMut(&str, &str) -> Result<()>,
    ) -> Result<()> {
        let mut query = self.db.connection().prepare(
            "SELECT stream,content FROM attempt_output WHERE attempt_id=?1 AND sequence>?2 AND sequence<=?3 ORDER BY sequence",
        )?;
        let mut rows = query.query(params![attempt, start, end])?;
        let mut read = 0;
        while let Some(row) = rows.next()? {
            let stream = row.get_ref(0)?.as_str().map_err(std::io::Error::other)?;
            let content = row.get_ref(1)?.as_str().map_err(std::io::Error::other)?;
            visit(stream, content)?;
            read += 1;
        }
        require(
            end == i64::MAX || read == end - start,
            "The captured check output range is no longer retained in full",
        )
    }

    /// The last `cap` bytes at most of the captured output range, cut on a
    /// character boundary. Rows are read newest first and never past what the cap needs.
    pub(crate) fn output_tail(
        &self,
        run: &Run,
        (start, end): (i64, i64),
        cap: usize,
    ) -> Result<String> {
        let mut query = self.db.connection().prepare(
            "SELECT content FROM attempt_output WHERE attempt_id=?1 AND sequence>?2 AND sequence<=?3 ORDER BY sequence DESC",
        )?;
        let mut rows = query.query(params![run.attempt, start, end])?;
        let (mut chunks, mut size) = (Vec::new(), 0);
        while size < cap
            && let Some(row) = rows.next()?
        {
            let chunk: String = row.get(0)?;
            size += chunk.len();
            chunks.push(chunk);
        }
        chunks.reverse();
        let text = chunks.concat();
        let mut start = text.len().saturating_sub(cap);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        Ok(text[start..].to_owned())
    }
    pub fn active_time(&self, run: &Run, active_ms: i64) -> Result<()> {
        require(self.db.connection().execute("UPDATE attempts SET active_ms=?2 WHERE id=?1 AND execution_token=?3 AND state='running' AND active_ms<=?2", params![run.attempt,active_ms,run.token])? == 1, "Runner lost ownership of attempt")
    }
    pub fn earlier_task_active_ms(&self, run: &Run) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT coalesce(sum(a.active_ms),0) FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.task_id=?1 AND a.id<>?2 AND a.number>t.counted_from",
            params![run.task, run.attempt],
            |row| row.get(0),
        )?)
    }
    pub fn request_pause(&mut self, target: VersionedTask) -> Result<()> {
        self.request_pause_for(Some(target), None).map(drop)
    }
    /// Persist the owner's final control before signalling the runner. The runner completes
    /// this request under its workspace lease even if the requesting process disappears.
    pub fn request_control(
        &mut self,
        target: VersionedTask,
        action: Action,
        reason: &str,
    ) -> Result<()> {
        let stored = match action {
            Action::Stop => ("stop", Intervention::Stop),
            Action::Restart => ("stop", Intervention::Restart),
            Action::MarkDone => ("done", Intervention::MarkDone),
            _ => return Err(Error::Conflict("Invalid control action".into())),
        };
        self.request_pause_for(Some(target), Some((stored, reason)))
            .map(drop)
    }
    pub(crate) fn request_current_pause(&mut self) -> Result<PauseRequest> {
        self.request_pause_for(None, None)
    }

    fn request_pause_for(
        &mut self,
        target: Option<VersionedTask>,
        control: Option<((&str, Intervention), &str)>,
    ) -> Result<PauseRequest> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<(i64, String, Option<String>, Option<i64>)> = tx
            .query_row(
                "SELECT id,status,wait_reason,latest_attempt_id FROM current_tasks
             WHERE project_id=?1 AND (?2 IS NULL OR (id=?2 AND row_version=?3))",
                params![
                    self.project_id,
                    target.map(|task| task.id),
                    target.map(|task| task.version)
                ],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (id, status, wait_reason, latest) = match current {
            Some((id, status, wait_reason, latest)) => (Some(id), status, wait_reason, latest),
            None if target.is_none() => (None, String::new(), None, None),
            None => {
                return Err(Error::Conflict(
                    "Current task changed; refresh before pausing".into(),
                ));
            }
        };
        let session: Option<(i64, String, bool, bool)> = tx
            .query_row(
                "SELECT generation,state,coalesce(observer_enabled,0),
                     state='paused' AND reason LIKE 'Pause requested;%'
                 FROM execution_sessions WHERE project_id=?1",
                [self.project_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        // Repeating a Pause that is still pending changes nothing.
        let pending = session.as_ref().is_some_and(|session| session.3);
        let active = session.as_ref().is_some_and(|(_, state, observes, _)| {
            *observes || matches!(state.as_str(), "running" | "waiting" | "resume_requested")
        });
        let attempt = if matches!(status.as_str(), "running" | "waiting") {
            latest
        } else {
            None
        };
        require(
            attempt.is_some() || active,
            "Only an active current or queue handoff can pause",
        )?;
        if let Some(((action, _), control_reason)) = control {
            require(
                lifecycle::State::of(&status, wait_reason.as_deref()) == lifecycle::State::Running
                    && attempt.is_some(),
                "Only a running task can defer a control",
            )?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT state FROM pending_controls WHERE project_id=?1",
                    [self.project_id],
                    |r| r.get(0),
                )
                .optional()?;
            require(
                existing.as_deref() != Some("requested"),
                "A Stop or Mark done is already pending",
            )?;
            tx.execute("INSERT INTO pending_controls(project_id,task_id,attempt_id,action,reason,actor_kind,actor,state) VALUES (?1,?2,?3,?4,?5,?6,?7,'requested') ON CONFLICT(project_id) DO UPDATE SET task_id=excluded.task_id,attempt_id=excluded.attempt_id,action=excluded.action,reason=excluded.reason,actor_kind=excluded.actor_kind,actor=excluded.actor,state='requested',stash=NULL,stash_checked=0,completed_version=NULL",
                params![self.project_id,id,attempt,action,control_reason,self.actor.kind.as_str(),self.actor.name])?;
        }
        let reason = if attempt.is_some() {
            "Pause requested; stopping worker"
        } else {
            "Pause requested; no later task will start"
        };
        if let Some(id) = id {
            tx.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'runner.pause','info',?5)", params![self.project_id,id,attempt,now_ms(),reason])?;
        }
        tx.execute("UPDATE execution_sessions SET state='paused',reason=?2,updated_at_ms=?3 WHERE project_id=?1", params![self.project_id,reason,now_ms()])?;
        super::session::revoke_observer(&tx, self.project_id, None)?;
        let intervention = control.map(|((_, intervention), _)| intervention);
        if let Some(id) = id
            && (intervention.is_some() || !pending)
        {
            interventions::record(
                &tx,
                self.project_id,
                id,
                &self.actor,
                intervention.unwrap_or(Intervention::Pause),
            )?;
        }
        tx.commit()?;
        Ok(PauseRequest {
            task: id,
            generation: session.map(|(generation, ..)| generation),
        })
    }
    pub fn control_cursor(&self, run: &Run) -> Result<i64> {
        self.pause_cursor(run.attempt)
    }
    pub fn pause_cursor(&self, attempt: i64) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT coalesce(max(id),0) FROM events WHERE attempt_id=?1 AND kind='runner.pause'",
            [attempt],
            |r| r.get(0),
        )?)
    }
    /// A single worker-stop transition after this reset's pause request is the
    /// only version change reset may adopt from its original caller.
    pub fn verified_pause_after(&self, attempt: i64, pause_cursor: i64) -> Result<bool> {
        let paused: bool = self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE attempt_id=?1 AND kind='attempt.paused' AND id>?2)",
            params![attempt,pause_cursor], |row| row.get(0))?;
        Ok(paused && self.supervisor_released(attempt)?)
    }
    pub fn open_question(&self, task: i64) -> Result<Option<(i64, String)>> {
        Ok(self.db.connection().query_row("SELECT q.id,q.prompt FROM questions q JOIN attempts a ON a.id=q.attempt_id WHERE a.project_id=?1 AND a.task_id=?2 AND q.state='open' ORDER BY q.id DESC LIMIT 1", params![self.project_id,task], |r| Ok((r.get(0)?,r.get(1)?))).optional()?)
    }
    /// Park the attempt until the provider accepts work again. A named reset time is
    /// honoured (plus a minute of margin); otherwise back off 1, 2, 4, then every 8 minutes.
    /// Limits never fail the task or spend its budget.
    pub fn rate_wait(&mut self, run: &Run, reset_at_ms: Option<i64>) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        let waits: i64 = tx.query_row(
            "SELECT rate_waits FROM attempts WHERE id=?1",
            [run.attempt],
            |r| r.get(0),
        )?;
        let resume_at = match reset_at_ms {
            Some(at) => at.max(now) + 60_000,
            None => now + 60_000 * (1 << waits.min(3)),
        };
        let until = crate::clock::format_local(resume_at, now);
        let message = match reset_at_ms {
            Some(_) => {
                format!("Provider usage limit; resumes {until} with the same attempt and session")
            }
            None => {
                format!("Provider rate limited; retrying {until} with the same attempt and session")
            }
        };
        require(tx.execute("UPDATE attempts SET state='waiting',wait_reason='rate_limit',waiting_since_ms=?2,resume_at_ms=?5,rate_waits=min(rate_waits+1,3),report=?3 WHERE id=?1 AND execution_token=?4 AND state='running'",params![run.attempt,now,message,run.token,resume_at])?==1,"Attempt ownership lost during rate-limit wait")?;
        close_unfinished(&tx, run.attempt, Some(now), &message, "failed")?;
        tx.execute(
            "UPDATE tasks SET row_version=row_version+1,updated_at_ms=?2 WHERE id=?1",
            params![run.task, now],
        )?;
        tx.execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             VALUES (?1,?2,?3,?4,'attempt.waiting','info',?5)",
            params![self.project_id, run.task, run.attempt, now, message],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// The owner chose to run now: a provider-limit wait on the current task ends early so the
    /// provider is asked again. A limit that still holds records a fresh wait.
    pub fn end_limit_wait(&mut self) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        let ended = tx
            .query_row(
                "SELECT a.id,a.task_id FROM attempts a JOIN current_tasks t ON t.latest_attempt_id=a.id
                 WHERE t.project_id=?1 AND a.state='waiting' AND a.wait_reason='rate_limit' AND a.resume_at_ms>?2",
                params![self.project_id, now],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        if let Some((attempt, task)) = ended {
            tx.execute(
                "UPDATE attempts SET resume_at_ms=?2, waiting_since_ms=min(waiting_since_ms,?2) WHERE id=?1",
                params![attempt, now],
            )?;
            tx.execute(
                "UPDATE tasks SET row_version=row_version+1,updated_at_ms=?2 WHERE id=?1",
                params![task, now],
            )?;
            tx.execute(
                "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
                 VALUES (?1,?2,?3,?4,'attempt.wait_ended','info','Owner resumed before the provider reset; asking the provider again')",
                params![self.project_id, task, attempt, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Provider-limit waits since the last completed provider turn (capped at 3).
    pub fn rate_waits(&self, run: &Run) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT rate_waits FROM attempts WHERE id=?1 AND execution_token=?2",
            params![run.attempt, run.token],
            |row| row.get(0),
        )?)
    }
    pub fn answer(&mut self, target: VersionedTask, answer: &str) -> Result<()> {
        require(!answer.trim().is_empty(), "An answer is required")?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(&tx, self.project_id, target, Action::Answer)?;
        require(tx.execute("UPDATE questions SET state='answered',answer=?4,answered_by=?5,resolved_at_ms=?6 WHERE state='open' AND attempt_id IN (SELECT latest_attempt_id FROM current_tasks WHERE project_id=?1 AND id=?2 AND row_version=?3)", params![self.project_id,target.id,target.version,answer,self.actor.name,now_ms()])? > 0, "Question changed or task is not current")?;
        bump(&tx, target, now_ms())?;
        event(
            &tx,
            self.project_id,
            target.id,
            now_ms(),
            "question.answered",
            "Answer saved; the task continues",
        )?;
        interventions::record(
            &tx,
            self.project_id,
            target.id,
            &self.actor,
            Intervention::Answer,
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn answers(&self, run: &Run) -> Result<String> {
        Ok(self.db.connection().prepare("SELECT prompt || char(10) || answer FROM questions WHERE attempt_id=?1 AND state='answered' ORDER BY id")?.query_map([run.attempt], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?.join("\n"))
    }
    pub fn start_ai_step(
        &mut self,
        run: &Run,
        role: &str,
        model: &ModelConfig,
        scope: &str,
        nudge: bool,
        template: &TemplateHash,
    ) -> Result<Step> {
        let opening = if nudge {
            Opening::Nudge
        } else {
            Opening::Continuing
        };
        self.begin_ai_step(run, role, model, scope, opening, template)
    }
    /// A step that starts a provider session of its own, never resuming an earlier one: a
    /// specialist review is independent of every other review.
    pub fn start_independent_step(
        &mut self,
        run: &Run,
        role: &str,
        model: &ModelConfig,
        scope: &str,
        template: &TemplateHash,
    ) -> Result<Step> {
        self.begin_ai_step(run, role, model, scope, Opening::Independent, template)
    }
    fn begin_ai_step(
        &mut self,
        run: &Run,
        role: &str,
        model: &ModelConfig,
        scope: &str,
        opening: Opening,
        template: &TemplateHash,
    ) -> Result<Step> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if role == "execution" {
            // An interrupted provider may have saved a prompt before emitting any
            // receipt. Retry ambiguous input in a fresh session, including restored context.
            tx.execute(
                "UPDATE ai_sessions SET state='closed'
                 WHERE task_id=?1 AND role='execution' AND state='open'
                   AND EXISTS(SELECT 1 FROM attempt_steps s WHERE s.session_id=ai_sessions.id
                     AND (s.discussion_context='offered' OR EXISTS(
                       SELECT 1 FROM discussion_requests r
                       WHERE r.offered_step=s.id AND r.delivered_at_ms IS NULL)))",
                [run.task],
            )?;
        }
        let previous: Option<(i64, Option<String>)> = if opening == Opening::Independent {
            None
        } else {
            tx.query_row("SELECT s.id,s.provider_session_id FROM ai_sessions s JOIN attempt_steps p ON p.session_id=s.id WHERE s.project_id=?1 AND s.task_id=?2 AND s.role=?3 AND s.provider=?4 AND s.provider_scope=?5 AND s.state='open' AND p.model=?6 AND p.effort IS ?7 ORDER BY p.id DESC LIMIT 1", params![self.project_id,run.task,role,model.provider,scope,model.model,model.effort], |r| Ok((r.get(0)?,r.get(1)?))).optional()?
        };
        let (session, provider_session) = if let Some(saved) = previous {
            saved
        } else {
            tx.execute("INSERT INTO ai_sessions(project_id,task_id,role,provider,provider_scope,state,created_at_ms,last_used_at_ms) VALUES (?1,?2,?3,?4,?5,'open',?6,?6)", params![self.project_id,run.task,role,model.provider,scope,now_ms()])?;
            (tx.last_insert_rowid(), None)
        };
        tx.execute(
            "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,
                session_id,provider,model,effort,invocation,started_at_ms,ktask_version,prompt_hash,
                workflow_phase,workflow_event_id)
             SELECT ?1,?2,?3,?4,coalesce(max(ordinal),0)+1,?5,'running',?6,?7,?8,?9,?10,?11,?12,?13,
                CASE WHEN ?5='execution' AND EXISTS(
                    SELECT 1 FROM attempts WHERE id=?1 AND supervisor_repair_prompt IS NOT NULL
                ) THEN 'fix' ELSE (SELECT phase FROM attempt_progress WHERE attempt_id=?1) END,
                (SELECT id FROM events WHERE attempt_id=?1
                    AND kind IN ('workflow.progress','workflow.recheck') ORDER BY id DESC LIMIT 1)
             FROM attempt_steps WHERE attempt_id=?1",
            params![
                run.attempt,
                self.project_id,
                run.task,
                run.revision,
                role,
                session,
                model.provider,
                model.model,
                model.effort,
                if opening == Opening::Nudge {
                    "nudge"
                } else if provider_session.is_some() {
                    "resume"
                } else {
                    "start"
                },
                now_ms(),
                KTASK_VERSION,
                template.as_str()
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute("INSERT INTO model_calls(project_id,task_id,revision,step_id,session_id,role,provider,model,effort,request_key,state,started_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'running',?11)", params![self.project_id,run.task,run.revision,id,session,role,model.provider,model.model,model.effort,format!("{}:{id}",run.token),now_ms()])?;
        tx.commit()?;
        Ok(Step {
            id,
            session: Some(session),
            provider_session,
        })
    }
    pub fn record_session(&self, step: &Step, session: &str) -> Result<()> {
        require(
            !session.trim().is_empty(),
            "Provider emitted an empty session ID",
        )?;
        self.db.connection().execute(
            "UPDATE ai_sessions SET provider_session_id=?2,last_used_at_ms=?3 WHERE id=?1",
            params![step.session, session, now_ms()],
        )?;
        Ok(())
    }
    /// This step's share of a provider session's running totals: what the steps since the
    /// session started recorded is subtracted. A step that starts a new provider session
    /// reports its own usage; totals below the earlier steps mean the provider restarted.
    pub fn step_share(&self, step: &Step, totals: TokenUsage) -> Result<TokenUsage> {
        if step.provider_session.is_none() {
            return Ok(totals);
        }
        let earlier: (i64, i64, i64, i64) = self.db.connection().query_row(
            "SELECT coalesce(sum(coalesce(m.input_tokens,0)+coalesce(m.cache_read_tokens,0)+coalesce(m.cache_write_tokens,0)),0),
                    coalesce(sum(m.cache_read_tokens),0), coalesce(sum(m.cache_write_tokens),0), coalesce(sum(m.output_tokens),0)
             FROM model_calls m WHERE m.session_id=?1 AND m.step_id<?2
             AND m.step_id>=(SELECT coalesce(max(id),0) FROM attempt_steps WHERE session_id=?1 AND invocation='start' AND id<?2)",
            params![step.session, step.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let share = |now: Option<i64>, before: i64| now.map(|n| n - before);
        let (total, read, write, output) = (
            share(totals.total_input(), earlier.0),
            share(totals.cache_read_tokens, earlier.1),
            share(totals.cache_write_tokens, earlier.2),
            share(totals.output_tokens, earlier.3),
        );
        if step.session.is_none()
            || [total, read, write, output]
                .into_iter()
                .flatten()
                .any(|n| n < 0)
        {
            return Ok(totals);
        }
        TokenUsage::from_inclusive(total, read, write, output).or_else(|_| Ok(totals))
    }
    /// Totals so far for this step; providers that report per step resend running totals.
    pub fn record_usage(
        &self,
        step: &Step,
        usage: &TokenUsage,
        cost_microusd: Option<i64>,
    ) -> Result<()> {
        self.db.connection().execute("UPDATE model_calls SET input_tokens=?2,cache_read_tokens=?3,cache_write_tokens=?4,output_tokens=?5,cost_microusd=coalesce(?6,cost_microusd) WHERE step_id=?1", params![step.id,usage.input_tokens,usage.cache_read_tokens,usage.cache_write_tokens,usage.output_tokens,cost_microusd])?;
        Ok(())
    }
    pub fn start_check(&self, run: &Run, check: &Check) -> Result<Step> {
        self.start_check_at(run, check, None)
    }
    pub(crate) fn start_check_at(
        &self,
        run: &Run,
        check: &Check,
        repeat: Option<super::repeat_checks::RepeatCheck>,
    ) -> Result<Step> {
        self.db.connection().execute(
            "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,
                project_check_id,check_name,command,working_directory,timeout_ms,started_at_ms,report_required,
                workflow_phase,workflow_event_id,repeat_check_after_step,repeat_check_run,ktask_version)
             SELECT ?1,?2,?3,?4,coalesce(max(ordinal),0)+1,'check','running',?5,?6,?7,?8,?9,?10,?11,
                (SELECT phase FROM attempt_progress WHERE attempt_id=?1),
                (SELECT id FROM events WHERE attempt_id=?1
                    AND kind IN ('workflow.progress','workflow.recheck') ORDER BY id DESC LIMIT 1),
                ?12,?13,?14
             FROM attempt_steps WHERE attempt_id=?1",
            params![
                run.attempt,
                self.project_id,
                run.task,
                run.revision,
                check.id,
                check.name,
                check.command,
                check.directory,
                check.timeout_ms,
                now_ms(),
                check.report_required,
                repeat.map(|position| position.after_step),
                repeat.map(|position| position.run_number),
                KTASK_VERSION,
            ],
        )?;
        Ok(Step {
            id: self.db.connection().last_insert_rowid(),
            session: None,
            provider_session: None,
        })
    }
    pub(crate) fn reuse_check(
        &self,
        run: &Run,
        check: &Check,
        (tree, review_base): (&str, Option<&str>),
        state_dir: &Path,
    ) -> Result<Option<ReusedCheck>> {
        // Retention cannot mark the transcript for deletion between finding it and
        // recording the reference that protects it.
        let tx = Transaction::new_unchecked(self.db.connection(), TransactionBehavior::Immediate)?;
        let source = tx.query_row(
            "SELECT s.id,s.attempt_id,a.relative_path,s.passed_count,s.failed_count,s.ignored_count,s.check_report
             FROM attempt_steps s JOIN artifacts a ON a.attempt_id=s.attempt_id
               AND a.relative_path='evidence/attempt-'||s.attempt_id||'/step-'||s.id||'.log'
               AND a.source_tree=s.source_tree
               AND a.pruned_at_ms IS NULL AND a.pruning_requested_at_ms IS NULL
             WHERE s.id=(SELECT id FROM attempt_steps
                 WHERE project_id=?1 AND source_tree=?2 AND command=?3 AND working_directory=?4
                   AND role='check' AND reused_from_step_id IS NULL AND state IN ('succeeded','failed')
                 ORDER BY id DESC LIMIT 1)
               AND s.state='succeeded' AND s.exit_code=0 AND coalesce(s.failed_count,0)=0
               AND s.check_report IS NOT NULL AND s.report_required=?5
               AND (json_extract(s.check_report,'$.check') IS NULL OR s.check_name=?6)
               AND (?5=0 OR (json_extract(s.check_report,'$.version')=1 AND json_extract(s.check_report,'$.complete')=1))",
            params![self.project_id, tree, check.command, check.directory, check.report_required, check.name],
            |r| {
                let relative: String = r.get(2)?;
                let Some(transcript) = super::queries::retained_artifact_path(state_dir, &relative)
                    .filter(|path| path.is_file())
                else {
                    return Ok(None);
                };
                let counts = match r.get::<_, Option<i64>>(3)? {
                    Some(passed) => Some(CheckCounts {
                        passed,
                        failed: r.get(4)?,
                        ignored: r.get(5)?,
                    }),
                    None => None,
                };
                Ok(Some(ReusedCheck {
                    step: r.get(0)?,
                    attempt: r.get(1)?,
                    transcript,
                    counts,
                    check_report: CheckReport::decode(r.get(6)?)?,
                }))
            },
        ).optional()?.flatten();
        let Some(source) = source else {
            return Ok(None);
        };
        if source.check_report.blocks()
            || (source.check_report.version.is_some() && !source.check_report.complete)
            || review_base.is_some_and(|base| !source.check_report.matches_review_base(base))
        {
            return Ok(None);
        }
        if review_base.is_some() && source.attempt != run.attempt {
            for (suite, _) in source.check_report.review_suites() {
                if let Some(name) = suite.review_artifact()
                    && self
                        .check_artifact(state_dir, (source.attempt, source.step), tree, name)?
                        .is_none()
                {
                    return Ok(None);
                }
            }
        }
        let report = format!(
            "Reused passing check from attempt #{} step #{} · transcript: {}",
            source.attempt,
            source.step,
            source.transcript.display()
        );
        let encoded = serde_json::to_string(&source.check_report).map_err(std::io::Error::other)?;
        require(tx.execute(
            "INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,project_check_id,check_name,command,working_directory,timeout_ms,source_tree,reused_from_step_id,exit_code,passed_count,failed_count,ignored_count,started_at_ms,finished_at_ms,report,report_required,check_report,ktask_version,workflow_phase,workflow_event_id)
             SELECT id,project_id,task_id,revision,(SELECT coalesce(max(ordinal),0)+1 FROM attempt_steps WHERE attempt_id=?1),
                    'check','succeeded',?2,?3,?4,?5,?6,?7,?8,0,?9,?10,?11,?12,?12,?13,?15,?16,?17,
                    (SELECT phase FROM attempt_progress WHERE attempt_id=?1),
                    (SELECT id FROM events WHERE attempt_id=?1
                        AND kind IN ('workflow.progress','workflow.recheck') ORDER BY id DESC LIMIT 1)
             FROM attempts WHERE id=?1 AND execution_token=?14 AND state='running'",
            params![run.attempt,check.id,check.name,check.command,check.directory,check.timeout_ms,tree,source.step,source.counts.map(|c|c.passed),source.counts.map(|c|c.failed),source.counts.map(|c|c.ignored),now_ms(),report,run.token,check.report_required,encoded,KTASK_VERSION],
        )? == 1, "Runner lost ownership before recording the reused check")?;
        tx.commit()?;
        Ok(Some(source))
    }
    pub fn record_check_tree(&self, step: &Step, tree: &str) -> Result<()> {
        require(self.db.connection().execute("UPDATE attempt_steps SET source_tree=?2 WHERE id=?1 AND role='check' AND state IN ('succeeded','failed')", params![step.id,tree])? == 1, "Check result changed before recording its source tree")
    }
    /// A check's verdict, exit status and test counts are recorded together, once.
    pub fn finish_check(
        &self,
        step: &Step,
        passed: bool,
        report: &str,
        exit: Option<i32>,
        counts: Option<CheckCounts>,
    ) -> Result<()> {
        save_check_result(
            self.db.connection(),
            step,
            CheckResult {
                passed,
                report,
                exit,
                counts,
                check_report: None,
            },
            None,
        )
    }

    /// The verdict and its output bounds become durable together before publication.
    pub(crate) fn finish_check_with_output(
        &self,
        step: &Step,
        result: CheckResult<'_>,
        (relative, tree): (&str, &str),
        ((start, end), bytes): ((i64, i64), Option<i64>),
        verified_tree: bool,
    ) -> Result<()> {
        let tx = Transaction::new_unchecked(self.db.connection(), TransactionBehavior::Immediate)?;
        let exited = result.exit.is_some();
        save_check_result(&tx, step, result, verified_tree.then_some(tree))?;
        if exited {
            tx.execute(
                "INSERT INTO pending_transcripts(step_id,attempt_id,relative_path,source_tree,output_start,output_end,output_bytes)
                 SELECT id,attempt_id,?2,?3,?4,?5,?6 FROM attempt_steps WHERE id=?1",
                params![step.id, relative, tree, start, end, bytes],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The recorded result of this check on this source whose transcript is not archived.
    pub(crate) fn pending_transcript(
        &self,
        run: &Run,
        check: &Check,
        tree: &str,
    ) -> Result<Option<PendingTranscript>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT p.step_id,p.relative_path,p.output_start,p.output_end,s.state,coalesce(s.report,''),p.output_bytes,s.check_report
                 FROM pending_transcripts p JOIN attempt_steps s ON s.id=p.step_id
                 WHERE p.attempt_id=?1 AND p.source_tree=?2 AND s.source_tree=p.source_tree AND s.project_check_id=?3 AND s.check_name=?4
                   AND s.command=?5 AND s.working_directory=?6 AND s.timeout_ms=?7 AND s.report_required=?8
                   AND s.state IN ('succeeded','failed') ORDER BY p.step_id DESC LIMIT 1",
                params![run.attempt, tree, check.id, check.name, check.command, check.directory, check.timeout_ms, check.report_required],
                |r| {
                    Ok(PendingTranscript {
                        step: r.get(0)?,
                        relative: r.get(1)?,
                        output: (r.get(2)?, r.get(3)?),
                        bytes: r.get(6)?,
                        passed: r.get::<_, String>(4)? == "succeeded",
                        report: r.get(5)?,
                        check_report: r.get::<_, Option<String>>(7)?.map(CheckReport::decode).transpose()?,
                    })
                },
            )
            .optional()?)
    }

    /// An ended attempt can archive its original output without using its verdict for new work.
    pub(crate) fn transcript_recovery_cursor(&self) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT transcript_recovery_cursor FROM projects WHERE id=?1",
            [self.project_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn advance_transcript_recovery(&self, cursor: i64, step: i64) -> Result<bool> {
        Ok(self.db.connection().execute(
            "UPDATE projects SET transcript_recovery_cursor=?3 WHERE id=?1 AND transcript_recovery_cursor=?2",
            params![self.project_id, cursor, step],
        )? == 1)
    }

    pub(crate) fn transcript_deferred(&self, step: i64, reason: &str) -> Result<()> {
        self.db.connection().execute(
            "UPDATE pending_transcripts SET reason=?2 WHERE step_id=?1",
            params![step, reason],
        )?;
        Ok(())
    }

    pub(crate) fn transcript_file_limit(&self, attempt: i64) -> Result<u64> {
        super::resource_breach::effective_limit(
            self.db.connection(),
            attempt,
            Limit::ArtifactFileBytes,
        )
    }

    /// Measure legacy output using row metadata. Charge every byte, and at least
    /// one unit for an empty row, so large or empty rows cannot escape the allowance.
    pub(crate) fn size_legacy_transcript(
        &self,
        log: &DeferredCheckLog,
        budget: u64,
        mut interrupted: impl FnMut() -> bool,
    ) -> Result<Option<TranscriptSizePage>> {
        let (start, end) = log.output;
        let mut sizing = log.sizing;
        let db = self.db.connection();
        let mut spent = 0;
        let mut total = (start == end).then_some(0);
        if total.is_none() {
            let mut next = sizing.sequence.unwrap_or(start + 1);
            let mut query = db.prepare(
                "SELECT sequence,octet_length(content) FROM attempt_output
                 WHERE attempt_id=?1 AND sequence>=?2 AND sequence<=?3 ORDER BY sequence",
            )?;
            let mut rows = query.query(params![log.attempt, next, end])?;
            while spent < budget && !interrupted() {
                let row = rows.next()?.ok_or_else(|| {
                    Error::Conflict("Retained transcript output is incomplete".into())
                })?;
                let sequence: i64 = row.get(0)?;
                let size: i64 = row.get(1)?;
                require(
                    sequence == next && size >= sizing.row_bytes,
                    "Retained transcript output is incomplete",
                )?;
                let remaining = (size - sizing.row_bytes) as u64;
                let consumed = remaining.min(budget - spent);
                spent += consumed.max(1);
                sizing.bytes += consumed as i64;
                if consumed < remaining {
                    sizing.sequence = Some(sequence);
                    sizing.row_bytes += consumed as i64;
                    break;
                }
                if sequence == end {
                    total = Some(sizing.bytes);
                    sizing.sequence = None;
                    sizing.row_bytes = 0;
                    break;
                }
                next = sequence + 1;
                sizing.sequence = Some(next);
                sizing.row_bytes = 0;
            }
        }
        let updated = db.execute(
            "UPDATE pending_transcripts SET output_bytes=?2,sizing_sequence=?3,sizing_row_bytes=?4,sizing_bytes=?5
             WHERE step_id=?1 AND output_bytes IS NULL AND sizing_sequence IS ?6 AND sizing_row_bytes=?7 AND sizing_bytes=?8",
            params![log.step, total, sizing.sequence, sizing.row_bytes, sizing.bytes,
                log.sizing.sequence, log.sizing.row_bytes, log.sizing.bytes],
        )?;
        Ok((updated == 1).then_some(TranscriptSizePage {
            spent,
            bytes: total,
        }))
    }

    /// List by step for a restartable, project-local sweep.
    pub(crate) fn deferred_check_logs(&self, after: i64) -> Result<Vec<DeferredCheckLog>> {
        Ok(self
            .db
            .connection()
            .prepare(
                "SELECT p.step_id,p.attempt_id,a.execution_token,s.check_name,p.relative_path,
                    p.source_tree,p.output_start,p.output_end,p.output_bytes,
                    p.sizing_sequence,p.sizing_row_bytes,p.sizing_bytes
             FROM pending_transcripts p JOIN attempts a ON a.id=p.attempt_id
             JOIN attempt_steps s ON s.id=p.step_id
             WHERE a.project_id=?1 AND p.step_id>?2 AND a.state NOT IN ('running','waiting','paused')
               AND s.state IN ('succeeded','failed')
               AND NOT EXISTS(SELECT 1 FROM evidence_cleanup_admissions WHERE attempt_id=a.id)
             ORDER BY p.step_id LIMIT 16",
            )?
            .query_map(params![self.project_id, after], |row| {
                Ok(DeferredCheckLog {
                    step: row.get(0)?,
                    attempt: row.get(1)?,
                    token: row.get(2)?,
                    name: row.get(3)?,
                    relative: row.get(4)?,
                    tree: row.get(5)?,
                    output: (row.get(6)?, row.get(7)?),
                    bytes: row.get(8)?,
                    sizing: TranscriptSizing {
                        sequence: row.get(9)?,
                        row_bytes: row.get(10)?,
                        bytes: row.get(11)?,
                    },
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub(crate) fn settle_transcript(&self, step: i64) -> Result<()> {
        self.db
            .connection()
            .execute("DELETE FROM pending_transcripts WHERE step_id=?1", [step])?;
        Ok(())
    }
    pub fn previous_check_counts(&self, run: &Run, check: i64) -> Result<Option<CheckCounts>> {
        self.db
            .connection()
            .query_row(
                "SELECT s.passed_count,s.failed_count,s.ignored_count FROM attempt_steps s
             WHERE s.attempt_id=(SELECT previous.id FROM attempts previous
               WHERE previous.project_id=?1 AND previous.state='succeeded'
                 AND previous.head_commit=(SELECT base_commit FROM attempts WHERE id=?2)
               ORDER BY previous.id DESC LIMIT 1)
               AND s.project_check_id=?3 AND s.role='check' AND s.state='succeeded' AND s.check_report IS NOT NULL
               ORDER BY s.id DESC LIMIT 1",
                params![self.project_id, run.attempt, check],
                |r| {
                    Ok(match r.get::<_, Option<i64>>(0)? {
                        Some(passed) => Some(CheckCounts {
                            passed,
                            failed: r.get(1)?,
                            ignored: r.get(2)?,
                        }),
                        None => None,
                    })
                },
            )
            .optional()
            .map(Option::flatten)
            .map_err(Into::into)
    }
    pub fn check_regressions(&self, run: &Run) -> Result<Vec<String>> {
        let mut regressions = Vec::new();
        for check in self.checks()? {
            let current = self
                .db
                .connection()
                .query_row(
                    "SELECT passed_count,failed_count,ignored_count FROM attempt_steps
                 WHERE attempt_id=?1 AND project_check_id=?2 AND state='succeeded'
                 ORDER BY id DESC LIMIT 1",
                    params![run.attempt, check.id],
                    |r| {
                        Ok(match r.get::<_, Option<i64>>(0)? {
                            Some(passed) => Some(CheckCounts {
                                passed,
                                failed: r.get(1)?,
                                ignored: r.get(2)?,
                            }),
                            None => None,
                        })
                    },
                )
                .optional()?
                .flatten();
            if let Some(previous) = self.previous_check_counts(run, check.id)? {
                let Some(current) = current else {
                    regressions.push(format!(
                        "Supervisor check {} reported no test counts; previous checkpoint recorded {} passed, {} failed, {} ignored, so test coverage cannot be validated",
                        check.name, previous.passed, previous.failed, previous.ignored
                    ));
                    continue;
                };
                if current.passed < previous.passed {
                    regressions.push(format!(
                        "Supervisor check {} passed tests dropped from {} at the previous checkpoint to {}",
                        check.name, previous.passed, current.passed
                    ));
                }
                if current.ignored > previous.ignored {
                    regressions.push(format!(
                        "Supervisor check {} ignored tests rose from {} at the previous checkpoint to {}",
                        check.name, previous.ignored, current.ignored
                    ));
                }
            }
        }
        Ok(regressions)
    }
    pub fn finish_step(&mut self, step: &Step, success: bool, report: &str) -> Result<()> {
        let state = if success { "succeeded" } else { "failed" };
        self.complete_step(step, state, state, report, None, None)
    }
    pub(crate) fn interrupt_step(&mut self, step: &Step, report: &str) -> Result<()> {
        self.complete_step(step, "interrupted", "interrupted", report, None, None)
    }
    pub(crate) fn finish_assessment(
        &mut self,
        step: &Step,
        needs_work: bool,
        report: &str,
        note: Option<AssessmentNote<'_>>,
    ) -> Result<()> {
        self.complete_step(
            step,
            if needs_work {
                "changes_requested"
            } else {
                "succeeded"
            },
            "succeeded",
            report,
            None,
            note,
        )
    }
    pub(crate) fn finish_supervisor_repair_assessment(
        &mut self,
        step: &Step,
        prompt: &str,
        report: &str,
        preparation_tree: Option<&str>,
    ) -> Result<()> {
        self.complete_step(
            step,
            "succeeded",
            "succeeded",
            report,
            Some((prompt, preparation_tree)),
            None,
        )
    }

    pub(crate) fn has_preparation_repair_tree(
        &self,
        run: &Run,
        identity: Option<&str>,
    ) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE attempt_id=?1 AND project_id=?2
                 AND kind='recovery.preparation_tree' AND (?3 IS NULL OR message=?3))",
            params![run.attempt, self.project_id, identity],
            |row| row.get(0),
        )?)
    }

    fn complete_step(
        &mut self,
        step: &Step,
        state: &str,
        call_state: &str,
        report: &str,
        supervisor_repair: Option<(&str, Option<&str>)>,
        note: Option<AssessmentNote<'_>>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((prompt, preparation_tree)) = supervisor_repair {
            require(
                tx.execute(
                    "UPDATE attempts SET supervisor_repair_prompt=NULL WHERE state='running'
                  AND supervisor_repair_prompt=?2
                  AND id=(SELECT attempt_id FROM attempt_steps WHERE id=?1 AND state='running')",
                    params![step.id, prompt],
                )? == 1,
                "The authorized supervisor repair changed before its worker finished",
            )?;
            if let Some(identity) = preparation_tree {
                tx.execute(
                    "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
                     SELECT project_id,task_id,attempt_id,?2,'recovery.preparation_tree','info',?3
                     FROM attempt_steps WHERE id=?1",
                    params![step.id, now_ms(), identity],
                )?;
            }
        }
        let review_summary = match note {
            Some(AssessmentNote::Review(summary)) => Some(summary),
            Some(AssessmentNote::Direction { round, direction }) => {
                super::direction::record(&tx, step.id, round, direction)?;
                None
            }
            Some(AssessmentNote::Repair { claim, summary }) => {
                super::repair_round::finish_worker(&tx, step, claim, summary)?;
                None
            }
            None => None,
        };
        tx.execute("UPDATE attempt_steps SET state=?2,report=?3,finished_at_ms=?4,repair_summary=?5 WHERE id=?1 AND state='running'", params![step.id,state,report,now_ms(),review_summary])?;
        let success = call_state == "succeeded";
        tx.execute("UPDATE model_calls SET state=?2,finished_at_ms=?3,error=?4 WHERE step_id=?1 AND state='running'", params![step.id,call_state,now_ms(),if success {None} else {Some(report)}])?;
        if success {
            // A completed provider turn ends the provider-limit streak.
            tx.execute("UPDATE attempts SET rate_waits=0 WHERE id=(SELECT attempt_id FROM attempt_steps WHERE id=?1 AND role<>'check')", [step.id])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn criterion(
        &self,
        run: &Run,
        step: &Step,
        ordinal: i64,
        passed: bool,
        evidence: &str,
    ) -> Result<()> {
        self.db.connection().execute("INSERT INTO criterion_results(step_id,task_id,revision,criterion_ordinal,state,evidence) VALUES (?1,?2,?3,?4,?5,?6)", params![step.id,run.task,run.revision,ordinal,if passed {"passed"} else {"needs_work"},evidence])?;
        Ok(())
    }
    /// Finalize only after descendants are stopped/reaped and owned scratch is cleaned.
    pub fn finish_run(
        &mut self,
        run: &Run,
        state: &str,
        category: Option<&str>,
        report: &str,
        head: Option<&str>,
    ) -> Result<()> {
        self.finish_run_with_handoff(run, state, category, report, head, ObserverStop::RETAINED)
    }

    pub(crate) fn finish_run_with_handoff(
        &mut self,
        run: &Run,
        state: &str,
        category: Option<&str>,
        report: &str,
        head: Option<&str>,
        disposition: ObserverStop<'_>,
    ) -> Result<()> {
        require(
            matches!(
                state,
                "succeeded" | "failed" | "interrupted" | "paused" | "waiting"
            ),
            "Invalid runner result",
        )?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A Stop/Mark done accepted while the final step was ending wins over the
        // runner's success transition. Both decisions serialize in this transaction.
        let control_requested: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_controls WHERE project_id=?1 AND attempt_id=?2 AND state='requested')",
            params![self.project_id,run.attempt], |r| r.get(0),
        )?;
        let state = if state == "succeeded" && control_requested {
            "paused"
        } else {
            state
        };
        let live = matches!(state, "paused" | "waiting");
        let now = now_ms();
        require(tx.execute(
            "UPDATE attempts SET state=?2,finished_at_ms=?3,outcome=?4,failure_category=?5,report=?6,head_commit=?7,
                 wait_reason=?8,waiting_since_ms=?9,observer_handoff=?11,observer_blocker=?12
             WHERE id=?1 AND execution_token=?10 AND state='running'",
            params![run.attempt,state,(!live).then_some(now),(!live).then_some(report),if live {None} else {category},report,head,(state=="waiting").then_some("question"),(state=="waiting").then_some(now),run.token,disposition.handoff,disposition.blocker],
        )? == 1, "Attempt is no longer owned by this runner")?;
        close_unfinished(&tx, run.attempt, Some(now), report, "interrupted")?;
        if matches!(state, "failed" | "interrupted") {
            // Claimable delivery ownership is committed with the terminal attempt state.
            // A later prerequisite insertion reroutes it in that same command's transaction.
            tx.execute("UPDATE attempt_delivery SET handoff_target=?2,repair_origin_task=coalesce(repair_origin_task,?2) WHERE attempt_id=?1 AND stage<>?3 AND handoff_claimed_by IS NULL",params![run.attempt,run.task,Stage::Work])?;
        }
        if state == "waiting" {
            tx.execute("INSERT INTO questions(attempt_id,prompt,state,created_at_ms) VALUES (?1,?2,'open',?3)",params![run.attempt,report,now])?;
        }
        if state == "succeeded" {
            super::resource_limits::record_high_water(&tx, run.attempt)?;
            super::session::stop_after_completion(&tx, self.project_id, run.task, now)?;
            tx.execute("UPDATE tasks SET lifecycle='succeeded',closed_at_ms=?2,resolved_by_kind='system',resolved_by='runner',resolution_reason=?3 WHERE id=?1",params![run.task,now,report])?;
            super::commands::lifecycle_event(
                &tx,
                run.task,
                "closed",
                Some("succeeded"),
                ("system", "runner"),
                report,
                now,
            )?;
        }
        tx.execute(
            "UPDATE tasks SET row_version=row_version+1,updated_at_ms=?2 WHERE id=?1",
            params![run.task, now],
        )?;
        tx.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,?5,'info',?6)",params![self.project_id,run.task,run.attempt,now,format!("attempt.{state}"),report])?;
        tx.commit()?;
        Ok(())
    }
}

struct SupervisorRepair<'a> {
    key: &'a str,
    prompt: &'a str,
}

impl Decision for SupervisorRepair<'_> {
    fn record(&self, tx: &Transaction<'_>, run: &Run) -> Result<()> {
        reserve_supervisor_worker(tx, run, self.prompt)?;
        super::session::authorize_recovery_repair(tx, run, self.key)?;
        tx.execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             SELECT project_id,task_id,id,?2,'recovery.tried','info',?3 FROM attempts WHERE id=?1",
            params![run.attempt, now_ms(), self.key],
        )?;
        Ok(())
    }
}

pub(super) fn reserve_supervisor_worker(
    tx: &Transaction<'_>,
    run: &Run,
    prompt: &str,
) -> Result<()> {
    require(
        tx.execute(
            "UPDATE attempts SET supervisor_repair_prompt=?3 WHERE id=?1 AND execution_token=?2
           AND state='running' AND supervisor_repair_prompt IS NULL",
            params![run.attempt, run.token, prompt],
        )? == 1,
        "The attempt changed before supervisor repair",
    )
}

/// An attempt that stops running takes its unfinished steps and provider calls with it, so
/// no record claims live work after its attempt ended. Finished steps stay as recorded.
pub(super) fn close_unfinished(
    tx: &Transaction<'_>,
    attempt: i64,
    finished_at: Option<i64>,
    reason: &str,
    call_state: &str,
) -> Result<()> {
    tx.execute(
        "UPDATE model_calls SET state=?4, finished_at_ms=?2, error=?3
         WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id=?1) AND state='running'",
        params![attempt, finished_at, reason, call_state],
    )?;
    tx.execute(
        "UPDATE attempt_steps SET state='interrupted', finished_at_ms=?2, report=?3
         WHERE attempt_id=?1 AND state='running'",
        params![attempt, finished_at, reason],
    )?;
    Ok(())
}

fn latest_attempt(tx: &Transaction<'_>, task: i64) -> Result<Option<(i64, String)>> {
    Ok(tx
        .query_row(
            "SELECT id, state FROM attempts WHERE task_id=?1 ORDER BY number DESC LIMIT 1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// End a stopped attempt (paused, or waiting for an answer) without spending any budget;
/// a finished attempt keeps its record. Open questions and unclaimed delivery work are
/// retired so nothing carries into the task's next Run.
fn end_attempt(
    tx: &Transaction<'_>,
    project: i64,
    task: i64,
    attempt: Option<(i64, String)>,
    now: i64,
    reason: &str,
) -> Result<()> {
    let Some((attempt, state)) = attempt else {
        return Ok(());
    };
    if matches!(state.as_str(), "running" | "paused" | "waiting") {
        require(tx.execute("UPDATE attempts SET state='interrupted',finished_at_ms=?2,outcome=?3,failure_category='interrupted',report=?3,wait_reason=NULL,waiting_since_ms=NULL,resume_at_ms=NULL,observer_handoff='retained',observer_blocker=NULL WHERE id=?1 AND state IN ('paused','waiting')", params![attempt,now,reason])? == 1, "The task is still running; stop its worker first")?;
        close_unfinished(tx, attempt, Some(now), reason, "interrupted")?;
        tx.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'attempt.interrupted','info',?5)", params![project,task,attempt,now,reason])?;
    }
    tx.execute("UPDATE questions SET state='cancelled',resolved_at_ms=?2 WHERE attempt_id=?1 AND state='open'", params![attempt,now])?;
    // Keep unclaimed verified delivery work, but make its successor recheck it against the
    // current source before publication.
    tx.execute("UPDATE attempt_delivery SET handoff_target=?2,repair_origin_task=coalesce(repair_origin_task,?2),restart_sync=1 WHERE attempt_id=?1 AND stage<>?3 AND handoff_claimed_by IS NULL", params![attempt,task,Stage::Work])?;
    Ok(())
}
