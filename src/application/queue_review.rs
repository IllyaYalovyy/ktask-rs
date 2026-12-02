//! A review reads one consistent queue and publishes advisory questions only while it matches.
use super::{dependency, queries::TASK_ORDER, *};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Serialize)]
pub(crate) struct Snapshot {
    project_id: i64,
    tasks: Vec<QueueTask>,
}

#[derive(Serialize)]
struct QueueTask {
    id: i64,
    version: i64,
    state: String,
    stop_after_completion: bool,
    definition: Plan,
    pending_draft: Option<Plan>,
    prerequisites: Vec<dependency::Dependency>,
}

#[derive(Serialize)]
struct Plan {
    revision: i64,
    lifecycle: String,
    title: String,
    goal: String,
    kind: String,
    criteria: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proposal {
    pub summary: String,
    pub findings: Vec<Finding>,
    pub questions: Vec<Question>,
    pub proposed_order: Option<ProposedOrder>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finding {
    pub task_ids: Vec<i64>,
    pub description: String,
    pub recommendation: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    pub task_id: i64,
    pub revision: i64,
    pub question: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProposedOrder {
    pub task_ids: Vec<i64>,
    pub reason: String,
}

#[derive(Serialize)]
pub(crate) struct Review {
    pub snapshot: String,
    pub project_id: i64,
    pub reviewed_queue: Vec<ReviewedTask>,
    pub model: ModelConfig,
    pub stale: bool,
    pub proposal: Proposal,
    pub discussion: Vec<DiscussionReceipt>,
}

#[derive(Serialize)]
pub(crate) struct ReviewedTask {
    pub id: i64,
    pub version: i64,
    pub revision: i64,
    pub pending_revision: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct DiscussionReceipt {
    pub task_id: i64,
    pub topic_id: i64,
    pub message_id: i64,
}

impl Snapshot {
    pub(super) fn read(db: &Connection, project_id: i64) -> Result<Self> {
        let mut statement = db.prepare_cached(&format!(
            "SELECT id, row_version, status, stop_after_completion,
                    coalesce(CASE WHEN attempt_state IN ('running','paused','waiting')
                                  THEN attempt_revision END, revision, pending_revision,
                             (SELECT max(revision) FROM task_revisions WHERE task_id=queue_tasks.id)),
                    pending_revision
             FROM queue_tasks WHERE project_id=?1 ORDER BY {TASK_ORDER}"
        ))?;
        let rows = statement.query_map([project_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get::<_, Option<i64>>(5)?,
            ))
        })?;
        let mut tasks = Vec::new();
        for row in rows {
            let (id, version, state, stop_after_completion, revision, draft) = row?;
            tasks.push(QueueTask {
                id,
                version,
                state,
                stop_after_completion,
                definition: Plan::read(db, id, revision)?,
                pending_draft: draft
                    .filter(|&draft| draft != revision)
                    .map(|draft| Plan::read(db, id, draft))
                    .transpose()?,
                prerequisites: dependency::task_dependencies(db, project_id, id)?
                    .into_iter()
                    .filter(|dep| dep.confirmed)
                    .collect(),
            });
        }
        Ok(Self { project_id, tasks })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub(crate) fn id(&self) -> String {
        format!("{:x}", Sha256::digest(self.json()))
    }

    pub(crate) fn json(&self) -> String {
        serde_json::to_string(self).expect("queue snapshot uses only serializable fields")
    }

    pub(super) fn finish(
        self,
        snapshot: String,
        model: ModelConfig,
        proposal: Proposal,
        stale: bool,
        discussion: Vec<DiscussionReceipt>,
    ) -> Review {
        Review {
            snapshot,
            project_id: self.project_id,
            reviewed_queue: self
                .tasks
                .iter()
                .map(|task| ReviewedTask {
                    id: task.id,
                    version: task.version,
                    revision: task.definition.revision,
                    pending_revision: task.pending_draft.as_ref().map(|draft| draft.revision),
                })
                .collect(),
            model,
            stale,
            proposal,
            discussion,
        }
    }

    pub(super) fn validate(&self, proposal: &Proposal) -> Result<()> {
        let ids: BTreeSet<_> = self.tasks.iter().map(|task| task.id).collect();
        require(
            !proposal.summary.trim().is_empty(),
            "Queue review needs a summary",
        )?;
        for finding in &proposal.findings {
            require(
                !finding.task_ids.is_empty()
                    && finding.task_ids.iter().all(|id| ids.contains(id))
                    && !finding.description.trim().is_empty()
                    && !finding.recommendation.trim().is_empty(),
                "Queue review finding needs known task IDs, a description and a recommendation",
            )?;
        }
        for question in &proposal.questions {
            require(
                self.tasks.iter().any(|task| {
                    task.id == question.task_id
                        && (task.definition.revision == question.revision
                            || task
                                .pending_draft
                                .as_ref()
                                .is_some_and(|draft| draft.revision == question.revision))
                }),
                "Queue review question refers to a task or revision outside the reviewed queue",
            )?;
        }
        if let Some(order) = &proposal.proposed_order {
            let proposed: BTreeSet<_> = order.task_ids.iter().copied().collect();
            require(
                proposed == ids
                    && order.task_ids.len() == ids.len()
                    && !order.reason.trim().is_empty(),
                "Proposed order must contain every reviewed task once and explain the change",
            )?;
            if let Some(running) = self.tasks.first().filter(|task| task.state == "running") {
                require(
                    order.task_ids.first() == Some(&running.id),
                    "Proposed order must keep running work first",
                )?;
            }
        }
        Ok(())
    }
}

impl Plan {
    fn read(db: &Connection, task: i64, revision: i64) -> Result<Self> {
        let mut plan = db.query_row(
            "SELECT lifecycle,title,goal,kind FROM task_revisions WHERE task_id=?1 AND revision=?2",
            params![task, revision],
            |row| {
                Ok(Self {
                    revision,
                    lifecycle: row.get(0)?,
                    title: row.get(1)?,
                    goal: row.get(2)?,
                    kind: row.get(3)?,
                    criteria: Vec::new(),
                })
            },
        )?;
        plan.criteria = db.prepare_cached(
            "SELECT description FROM acceptance_criteria WHERE task_id=?1 AND revision=?2 ORDER BY ordinal",
        )?.query_map(params![task, revision], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(plan)
    }
}

impl Service {
    pub(crate) fn queue_review_snapshot(&self) -> Result<Snapshot> {
        let tx = self.db.connection().unchecked_transaction()?;
        let snapshot = Snapshot::read(&tx, self.project_id)?;
        tx.commit()?;
        Ok(snapshot)
    }
}
