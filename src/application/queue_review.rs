//! Queue review publishes advice and prepares drafts only while the reviewed queue still matches.
use super::{
    brief, commands, dependency,
    lifecycle::{Action, State},
    queries::{TASK_ORDER, revision_at},
    *,
};
use crate::storage::ordering;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

/// A commit outside ktask that changed a decision document.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct DecisionCommit {
    pub commit: String,
    pub date: String,
    pub subject: String,
}

/// What the review reads of the decision documents' history. Not part of the queue
/// snapshot: a commit made meanwhile is the next review's.
#[derive(Default)]
pub(crate) struct Decisions {
    /// The commit read through; None when the review reads no history.
    pub head: Option<String>,
    pub commits: Vec<DecisionCommit>,
}

/// A commit that contradicts an earlier decision, and the task that reconciles it.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reversal {
    pub commit: String,
    pub task: FollowUp,
}

#[derive(Serialize)]
pub(crate) struct ReportedReversal {
    pub commit: String,
    pub subject: String,
    pub problem: String,
    pub impact: String,
    /// The draft filed for it, or the open task that already states it.
    pub filed: Option<i64>,
    pub queued: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    project_id: i64,
    #[serde(skip)]
    pub root: PathBuf,
    tasks: Vec<QueueTask>,
    available_lenses: Vec<AvailableLens>,
}

#[derive(PartialEq, Serialize)]
struct AvailableLens {
    name: String,
    description: String,
    version: i64,
    scope: categories::Scope,
}

#[derive(Serialize)]
struct QueueTask {
    id: i64,
    version: i64,
    #[serde(skip)]
    order_key: String,
    state: String,
    stop_after_completion: bool,
    prepare_revision: Option<i64>,
    draft_order_slot: bool,
    definition: Plan,
    pending_draft: Option<Plan>,
    /// The question the task already asks the owner; it waits for their reply.
    open_question: Option<String>,
    prerequisites: Vec<dependency::Dependency>,
    brief: Option<TaskBrief>,
}

/// What the owner said in the task's discussion, as the planner reads it.
#[derive(Serialize)]
struct TaskBrief {
    version: i64,
    text: String,
}

