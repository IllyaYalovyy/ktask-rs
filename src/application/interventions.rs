//! Owner effort: each action the owner takes on a task, and the time work waited for one.
//! Commands call [`record`] in the transaction that performs the action; the schema's
//! attempt triggers start a wait whenever an attempt stops on the owner.
use super::{Actor, ActorKind, Service, lifecycle::State, now_ms};
use crate::storage::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

stored_names! {
    /// What the owner did (`owner_interventions.action`).
    pub enum Intervention {
        Approve => "approve",
        Reject => "reject",
        Edit => "edit",
        Move => "move",
        Run => "run",
        Resume => "resume",
        Retry => "retry",
        Restart => "restart",
        Pause => "pause",
        Stop => "stop",
        MarkDone => "mark_done",
        StopAfter => "stop_after",
        Cancel => "cancel",
        Supersede => "supersede",
        Copy => "copy",
        Breakdown => "breakdown",
        Answer => "answer",
        Reply => "reply",
        Promote => "promote",
        Require => "require",
        Recheck => "recheck",
        DeclineDependency => "decline_dependency",
    }
}

impl Intervention {
    /// What asking the queue to start means for a task in `state`; None when it runs nothing
    /// there. A new runner is only admitted to a running or question state as a provider wait
    /// cut short or an answered question.
    pub(crate) fn start(state: State, recheck: bool) -> Option<Self> {
        match state {
            _ if recheck => Some(Self::Recheck),
            State::Pending => Some(Self::Run),
            State::Paused | State::Running | State::NeedsInput => Some(Self::Resume),
            State::Failed => Some(Self::Retry),
            _ => None,
        }
    }

    /// Ends the wait although the task's recorded state only changes once work starts.
    fn starts_work(self) -> bool {
        matches!(self, Self::Run | Self::Resume | Self::Retry | Self::Recheck)
    }
}

/// Owner effort spent on one task or attempt.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct OwnerEffort {
    pub interventions: i64,
    /// A wait still open advances until it ends.
    pub owner_wait_ms: i64,
}

/// What each delivered task cost the owner, on average.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct DeliveredEffort {
    pub tasks: i64,
    /// None until a task is delivered.
    pub interventions: Option<f64>,
    pub owner_wait_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug)]
pub struct ProjectEffort {
    pub total: OwnerEffort,
    pub per_delivered_task: DeliveredEffort,
}

