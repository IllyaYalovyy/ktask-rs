//! Every registered project of this instance at a glance. Read-only and not scoped to one
//! project: the Projects screen and `ktask projects` both list from here.
use super::{
    Kind,
    lifecycle::State,
    situation::{Activity, Next, Readiness, Runtime, Situation, TaskFacts, Wait},
};
use crate::storage::{Database, Result};
use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

/// The first unfinished task of a project in execution order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentTask {
    pub id: i64,
    pub title: String,
    pub(crate) readiness: ReadinessInputs,
    pub(crate) facts: TaskFacts,
    pub(crate) session_paused: bool,
    observer_enabled: bool,
    pub(crate) launch_capacity: bool,
}

/// Stored launch inspection inputs, projected together with the current task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadinessInputs {
    // The revision pins the model configuration and check policy. Model validation
    // is structural, so it has no separate stored state.
    task_version: i64,
    has_enabled_check: bool,
    agent_network: bool,
    delivery_version: Option<i64>,
    delivery_handoff: Option<i64>,
    attempt_base: Option<String>,
    replanned: bool,
    requirements: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub root: PathBuf,
    /// Unfinished tasks, the current one included.
    pub queued: i64,
    pub finished: i64,
    pub current: Option<CurrentTask>,
}

/// What a project asks of its owner, derived from its current task and runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    /// The project root is no longer a directory.
    Missing,
    /// A live runner is working on the current task.
    Running,
    /// The current task waits for the owner: an approval, answer, prerequisite or failure.
    NeedsOwner,
    /// A run was paused and continues on Resume.
    Paused,
    /// Pending work that Run would start.
    Ready,
    /// The provider is holding work that will continue automatically.
    Waiting,
    /// Readiness has not been established.
    Queued,
    /// Nothing queued.
    Idle,
}

impl Attention {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Running => "running",
            Self::NeedsOwner => "needs_owner",
            Self::Paused => "paused",
            Self::Ready => "ready",
            Self::Waiting => "waiting",
            Self::Queued => "queued",
            Self::Idle => "idle",
        }
    }
}

impl CurrentTask {
    pub(crate) fn situation(
        &self,
        supervisor: bool,
        observer: bool,
        readiness: &Readiness,
    ) -> Situation {
        self.facts.situation(
            Runtime {
                supervisor,
                observer,
                session_paused: self.session_paused,
                observer_enabled: self.observer_enabled,
                launch_capacity: self.launch_capacity,
            },
            readiness,
        )
    }
}

impl Attention {
    pub(crate) fn of(missing: bool, situation: Option<&Situation>) -> Self {
        if missing {
            return Self::Missing;
        }
        let Some(situation) = situation else {
            return Self::Idle;
        };
        match (situation.activity(), situation.next()) {
            (Activity::Executing | Activity::Starting, _) => Self::Running,
            (Activity::Waiting, Next::Automatic) => Self::Waiting,
            (Activity::Waiting, Next::Owner) => Self::NeedsOwner,
            _ => match situation {
                Situation::Paused => Self::Paused,
                Situation::Ready => Self::Ready,
                Situation::Queued => Self::Queued,
                _ if situation.next() == Next::Owner => Self::NeedsOwner,
                _ => Self::Idle,
            },
        }
    }
}

/// The first unfinished task in execution order, a running one first: the rule of the
/// `current_tasks` view, read from the task and attempt tables. The view evaluates that
/// rule once per queued task, which costs seconds across several long queues.
const CURRENT_ID: &str = "coalesce(
    (SELECT t.id FROM tasks t JOIN attempts a ON a.task_id = t.id
        WHERE t.project_id = p.id AND t.closed_at_ms IS NULL AND a.state = 'running'
            AND a.number = (SELECT max(number) FROM attempts WHERE task_id = t.id)
        ORDER BY t.order_key LIMIT 1),
    (SELECT t.id FROM tasks t WHERE t.project_id = p.id AND t.closed_at_ms IS NULL
        ORDER BY EXISTS(SELECT 1 FROM escalations e WHERE e.task_id = t.id AND e.revision =
            (SELECT max(d.revision) FROM task_revisions d WHERE d.task_id = t.id AND d.lifecycle = 'draft'
                AND d.revision > coalesce((SELECT max(revision) FROM task_revisions
                    WHERE task_id = t.id AND lifecycle = 'ready'), 0))), t.order_key LIMIT 1))";

pub(super) fn current_id(db: &rusqlite::Connection, project: i64) -> Result<Option<i64>> {
    Ok(db.query_row(
        &format!("SELECT {CURRENT_ID} FROM projects p WHERE p.id = ?1"),
        [project],
        |row| row.get(0),
    )?)
}