#[derive(PartialEq, Serialize)]
struct Plan {
    revision: i64,
    lifecycle: String,
    title: String,
    goal: String,
    kind: String,
    criteria: Vec<String>,
    lenses: Vec<String>,
    preparation: Option<Preparation>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proposal {
    pub summary: String,
    pub findings: Vec<Finding>,
    pub questions: Vec<Question>,
    pub proposed_order: Option<ProposedOrder>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draft_decisions: Vec<DraftDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_order: Option<ProposedOrder>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reversals: Vec<Reversal>,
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
    /// Why the planner cannot decide it. Reports stored before it have none.
    #[serde(default)]
    pub concern: String,
    pub question: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProposedOrder {
    pub task_ids: Vec<i64>,
    pub reason: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DraftDecision {
    pub task_id: i64,
    pub revision: i64,
    pub reason: String,
    pub action: DraftAction,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DraftAction {
    Revise {
        title: String,
        goal: String,
        criteria: Vec<String>,
        lenses: Vec<String>,
    },
    Merge {
        merge_task_id: i64,
    },
    ProposeRejection,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Revise,
    Merge,
    ProposeRejection,
}

impl Decision {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Revise => "revise",
            Self::Merge => "merge",
            Self::ProposeRejection => "propose_rejection",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Preparation {
    pub decision: Decision,
    pub reason: String,
    pub merge_task_id: Option<i64>,
    pub planner: String,
}

impl Preparation {
    pub(crate) fn label(&self) -> String {
        match self.decision {
            Decision::Revise => "Revised draft".into(),
            Decision::Merge => format!(
                "Merged into task #{}",
                self.merge_task_id.expect("merge has a target")
            ),
            Decision::ProposeRejection => "Proposed rejection".into(),
        }
    }

    pub(super) fn read(db: &Connection, task: i64, revision: i64) -> Result<Option<Self>> {
        db.prepare_cached(
            "SELECT decision, reason, merge_task_id, planner FROM draft_preparations
             WHERE task_id=?1 AND revision=?2",
        )?
        .query_row(params![task, revision], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
            ))
        })
        .optional()?
        .map(|(decision, reason, merge_task_id, planner)| {
            let decision = match decision.as_str() {
                "revise" => Decision::Revise,
                "merge" => Decision::Merge,
                "propose_rejection" => Decision::ProposeRejection,
                _ => return Err(Error::Conflict("Unknown stored draft decision".into())),
            };
            Ok(Self {
                decision,
                reason,
                merge_task_id,
                planner,
            })
        })
        .transpose()
    }
}

#[derive(Serialize)]
pub(crate) struct PreparedDraft {
    pub task_id: i64,
    pub revision: i64,
    #[serde(flatten)]
    pub preparation: Preparation,
}

#[derive(Serialize)]
pub(crate) struct Review {
    pub snapshot: String,
    #[serde(skip)]
    pub current_snapshot: String,
    pub project_id: i64,
    pub reviewed_queue: Vec<ReviewedTask>,
    pub model: ModelConfig,
    pub stale: bool,
    pub proposal: Proposal,
    pub discussion: Vec<DiscussionReceipt>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prepared_drafts: Vec<PreparedDraft>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reversals: Vec<ReportedReversal>,
}

/// What a finished review changed; nothing when its snapshot went stale.
#[derive(Default)]
pub(super) struct Published {
    pub discussion: Vec<DiscussionReceipt>,
    pub prepared_drafts: Vec<PreparedDraft>,
    pub reversals: Vec<ReportedReversal>,
}

#[derive(Serialize)]
pub(crate) struct ReviewedTask {
    pub id: i64,
    pub version: i64,
    pub revision: i64,
    pub pending_revision: Option<i64>,
    /// The version of the task's brief the planner read; 0 for none.
    pub brief_version: i64,
}

#[derive(Serialize)]
pub(crate) struct DiscussionReceipt {
    pub task_id: i64,
    pub topic_id: i64,
    pub message_id: i64,
}

impl Snapshot {
    pub(super) fn read(db: &Connection, project_id: i64, automatic: bool) -> Result<Self> {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};

        let root = db.query_row(
            "SELECT root_path FROM projects WHERE id=?1",
            [project_id],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        let mut statement = db.prepare_cached(&format!(
            "SELECT id, row_version, status, stop_after_completion, order_key, escalation,
                    revision IS NOT NULL,
                    coalesce(CASE WHEN attempt_state IN ('running','paused','waiting')
                                  THEN attempt_revision END, revision, pending_revision,
                             (SELECT max(revision) FROM task_revisions WHERE task_id=queue_tasks.id)),
                    pending_revision,
                    EXISTS (SELECT 1 FROM attempts origin
                            JOIN tasks t ON t.origin_attempt_id=origin.id
                            WHERE t.id=queue_tasks.id AND origin.state='running')
             FROM queue_tasks WHERE project_id=?1 ORDER BY {TASK_ORDER}"
        ))?;
        let rows = statement.query_map([project_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get::<_, String>(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, bool>(6)?,
                row.get(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, bool>(9)?,
            ))
        })?;
        let mut tasks = Vec::new();
        let mut source_in_use = false;
        for row in rows {
            let (
                id,
                version,
                state,
                stop_after_completion,
                order_key,
                open_question,
                ready,
                revision,
                draft,
                origin_running,
            ) = row?;
            let definition = Plan::read(db, id, revision)?;
            let pending_draft = draft
                .filter(|&draft| draft != revision)
                .map(|draft| Plan::read(db, id, draft))
                .transpose()?;
            let lifecycle = State::of(&state);
            source_in_use |= lifecycle == State::Running;
            let editable = lifecycle.allows(Action::Edit);
            let prepare_revision = draft
                .filter(|_| editable && (!automatic || !ready && !origin_running))
                .filter(|_| open_question.is_none())
                .filter(|_| {
                    pending_draft
                        .as_ref()
                        .unwrap_or(&definition)
                        .preparation
                        .is_none()
                });
            let briefed = brief::material_version(db, id)?;
            let brief = (briefed > 0)
                .then(|| {
                    Ok::<_, Error>(TaskBrief {
                        version: briefed,
                        text: brief::prompt_block(db, id, briefed)?,
                    })
                })
                .transpose()?;
            tasks.push(QueueTask {
                brief,
                id,
                version,
                order_key,
                state,
                stop_after_completion,
                draft_order_slot: !ready && prepare_revision.is_some(),
                prepare_revision,
                definition,
                pending_draft,
                open_question,
                prerequisites: dependency::task_dependencies(db, project_id, id)?
                    .into_iter()
                    .filter(|dep| dep.confirmed)
                    .collect(),
            });
        }
        // A manual review can still give advice while a worker is changing the source.
        if source_in_use && !automatic {
            for task in &mut tasks {
                task.prepare_revision = None;
                task.draft_order_slot = false;
            }
        }
        Ok(Self {
            project_id,
            root: OsString::from_vec(root).into(),
            available_lenses: if tasks.iter().any(|task| task.prepare_revision.is_some()) {
                lenses::available(db, project_id)?
                    .into_iter()
                    .map(|entry| AvailableLens {
                        name: entry.lens.name,
                        description: entry.lens.description,
                        version: entry.version,
                        scope: entry.lens.scope,
                    })
                    .collect()
            } else {
                Vec::new()
            },
            tasks,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub(crate) fn id(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.root.as_os_str().as_encoded_bytes());
        hash.update(self.json());
        format!("{:x}", hash.finalize())
    }

    pub(crate) fn json(&self) -> String {
        serde_json::to_string(self).expect("queue snapshot uses only serializable fields")
    }

    pub(crate) fn drafts(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.tasks
            .iter()
            .filter_map(|task| Some((task.id, task.prepare_revision?)))
    }

    pub(super) fn matches_preparation(&self, current: &Self, proposal: &Proposal) -> bool {
        let current_tasks: BTreeMap<_, _> =
            current.tasks.iter().map(|task| (task.id, task)).collect();
        let reviewed_tasks: BTreeMap<_, _> =
            self.tasks.iter().map(|task| (task.id, task)).collect();
        // Attempts can start and finish during the turn. Guard the drafts and the
        // tasks the response acts on, including merge targets and draft slots.
        self.root == current.root
            && self.available_lenses == current.available_lenses
            && self
                .tasks
                .iter()
                .filter(|task| task.prepare_revision.is_some())
                .all(|task| {
                    current_tasks.get(&task.id).is_some_and(|live| {
                        live.version == task.version
                            && live.prepare_revision == task.prepare_revision
                            && (proposal.draft_order.is_none() || live.order_key == task.order_key)
                    })
                })
            && proposal
                .draft_decisions
                .iter()
                .all(|draft| match draft.action {
                    DraftAction::Merge { merge_task_id } => {
                        current_tasks.get(&merge_task_id).is_some_and(|live| {
                            let reviewed = reviewed_tasks[&merge_task_id];
                            live.definition == reviewed.definition
                                && live.pending_draft == reviewed.pending_draft
                        })
                    }
                    _ => true,
                })
            && proposal.questions.iter().all(|question| {
                current_tasks
                    .get(&question.task_id)
                    .is_some_and(|live| live.version == reviewed_tasks[&question.task_id].version)
            })
    }

    pub(super) fn finish(
        self,
        snapshot: String,
        model: ModelConfig,
        proposal: Proposal,
        current_snapshot: Option<String>,
        published: Published,
    ) -> Review {
        let stale = current_snapshot.is_none();
        Review {
            current_snapshot: current_snapshot.unwrap_or_else(|| snapshot.clone()),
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
                    brief_version: task.brief.as_ref().map_or(0, |brief| brief.version),
                })
                .collect(),
            model,
            stale,
            proposal,
            discussion: published.discussion,
            prepared_drafts: published.prepared_drafts,
            reversals: published.reversals,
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
        let asked: BTreeSet<_> = proposal.questions.iter().map(|q| q.task_id).collect();
        require(
            asked.len() == proposal.questions.len(),
            "Queue review asks at most one question about a task",
        )?;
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
        self.validate_drafts(proposal)
    }

    fn validate_drafts(&self, proposal: &Proposal) -> Result<()> {
        let expected: BTreeMap<_, _> = self.drafts().collect();
        let decisions: BTreeMap<_, _> = proposal
            .draft_decisions
            .iter()
            .map(|draft| (draft.task_id, draft))
            .collect();
        require(
            decisions.len() == proposal.draft_decisions.len()
                && decisions
                    .iter()
                    .map(|(&task, draft)| (task, draft.revision))
                    .eq(expected),
            "Queue review must decide each draft marked for preparation exactly once",
        )?;
        for draft in &proposal.draft_decisions {
            require(
                !draft.reason.trim().is_empty(),
                "Draft preparation needs a reason for every decision",
            )?;
            match &draft.action {
                DraftAction::Revise { lenses, .. } => require(
                    lenses.iter().all(|name| {
                        self.available_lenses
                            .iter()
                            .any(|entry| entry.name.eq_ignore_ascii_case(name.trim()))
                    }),
                    "Draft preparation selected an unavailable review lens",
                )?,
                DraftAction::Merge { merge_task_id } => require(
                    *merge_task_id != draft.task_id
                        && self
                            .tasks
                            .iter()
                            .any(|task| task.id == *merge_task_id && task.covers_merge(&decisions)),
                    "Draft merge must name a different open task that will retain the work",
                )?,
                DraftAction::ProposeRejection => {}
            }
        }
        if let Some(order) = &proposal.draft_order {
            let slots = self
                .draft_order_slots()
                .map(|task| task.id)
                .collect::<BTreeSet<_>>();
            require(
                !slots.is_empty()
                    && order.task_ids.iter().copied().collect::<BTreeSet<_>>() == slots
                    && order.task_ids.len() == slots.len()
                    && !order.reason.trim().is_empty(),
                "Draft order must contain each marked draft-only slot once and explain the change",
            )?;
        }
        Ok(())
    }

    fn draft_order_slots(&self) -> impl Iterator<Item = &QueueTask> {
        self.tasks.iter().filter(|task| task.draft_order_slot)
    }

    fn order_drafts(&self, tx: &Transaction<'_>, order: &ProposedOrder) -> Result<()> {
        let moves: Vec<_> = self
            .draft_order_slots()
            .zip(&order.task_ids)
            .filter(|(slot, destination)| slot.id != **destination)
            .collect();
        // Vacate the affected slots before permuting their unique keys.
        let parking = ordering::keys_before(tx, self.project_id, None, moves.len())?;
        let mut move_task = tx.prepare_cached("UPDATE tasks SET order_key=?2 WHERE id=?1")?;
        for ((_, task), key) in moves.iter().zip(parking) {
            move_task.execute(params![task, key])?;
        }
        for (slot, task) in moves {
            move_task.execute(params![task, slot.order_key])?;
        }
        Ok(())
    }

    pub(super) fn prepare_drafts(
        &self,
        tx: &Transaction<'_>,
        proposal: &Proposal,
        actor: &Actor,
    ) -> Result<Vec<PreparedDraft>> {
        let mut prepared = Vec::new();
        let now = now_ms();
        let versions: BTreeMap<_, _> = self
            .tasks
            .iter()
            .map(|task| (task.id, task.version))
            .collect();
        let briefs: BTreeMap<_, _> = self
            .tasks
            .iter()
            .filter_map(|task| Some((task.id, task.brief.as_ref()?.version)))
            .collect();
        for draft in &proposal.draft_decisions {
            let task = draft.task_id;
            let (revision, decision, merge_task_id) = match &draft.action {
                DraftAction::Revise {
                    title,
                    goal,
                    criteria,
                    lenses,
                } => {
                    let mut prior = revision_at(tx, task, draft.revision)?;
                    let definition = &mut prior.definition;
                    definition.title = title.trim().into();
                    definition.goal = goal.trim().into();
                    definition.criteria = criteria.iter().map(|text| text.trim().into()).collect();
                    definition.lenses = Some(lenses.clone());
                    let pins = super::lenses::pin_for(tx, self.project_id, task, definition)?;
                    let next = tx.query_row(
                        "SELECT max(revision) + 1 FROM task_revisions WHERE task_id=?1",
                        [task],
                        |row| row.get(0),
                    )?;
                    commands::write_revision(
                        tx,
                        task,
                        next,
                        definition,
                        (false, actor),
                        now,
                        (prior.category.as_ref(), &pins),
                    )?;
                    tx.execute(
                        "UPDATE task_revisions SET lifecycle='retired', change_reason=?5,
                         decided_at_ms=max(created_at_ms,?3), decided_by_kind='ai', decided_by=?4
                         WHERE task_id=?1 AND revision=?2",
                        params![task, draft.revision, now, actor.name, draft.reason.trim()],
                    )?;
                    (next, Decision::Revise, None)
                }
                DraftAction::Merge { merge_task_id } => {
                    (draft.revision, Decision::Merge, Some(*merge_task_id))
                }
                DraftAction::ProposeRejection => (draft.revision, Decision::ProposeRejection, None),
            };
            let reason = draft.reason.trim();
            tx.execute(
                "INSERT INTO draft_preparations(task_id,revision,decision,reason,merge_task_id,planner,brief_version)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![task, revision, decision.as_str(), reason, merge_task_id, actor.name, briefs.get(&task)],
            )?;
            bump(
                tx,
                VersionedTask {
                    id: task,
                    version: versions[&task],
                },
                now,
            )?;
            let preparation = Preparation {
                decision,
                reason: reason.into(),
                merge_task_id,
                planner: actor.name.clone(),
            };
            event(
                tx,
                self.project_id,
                task,
                now,
                "queue_review.draft_prepared",
                &format!(
                    "#{task} revision {revision} · {} · {reason}",
                    preparation.label()
                ),
            )?;
            prepared.push(PreparedDraft {
                task_id: task,
                revision,
                preparation,
            });
        }
        if let Some(order) = &proposal.draft_order {
            self.order_drafts(tx, order)?;
            event(
                tx,
                self.project_id,
                order.task_ids[0],
                now,
                "queue_review.draft_order",
                &format!(
                    "Planner ordered drafts {:?}: {}",
                    order.task_ids,
                    order.reason.trim()
                ),
            )?;
        }
        Ok(prepared)
    }
}

impl QueueTask {
    fn covers_merge(&self, decisions: &BTreeMap<i64, &DraftDecision>) -> bool {
        self.definition.lifecycle == "ready"
            || (self.definition.lifecycle == "draft"
                && self
                    .definition
                    .preparation
                    .as_ref()
                    .is_none_or(|preparation| matches!(preparation.decision, Decision::Revise))
                && decisions
                    .get(&self.id)
                    .is_none_or(|decision| matches!(decision.action, DraftAction::Revise { .. })))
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
                    lenses: Vec::new(),
                    preparation: None,
                })
            },
        )?;
        plan.criteria = db.prepare_cached(
            "SELECT description FROM acceptance_criteria WHERE task_id=?1 AND revision=?2 ORDER BY ordinal",
        )?.query_map(params![task, revision], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        plan.lenses = lenses::pinned(db, task, revision)?
            .into_iter()
            .map(|lens| lens.name)
            .collect();
        plan.preparation = Preparation::read(db, task, revision)?;
        Ok(plan)
    }
}