/// Records `action`, already applied to the task, and ends every wait it resolved. Only a
/// human actor's action counts as an intervention; anyone's can resolve a wait.
pub(super) fn record(
    db: &Connection,
    project: i64,
    task: i64,
    actor: &Actor,
    action: Intervention,
) -> Result<()> {
    let now = now_ms();
    if matches!(actor.kind, ActorKind::Human) {
        db.execute(
            "INSERT INTO owner_interventions(task_id,attempt_id,action,actor,occurred_at_ms)
             VALUES (?1,(SELECT id FROM attempts WHERE task_id=?1 ORDER BY number DESC LIMIT 1),?2,?3,?4)",
            params![task, action, actor.name, now],
        )?;
    }
    if action.starts_work() {
        end_wait(db, task, now)?;
    }
    let open = db
        .prepare(
            "SELECT w.task_id FROM owner_waits w JOIN tasks t ON t.id=w.task_id
             WHERE t.project_id=?1 AND w.ended_at_ms IS NULL",
        )?
        .query_map([project], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for waiting in open {
        if !needs_owner(db, project, waiting)? {
            end_wait(db, waiting, now)?;
        }
    }
    Ok(())
}

pub(super) fn end_wait(db: &Connection, task: i64, now: i64) -> Result<()> {
    db.execute(
        "UPDATE owner_waits SET ended_at_ms=max(started_at_ms,?2)
         WHERE task_id=?1 AND ended_at_ms IS NULL",
        params![task, now],
    )?;
    Ok(())
}

/// The supervisor took the task's continuation on itself, so nothing waits on the owner.
pub(super) fn drop_wait(db: &Connection, task: i64) -> Result<()> {
    db.execute(
        "DELETE FROM owner_waits WHERE task_id=?1 AND ended_at_ms IS NULL",
        [task],
    )?;
    Ok(())
}

/// Whether the task cannot go on without the owner. A draft, Human work and a storage
/// reserve hold work up only while their task is current.
fn needs_owner(db: &Connection, project: i64, task: i64) -> Result<bool> {
    let facts = db
        .query_row(
            "SELECT status,wait_reason,kind,
                 EXISTS(SELECT 1 FROM questions WHERE attempt_id=t.latest_attempt_id AND state='open'),
                 EXISTS(SELECT 1 FROM launch_storage_pauses WHERE task_id=t.id)
             FROM task_details t WHERE project_id=?1 AND id=?2",
            params![project, task],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((status, wait, kind, question, storage)) = facts else {
        return Ok(false);
    };
    let current = || -> Result<bool> {
        let id: Option<i64> = db
            .query_row(
                "SELECT id FROM current_tasks WHERE project_id=?1",
                [project],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id == Some(task))
    };
    Ok(match State::of(&status, wait.as_deref()) {
        State::NeedsDependency | State::Paused | State::Failed => true,
        State::NeedsInput => question,
        State::NeedsApproval => current()?,
        State::Pending => (kind == "human" || storage) && current()?,
        State::Running | State::Done | State::Cancelled | State::Superseded => false,
    })
}

const WAITED_MS: &str = "coalesce(sum(max(coalesce(ended_at_ms,CAST(unixepoch('subsec')*1000 AS INTEGER))-started_at_ms,0)),0)";

/// Two columns, interventions and owner wait, over the rows `filter` selects.
pub(super) fn effort_columns(filter: &str) -> String {
    format!(
        "(SELECT count(*) FROM owner_interventions WHERE {filter}),
         (SELECT {WAITED_MS} FROM owner_waits WHERE {filter})"
    )
}

impl Service {
    /// Records the owner's request to start the current task, before any attempt moves.
    pub(crate) fn record_start(&mut self, task: i64, action: Intervention) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        record(&tx, self.project_id, task, &self.actor, action)?;
        tx.commit()?;
        Ok(())
    }

    /// The queue reached `task` and can only go on with the owner: their wait starts now,
    /// unless it already runs or the task does not need them.
    pub(crate) fn await_owner(&self, task: i64) -> Result<()> {
        let db = self.db.connection();
        if needs_owner(db, self.project_id, task)? {
            db.execute(
                "INSERT OR IGNORE INTO owner_waits(task_id,attempt_id,started_at_ms)
                 VALUES (?1,(SELECT id FROM attempts WHERE task_id=?1 ORDER BY number DESC LIMIT 1),?2)",
                params![task, now_ms()],
            )?;
        }
        Ok(())
    }

    pub fn project_effort(&self) -> Result<ProjectEffort> {
        let columns = effort_columns("task_id=t.id");
        Ok(self.db.connection().query_row(
            &format!(
                "WITH per_task(delivered,interventions,wait_ms) AS (
                     SELECT lifecycle IN ('succeeded','succeeded_override'),{columns}
                     FROM tasks t WHERE project_id=?1)
                 SELECT coalesce(sum(interventions),0),coalesce(sum(wait_ms),0),
                     coalesce(sum(delivered),0),
                     avg(interventions) FILTER (WHERE delivered),
                     CAST(avg(wait_ms) FILTER (WHERE delivered) AS INTEGER)
                 FROM per_task"
            ),
            [self.project_id],
            |row| {
                Ok(ProjectEffort {
                    total: OwnerEffort {
                        interventions: row.get(0)?,
                        owner_wait_ms: row.get(1)?,
                    },
                    per_delivered_task: DeliveredEffort {
                        tasks: row.get(2)?,
                        interventions: row.get(3)?,
                        owner_wait_ms: row.get(4)?,
                    },
                })
            },
        )?)
    }
}