/// Every registered project by name, with its queue size and current task.
pub fn projects(db: &Database) -> Result<Vec<Project>> {
    let db = db.connection();
    let mut statement = db.prepare(&format!(
        "SELECT p.id, p.name, p.root_path,
            (SELECT count(*) FROM tasks t WHERE t.project_id = p.id AND t.closed_at_ms IS NULL),
            (SELECT count(*) FROM tasks t WHERE t.project_id = p.id AND t.closed_at_ms IS NOT NULL),
            {CURRENT_ID}
         FROM projects p ORDER BY p.name COLLATE NOCASE, p.id"
    ))?;
    let rows = statement.query_map([], |row| {
        Ok((
            Project {
                id: row.get(0)?,
                name: row.get(1)?,
                root: PathBuf::from(OsString::from_vec(row.get(2)?)),
                queued: row.get(3)?,
                finished: row.get(4)?,
                current: None,
            },
            row.get::<_, Option<i64>>(5)?,
        ))
    })?;
    let mut current = db.prepare(
        "SELECT t.title,t.kind,t.status,t.attempt_state,t.wait_reason,t.resume_at_ms,
                t.escalation IS NOT NULL,
                EXISTS(SELECT 1 FROM resource_pauses WHERE attempt_id=t.latest_attempt_id),
                (SELECT report FROM attempts WHERE id=t.latest_attempt_id),
                coalesce(s.state='paused',false),
                coalesce(s.observer_enabled,s.state IN ('running','waiting','resume_requested')),
                EXISTS(SELECT 1 FROM launch_storage_pauses p
                       WHERE p.project_id=t.project_id AND p.task_id=t.id AND p.generation=s.generation
                         AND (s.state IN ('running','paused') OR
                              (s.state='waiting' AND substr(s.reason,1,length(?2))=?2))),
                (SELECT provider FROM attempt_steps WHERE attempt_id=t.latest_attempt_id AND provider IS NOT NULL
                  ORDER BY ordinal DESC LIMIT 1),
                t.row_version,
                EXISTS(SELECT 1 FROM project_checks WHERE project_id=t.project_id AND enabled=1),
                p.agent_network,
                (SELECT row_version FROM project_delivery WHERE project_id=t.project_id),
                (SELECT max(CASE WHEN a.task_id=t.id THEN 1 ELSE 2 END)
                   FROM attempts a JOIN attempt_delivery d ON d.attempt_id=a.id
                   WHERE a.project_id=t.project_id AND d.handoff_target=t.id
                     AND d.handoff_claimed_by IS NULL),
                (SELECT base_commit FROM attempts WHERE id=t.latest_attempt_id),
                EXISTS(SELECT 1 FROM attempt_progress
                       WHERE attempt_id=t.latest_attempt_id AND phase='replanned'),
                (SELECT json_group_array(json_array(q.id,q.kind,q.item,q.required_version,
                            q.stage,q.reproduction,q.state,q.observed,q.requested_by_kind,
                            q.attempt_id,q.necessity,a.state,q.version_bound,q.version_reason,q.version_dropped) ORDER BY q.id)
                   FROM task_requirements q LEFT JOIN attempts a ON a.id=q.attempt_id
                   WHERE q.task_id=t.id AND q.project_id=t.project_id)
         FROM task_details t JOIN projects p ON p.id=t.project_id
         LEFT JOIN execution_sessions s ON s.project_id=t.project_id
         WHERE t.id=?1",
    )?;
    let mut projects = Vec::new();
    for row in rows {
        let (mut project, id) = row?;
        if let Some(id) = id {
            project.current = Some(current.query_row(
                rusqlite::params![id, crate::application::retention::STORAGE_WAIT_PREFIX],
                |row| {
                    let kind: Option<String> = row.get(1)?;
                    let status: String = row.get(2)?;
                    let attempt: Option<String> = row.get(3)?;
                    let wait: Option<String> = row.get(4)?;
                    let report: Option<String> = row.get(8)?;
                    let wait = wait
                        .as_deref()
                        .filter(|_| attempt.as_deref() == Some("waiting"));
                    Ok(CurrentTask {
                        id,
                        title: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                        readiness: ReadinessInputs {
                            task_version: row.get(13)?,
                            has_enabled_check: row.get(14)?,
                            agent_network: row.get(15)?,
                            delivery_version: row.get(16)?,
                            delivery_handoff: row.get(17)?,
                            attempt_base: row.get(18)?,
                            replanned: row.get(19)?,
                            requirements: row.get(20)?,
                        },
                        facts: TaskFacts {
                            kind: kind.as_deref().and_then(Kind::parse).unwrap_or(Kind::Ai),
                            phase: State::of(&status),
                            wait: Wait::read(
                                wait,
                                row.get(5)?,
                                row.get::<_, Option<String>>(12)?.as_deref(),
                            ),
                            escalated: row.get(6)?,
                            capacity: row.get(7)?,
                            orphaned: report.as_deref() == Some(super::session::ORPHANED),
                        },
                        session_paused: row.get(9)?,
                        observer_enabled: row.get::<_, Option<bool>>(10)?.unwrap_or(false),
                        launch_capacity: row.get(11)?,
                    })
                },
            )?);
        }
        projects.push(project);
    }
    Ok(projects)
}