impl Service {
    /// The commit the decision documents were last reviewed through.
    pub(crate) fn decisions_reviewed(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT commit_oid FROM decision_reviews WHERE project_id=?1",
                [self.project_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn queue_review_snapshot(&self) -> Result<Snapshot> {
        self.read_queue_review(false)
    }

    pub(crate) fn read_queue_review(&self, automatic: bool) -> Result<Snapshot> {
        let tx = self.db.connection().unchecked_transaction()?;
        let snapshot = Snapshot::read(&tx, self.project_id, automatic)?;
        tx.commit()?;
        Ok(snapshot)
    }

    pub(crate) fn draft_preparation_allowed(&self, generation: i64) -> Result<bool> {
        Ok(preparation_allowed(self.execution_session()?, generation))
    }

    pub(crate) fn draft_preparation_status(&self) -> Result<Option<String>> {
        let message: Option<String> = self
            .db
            .connection()
            .query_row(
                "SELECT message FROM events WHERE project_id=?1 AND kind='queue_review.progress'
             ORDER BY id DESC LIMIT 1",
                [self.project_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(message.filter(|message| message.starts_with("Preparing ")))
    }

    pub(crate) fn queue_review_progress(&self, message: &str) -> Result<()> {
        self.db.connection().execute(
            "INSERT INTO events(project_id,occurred_at_ms,kind,level,message)
             VALUES (?1,?2,'queue_review.progress','info',?3)",
            params![self.project_id, now_ms(), message],
        )?;
        Ok(())
    }

    pub(crate) fn record_draft_planning(
        &self,
        model: &ModelConfig,
        started: i64,
        error: Option<&Error>,
        interrupted: bool,
        usage: Option<(crate::storage::usage::TokenUsage, Option<i64>)>,
    ) -> Result<()> {
        let (state, error) = if interrupted {
            (
                "interrupted",
                Some("Draft preparation cancelled".to_owned()),
            )
        } else if let Some(error) = error {
            ("failed", Some(error.to_string()))
        } else {
            ("succeeded", None)
        };
        let (tokens, cost) = usage.unzip();
        self.db.connection().execute(
            "INSERT INTO model_calls(project_id,role,provider,model,effort,request_key,state,
                started_at_ms,finished_at_ms,input_tokens,cache_read_tokens,cache_write_tokens,
                output_tokens,cost_microusd,error)
             VALUES (?1,'planning',?2,?3,?4,'queue-review:' || lower(hex(randomblob(16))),
                ?5,?6,max(?6,?7),?8,?9,?10,?11,?12,?13)",
            params![
                self.project_id,
                model.provider,
                model.model,
                model.effort,
                state,
                started,
                now_ms(),
                tokens.as_ref().and_then(|t| t.input_tokens),
                tokens.as_ref().and_then(|t| t.cache_read_tokens),
                tokens.as_ref().and_then(|t| t.cache_write_tokens),
                tokens.as_ref().and_then(|t| t.output_tokens),
                cost.flatten(),
                error,
            ],
        )?;
        Ok(())
    }
}

impl Decisions {
    /// Each reversal with the supplied commit it names.
    pub(super) fn named<'a>(
        &'a self,
        reversals: &'a [Reversal],
    ) -> Result<Vec<(&'a DecisionCommit, &'a Reversal)>> {
        reversals
            .iter()
            .map(|reversal| {
                let named = reversal.commit.trim();
                let commit = self
                    .commits
                    .iter()
                    .find(|commit| named.len() >= 7 && commit.commit.starts_with(named))
                    .ok_or_else(|| {
                        Error::Conflict("Queue review named a commit it was not given".into())
                    })?;
                Ok((commit, reversal))
            })
            .collect()
    }
}

/// Files the task that reconciles a commit with the decision it contradicts: a draft at the
/// end of the queue, once for one problem.
pub(super) fn file_reconciliation(
    tx: &Transaction<'_>,
    project: i64,
    defaults: &[Option<ModelConfig>; 4],
    commit: &DecisionCommit,
    finding: &FollowUp,
    actor: &Actor,
) -> Result<ReportedReversal> {
    let short: String = commit.commit.chars().take(7).collect();
    let filing = commands::file_reconciliation(tx, project, defaults, &short, finding, actor)?;
    let (filed, queued) = match filing {
        Filing::Filed(id) => (Some(id), None),
        Filing::Queued(id) => (None, Some(id)),
        Filing::Unstated => (None, None),
    };
    Ok(ReportedReversal {
        commit: short,
        subject: commit.subject.clone(),
        problem: finding.title.trim().into(),
        impact: finding.impact.trim().into(),
        filed,
        queued,
    })
}

pub(super) fn preparation_allowed(
    session: Option<session::ExecutionSession>,
    generation: i64,
) -> bool {
    session.is_some_and(|session| {
        session.generation == generation
            && !matches!(session.state.as_str(), "paused" | "stopped")
            && session.stopped_after_task.is_none()
    })
}
