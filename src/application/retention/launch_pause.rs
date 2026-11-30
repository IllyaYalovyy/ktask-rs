//! A storage reserve wait at the scheduler's launch gate.
use super::{
    capacity::of,
    policy::{MOST_BYTES, MOST_FILES, smallest_other_budget},
    *,
};
use crate::resource::{PauseLimit, StorageBudget};
use rusqlite::Connection;

pub(in crate::application) const STORAGE_WAIT_PREFIX: &str = "Storage capacity reserve reached:";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct LaunchStoragePause {
    pub task: i64,
    pub generation: i64,
    #[serde(default)]
    pause_event: i64,
    bytes: Budget,
    files: Budget,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
struct Budget {
    used: i64,
    limit: i64,
    current: i64,
    minimum: Option<i64>,
    ceiling: i64,
    proposal: Option<i64>,
    blocked: Option<String>,
}

impl LaunchStoragePause {
    pub fn offer(&self) -> String {
        let budgets = [
            (StorageBudget::StorageMaxBytes, &self.bytes),
            (StorageBudget::StorageMaxFiles, &self.files),
        ];
        let mut lines = Vec::new();
        for (budget, plan) in budgets {
            let name = PauseLimit::Storage(budget);
            if let Some(blocked) = &plan.blocked {
                lines.push(blocked.clone());
            } else if let Some(to) = plan.proposal {
                lines.push(format!(
                    "Raise {name} from {} to {}",
                    name.show(plan.current as u64),
                    name.show(to as u64)
                ));
            }
        }
        if lines.is_empty() {
            lines.push("Storage has room again. Run to continue.".into());
        }
        lines.join("\n")
    }

    pub fn can_raise(&self) -> bool {
        self.bytes.blocked.is_none()
            && self.files.blocked.is_none()
            && (self.bytes.proposal.is_some() || self.files.proposal.is_some())
    }

    pub fn usage(&self) -> String {
        format!(
            "{} of {} bytes and {} of {} files/directories projected at the pause",
            self.bytes.used, self.bytes.limit, self.files.used, self.files.limit,
        )
    }
}

/// A claim held by the attempt this task would resume. A newer revision
/// starts a fresh attempt and has no claim to replay.
fn work_claim(db: &Connection, task: i64) -> Result<Option<(StorageBudget, i64)>> {
    let claim = db
        .query_row(
            "SELECT p.limit_name,p.claim FROM current_tasks t
         JOIN resource_pauses p ON p.attempt_id=t.latest_attempt_id
         WHERE t.id=?1 AND t.status='paused' AND t.attempt_revision=t.revision",
            [task],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    Ok(
        claim.and_then(|(name, claim)| match PauseLimit::parse(&name) {
            Some(PauseLimit::Storage(budget)) => Some((budget, claim)),
            _ => None,
        }),
    )
}

fn projected_usage(db: &Connection) -> rusqlite::Result<(i64, i64)> {
    db.query_row(
        "SELECT projected_bytes,projected_files FROM instance_storage_admission WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

fn record_pause(
    db: &Connection,
    project: i64,
    task: i64,
    (bytes, files): (i64, i64),
    (max_bytes, max_files): (i64, i64),
) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO launch_storage_pauses
         SELECT project_id,?2,generation,?3,?4,?5,?6 FROM execution_sessions WHERE project_id=?1",
        params![project, task, bytes, files, max_bytes, max_files],
    )?;
    Ok(())
}

/// Recover waits recorded before launch pauses had their own table. The stored
/// reason identifies the wait, while the live scheduler and storage rows determine
/// whether it still applies.
pub(crate) fn recover_legacy_storage_waits(db: &Connection) -> Result<()> {
    let Some(used) = projected_usage(db).optional()? else {
        return Ok(());
    };
    let limits = instance_limits(db)?;
    if !Reserve::Launch.reached(used.0, used.1, limits) {
        return Ok(());
    }
    let mut statement = db.prepare(
        "SELECT s.project_id,t.id FROM execution_sessions s
         JOIN current_tasks t ON t.project_id=s.project_id
         WHERE s.state='waiting' AND substr(s.reason,1,length(?1))=?1",
    )?;
    let mut waits = statement.query([STORAGE_WAIT_PREFIX])?;
    while let Some(row) = waits.next()? {
        let (project, task) = (row.get(0)?, row.get(1)?);
        if execution::current_can_launch(db, project, task)? {
            record_pause(
                db,
                project,
                task,
                used,
                (limits.max_bytes, limits.max_files),
            )?;
        }
    }
    Ok(())
}

fn read_pause(db: &Connection, project: i64) -> Result<Option<LaunchStoragePause>> {
    let observed = db
        .query_row(
            "SELECT p.task_id,p.generation,p.used_bytes,p.used_files,p.max_bytes,p.max_files,
                    coalesce((SELECT max(id) FROM events WHERE project_id=p.project_id AND kind='runner.pause'),0)
             FROM launch_storage_pauses p
             JOIN execution_sessions s ON s.project_id=p.project_id AND s.generation=p.generation
             JOIN current_tasks t ON t.project_id=p.project_id AND t.id=p.task_id
             WHERE p.project_id=?1 AND (s.state IN ('running','paused') OR
                 (s.state='waiting' AND substr(s.reason,1,length(?2))=?2))",
            params![project, STORAGE_WAIT_PREFIX],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    (r.get(2)?, r.get(3)?),
                    (r.get(4)?, r.get(5)?),
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((task, generation, used_then, limits_then, pause_event)) = observed else {
        return Ok(None);
    };
    if !execution::current_can_launch(db, project, task)? {
        return Ok(None);
    }
    let current = instance_limits(db)?;
    let used = projected_usage(db)?;
    let claim = work_claim(db, task)?;
    let plan = |budget| -> Result<Budget> {
        let current = of(budget, (current.max_bytes, current.max_files));
        let maximum = of(budget, (MOST_BYTES, MOST_FILES));
        let other = smallest_other_budget(db, project, budget)?;
        let ceiling = maximum.min(other.unwrap_or(maximum));
        let used_now = of(budget, used);
        let floor = |reserve: Reserve, used| {
            reserve
                .reached_in(budget, used, current)
                .then(|| reserve.smallest_budget(budget, used))
        };
        let work = claim
            .filter(|(dimension, _)| *dimension == budget)
            .and_then(|(_, amount)| floor(Reserve::Work, used_now.saturating_add(amount)));
        let minimum = floor(Reserve::Launch, used_now).max(work);
        let name = PauseLimit::Storage(budget);
        let blocked = minimum.filter(|&need| need > ceiling).map(|need| {
            if ceiling < maximum {
                format!("Another project's {name} caps the shared budget at {}. Raise it there to at least {}.", name.show(ceiling as u64), name.show(need as u64))
            } else {
                format!("{name} needs {} to leave the storage reserve free. The maximum is {}. Reclaim storage before resuming.", name.show(need as u64), name.show(ceiling as u64))
            }
        });
        Ok(Budget {
            used: of(budget, used_then),
            limit: of(budget, limits_then),
            current,
            minimum,
            ceiling,
            proposal: minimum
                .filter(|_| blocked.is_none())
                .map(|need| need.saturating_mul(2).min(ceiling)),
            blocked,
        })
    };
    Ok(Some(LaunchStoragePause {
        task,
        generation,
        pause_event,
        bytes: plan(StorageBudget::StorageMaxBytes)?,
        files: plan(StorageBudget::StorageMaxFiles)?,
    }))
}

fn stale_pause() -> Error {
    Error::Conflict("The storage pause changed. Read the new proposal before resuming.".into())
}

impl Service {
    pub(crate) fn record_launch_storage_pause(&self, task: i64, preview: &Preview) -> Result<()> {
        record_pause(
            self.db.connection(),
            self.project_id,
            task,
            (preview.allocated_bytes, preview.allocated_files),
            (preview.effective_max_bytes, preview.effective_max_files),
        )
    }

    pub(crate) fn clear_launch_storage_pause(&self) -> Result<()> {
        self.db.connection().execute(
            "DELETE FROM launch_storage_pauses WHERE project_id=?1",
            [self.project_id],
        )?;
        Ok(())
    }

    pub fn launch_storage_pause(&self) -> Result<Option<LaunchStoragePause>> {
        read_pause(self.db.connection(), self.project_id)
    }

    pub(crate) fn require_storage_resume(&self, expected: &LaunchStoragePause) -> Result<()> {
        if self.launch_storage_pause()?.as_ref() == Some(expected) {
            Ok(())
        } else {
            Err(stale_pause())
        }
    }

    /// Revalidate and resume under the workspace lease and a single write transaction.
    /// A stale offer leaves both the retention policy and execution session unchanged.
    pub(crate) fn resume_with_storage_budget(
        &mut self,
        expected: &LaunchStoragePause,
        value: Option<u64>,
        queue_override: Option<bool>,
    ) -> Result<bool> {
        let project = self.project_id;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Cleanup may change usage. Keep the accepted amounts and recheck them
        // against both reserves with the current allocation and shared ceilings.
        let pause = read_pause(&tx, project)?
            .filter(|pause| {
                pause.task == expected.task
                    && pause.generation == expected.generation
                    && pause.pause_event == expected.pause_event
                    && pause.bytes.current == expected.bytes.current
                    && pause.files.current == expected.files.current
            })
            .ok_or_else(stale_pause)?;
        for plan in [&expected.bytes, &expected.files, &pause.bytes, &pause.files] {
            if let Some(why) = &plan.blocked {
                return Err(Error::Conflict(why.clone()));
            }
        }
        require(
            expected.can_raise(),
            "Storage has room again. Run to continue.",
        )?;
        if value.is_some() {
            require(
                expected.bytes.proposal.is_some() != expected.files.proposal.is_some(),
                "Use --raise without a value to apply the storage proposal",
            )?;
        }
        let choose = |accepted: &Budget, plan: &Budget, saved: i64| -> Result<i64> {
            let to = if let Some(proposal) = accepted.proposal {
                let to = value.map_or(proposal, |to| i64::try_from(to).unwrap_or(i64::MAX));
                require(
                    to > accepted.current && to <= plan.ceiling,
                    "The new storage budget must be above the current budget and fit the shared ceiling",
                )?;
                to
            } else {
                saved
            };
            require(
                plan.minimum.is_none_or(|need| to.min(plan.ceiling) >= need),
                "The proposed storage budget no longer covers the reserves. Read the new proposal before resuming.",
            )?;
            Ok(to)
        };
        let mut next = policy(&tx, project)?;
        let bytes = choose(&expected.bytes, &pause.bytes, next.max_bytes)?;
        let files = choose(&expected.files, &pause.files, next.max_files)?;
        if (bytes, files) != (next.max_bytes, next.max_files) {
            next.max_bytes = bytes;
            next.max_files = files;
            next.version += 1;
            validate_policy(next)?;
            write_policy(&tx, project, next)?;
        }
        let saved_queue = tx.query_row(
            "SELECT mode='queue' FROM execution_sessions WHERE project_id=?1",
            [project],
            |row| row.get(0),
        )?;
        let queue = queue_override.unwrap_or(saved_queue);
        session::start_session(&tx, project, queue)?;
        tx.commit()?;
        Ok(queue)
    }
}
