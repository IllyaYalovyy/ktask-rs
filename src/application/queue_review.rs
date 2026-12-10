//! The planner's review gives each task it covers one outcome, applied only while the
//! reviewed tasks still match what it read. An add or edit makes a task due; an owner's
//! request covers the whole queue.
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

/// Whether a review of the `queue_tasks t` row can run now. Running work is left alone, and
/// so are drafts a still running attempt files: their source is not committed yet.
pub(super) const REVIEW_DUE: &str = "t.planner_review=1 AND t.status NOT IN ('running','waiting')
    AND t.escalation IS NULL
    AND NOT EXISTS (SELECT 1 FROM attempts origin
                    WHERE origin.id=t.origin_attempt_id AND origin.state='running')";

#[derive(Serialize)]
pub(crate) struct Snapshot {
    project_id: i64,
    #[serde(skip)]
    pub root: PathBuf,
    /// Whether the project lets the planner approve; otherwise its revisions stay drafts.
    #[serde(skip)]
    may_approve: bool,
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
    /// The revision this review gives one outcome; none for a task outside it.
    review_revision: Option<i64>,
    /// The outcomes the task's state allows.
    outcomes: Vec<Decision>,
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
    preparation: Option<Outcome>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proposal {
    pub summary: String,
    pub findings: Vec<Finding>,
    pub questions: Vec<Question>,
    pub proposed_order: Option<ProposedOrder>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outcomes: Vec<TaskDecision>,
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
pub(crate) struct TaskDecision {
    pub task_id: i64,
    pub revision: i64,
    pub reason: String,
    pub action: Change,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Change {
    Approve,
    Keep,
    Revise {
        title: String,
        goal: String,
        criteria: Vec<String>,
        lenses: Vec<String>,
    },
    Return,
    Merge {
        merge_task_id: i64,
    },
    ProposeRejection,
}

impl Change {
    fn decision(&self) -> Decision {
        match self {
            Self::Approve => Decision::Approve,
            Self::Keep => Decision::Keep,
            Self::Revise { .. } => Decision::Revise,
            Self::Return => Decision::Return,
            Self::Merge { .. } => Decision::Merge,
            Self::ProposeRejection => Decision::ProposeRejection,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Approve,
    Keep,
    Revise,
    Return,
    Merge,
    ProposeRejection,
}

impl Decision {
    const ALL: [Self; 6] = [
        Self::Approve,
        Self::Keep,
        Self::Revise,
        Self::Return,
        Self::Merge,
        Self::ProposeRejection,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Keep => "keep",
            Self::Revise => "revise",
            Self::Return => "return",
            Self::Merge => "merge",
            Self::ProposeRejection => "propose_rejection",
        }
    }

    /// Whether a draft with this outcome still holds its work.
    fn retains_work(self) -> bool {
        !matches!(self, Self::Merge | Self::ProposeRejection)
    }

    /// What the planner may do with a task in this state. One that already asks the owner
    /// waits for their reply.
    fn offered(state: State, asks: bool, may_approve: bool) -> Vec<Self> {
        let mut offered = vec![Self::Keep];
        if asks {
            return offered;
        }
        if state.planner_allows(Action::Approve) {
            offered.extend([Self::Revise, Self::Merge, Self::ProposeRejection]);
            if may_approve {
                offered.push(Self::Approve);
            }
        } else if state.planner_allows(Action::ReturnToDraft) {
            offered.push(Self::Return);
            if may_approve {
                offered.push(Self::Revise);
            }
        }
        offered
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Outcome {
    pub decision: Decision,
    pub reason: String,
    pub merge_task_id: Option<i64>,
    pub planner: String,
}

impl Outcome {
    pub(crate) fn label(&self) -> String {
        match self.decision {
            Decision::Approve => "Approved".into(),
            Decision::Keep => "Kept as it is".into(),
            Decision::Revise => "Revised".into(),
            Decision::Return => "Returned to draft".into(),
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
            let decision = Decision::ALL
                .into_iter()
                .find(|known| known.as_str() == decision)
                .ok_or_else(|| Error::Conflict("Unknown stored review outcome".into()))?;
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
pub(crate) struct Recorded {
    pub task_id: i64,
    pub revision: i64,
    /// The task version after applying the outcome, for guarded edits.
    pub version: i64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Serialize)]
pub(crate) struct Review {
    pub snapshot: String,
    #[serde(skip)]
    pub current_snapshot: String,
    #[serde(skip)]
    pub may_approve: bool,
    pub project_id: i64,
    pub reviewed_queue: Vec<ReviewedTask>,
    pub model: ModelConfig,
    pub stale: bool,
    pub proposal: Proposal,
    pub discussion: Vec<DiscussionReceipt>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outcomes: Vec<Recorded>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reversals: Vec<ReportedReversal>,
}

/// What a finished review changed; nothing when its snapshot went stale.
#[derive(Default)]
pub(super) struct Published {
    pub discussion: Vec<DiscussionReceipt>,
    pub outcomes: Vec<Recorded>,
    pub reversals: Vec<ReportedReversal>,
}

#[derive(Serialize)]
pub(crate) struct ReviewedTask {
    pub id: i64,
    /// The task version read by the planner.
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
    /// The unfinished queue. A review of what is `due` covers only those tasks; an owner's
    /// request covers them all.
    pub(super) fn read(
        db: &Connection,
        project_id: i64,
        due: bool,
        may_approve: bool,
    ) -> Result<Self> {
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
                             (SELECT max(revision) FROM task_revisions WHERE task_id=t.id)),
                    pending_revision, ({REVIEW_DUE})
             FROM queue_tasks t WHERE project_id=?1 ORDER BY {TASK_ORDER}"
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
                is_due,
            ) = row?;
            let definition = Plan::read(db, id, revision)?;
            let pending_draft = draft
                .filter(|&draft| draft != revision)
                .map(|draft| Plan::read(db, id, draft))
                .transpose()?;
            let lifecycle = State::of(&state);
            let review_revision = (!due || is_due).then(|| draft.unwrap_or(revision));
            let outcomes = review_revision.map_or_else(Vec::new, |_| {
                Decision::offered(lifecycle, open_question.is_some(), may_approve)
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
                draft_order_slot: !ready && outcomes.contains(&Decision::Merge),
                state,
                stop_after_completion,
                review_revision,
                outcomes,
                definition,
                pending_draft,
                open_question,
                prerequisites: dependency::task_dependencies(db, project_id, id)?
                    .into_iter()
                    .filter(|dep| dep.confirmed)
                    .collect(),
            });
        }
        let revisable = tasks
            .iter()
            .any(|task| task.outcomes.contains(&Decision::Revise));
        Ok(Self {
            project_id,
            root: OsString::from_vec(root).into(),
            may_approve,
            available_lenses: if revisable {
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

    /// The tasks this review gives an outcome, with the revision each one concerns.
    pub(crate) fn reviewed(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.tasks
            .iter()
            .filter_map(|task| Some((task.id, task.review_revision?)))
    }

    /// Whether any task is running, so the working tree is not the project's to read.
    pub(crate) fn source_in_use(&self) -> bool {
        self.tasks
            .iter()
            .any(|task| State::of(&task.state) == State::Running)
    }

    /// The title and goal of every reviewed task.
    pub(crate) fn subjects(&self) -> impl Iterator<Item = &str> {
        self.tasks
            .iter()
            .filter(|task| task.review_revision.is_some())
            .flat_map(|task| {
                [
                    task.definition.title.as_str(),
                    task.definition.goal.as_str(),
                ]
            })
    }

    /// Attempts can start and finish during the turn, so a running task is not compared.
    pub(super) fn matches(&self, current: &Self, proposal: &Proposal) -> bool {
        let current_tasks: BTreeMap<_, _> =
            current.tasks.iter().map(|task| (task.id, task)).collect();
        let reviewed_tasks: BTreeMap<_, _> =
            self.tasks.iter().map(|task| (task.id, task)).collect();
        let unchanged = |id: i64| {
            current_tasks
                .get(&id)
                .is_some_and(|live| live.version == reviewed_tasks[&id].version)
        };
        self.root == current.root
            && self.available_lenses == current.available_lenses
            && self
                .tasks
                .iter()
                .filter(|task| {
                    task.review_revision.is_some() && State::of(&task.state) != State::Running
                })
                .all(|task| {
                    unchanged(task.id)
                        && current_tasks.get(&task.id).is_some_and(|live| {
                            live.review_revision == task.review_revision
                                && (proposal.draft_order.is_none()
                                    || live.order_key == task.order_key)
                        })
                })
            && proposal
                .outcomes
                .iter()
                .all(|outcome| match outcome.action {
                    Change::Merge { merge_task_id } => {
                        current_tasks.get(&merge_task_id).is_some_and(|live| {
                            let reviewed = reviewed_tasks[&merge_task_id];
                            live.definition == reviewed.definition
                                && live.pending_draft == reviewed.pending_draft
                        })
                    }
                    _ => true,
                })
            && proposal
                .questions
                .iter()
                .all(|question| unchanged(question.task_id))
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
            may_approve: self.may_approve,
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
            outcomes: published.outcomes,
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
        self.validate_outcomes(proposal)
    }

    fn validate_outcomes(&self, proposal: &Proposal) -> Result<()> {
        let expected: BTreeMap<_, _> = self.reviewed().collect();
        let outcomes: BTreeMap<_, _> = proposal
            .outcomes
            .iter()
            .map(|outcome| (outcome.task_id, outcome))
            .collect();
        require(
            outcomes.len() == proposal.outcomes.len()
                && outcomes
                    .iter()
                    .map(|(&task, outcome)| (task, outcome.revision))
                    .eq(expected),
            "Queue review must give each task under review exactly one outcome",
        )?;
        let asked: BTreeSet<_> = proposal.questions.iter().map(|q| q.task_id).collect();
        for outcome in &proposal.outcomes {
            let task = self
                .task(outcome.task_id)
                .expect("an outcome has a reviewed task");
            let decision = outcome.action.decision();
            require(
                !outcome.reason.trim().is_empty(),
                "Queue review needs a reason for every outcome",
            )?;
            require(
                task.outcomes.contains(&decision),
                &format!(
                    "Queue review cannot {} task #{} in its state",
                    decision.as_str(),
                    task.id
                ),
            )?;
            // The question itself returns pending work to draft, so its outcome says so.
            let waits = if task.outcomes.contains(&Decision::Return) {
                Decision::Return
            } else {
                Decision::Keep
            };
            require(
                !asked.contains(&task.id) || decision == waits,
                "A task with an owner question is returned to draft when it is ready and kept otherwise",
            )?;
            require(
                decision != Decision::Return || asked.contains(&task.id),
                "Return a task to draft only with the question that needs the owner; otherwise revise or keep it",
            )?;
            match &outcome.action {
                Change::Revise { lenses, .. } => require(
                    lenses.iter().all(|name| {
                        self.available_lenses
                            .iter()
                            .any(|entry| entry.name.eq_ignore_ascii_case(name.trim()))
                    }),
                    "Queue review selected an unavailable review lens",
                )?,
                Change::Merge { merge_task_id } => require(
                    *merge_task_id != task.id
                        && self
                            .task(*merge_task_id)
                            .is_some_and(|target| target.covers_merge(&outcomes)),
                    "Draft merge must name a different open task that will retain the work",
                )?,
                _ => {}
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

    fn task(&self, id: i64) -> Option<&QueueTask> {
        self.tasks.iter().find(|task| task.id == id)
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

    /// Applies and records every outcome, after the questions are posted. A task that ran
    /// during the turn has moved on and records nothing.
    pub(super) fn apply(
        &self,
        tx: &Transaction<'_>,
        proposal: &Proposal,
        actor: &Actor,
    ) -> Result<Vec<Recorded>> {
        let asked: BTreeSet<_> = proposal.questions.iter().map(|q| q.task_id).collect();
        let mut recorded = Vec::new();
        let now = now_ms();
        for outcome in &proposal.outcomes {
            let task = self
                .task(outcome.task_id)
                .expect("an outcome has a reviewed task");
            let (version, pending): (i64, Option<i64>) = tx.query_row(
                "SELECT row_version,pending_revision FROM task_details WHERE id=?1",
                [task.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            // A posted question has already moved its task to the draft that waits.
            if !asked.contains(&task.id) && version != task.version {
                continue;
            }
            let target = VersionedTask {
                id: task.id,
                version,
            };
            let reason = one_line(&outcome.reason);
            let decision = outcome.action.decision();
            let (revision, merge_task_id) = match &outcome.action {
                Change::Approve => {
                    commands::planner_allowed(tx, self.project_id, target, Action::Approve)?;
                    commands::decide_in(
                        tx,
                        self.project_id,
                        actor,
                        target,
                        Some(outcome.revision),
                        true,
                        &reason,
                    )?;
                    (outcome.revision, None)
                }
                Change::Keep => (pending.unwrap_or(outcome.revision), None),
                Change::Return => {
                    // The question posted above wrote the draft the task returned to.
                    let draft = pending.ok_or_else(|| {
                        Error::Conflict(format!("Task #{} did not return to draft", task.id))
                    })?;
                    (draft, None)
                }
                Change::Revise {
                    title,
                    goal,
                    criteria,
                    lenses,
                } => {
                    commands::planner_allowed(tx, self.project_id, target, Action::Edit)?;
                    let mut prior = revision_at(tx, task.id, outcome.revision)?;
                    let definition = &mut prior.definition;
                    definition.title = title.trim().into();
                    definition.goal = goal.trim().into();
                    definition.criteria = criteria.iter().map(|text| text.trim().into()).collect();
                    definition.lenses = Some(lenses.clone());
                    let pins = super::lenses::pin_for(tx, self.project_id, task.id, definition)?;
                    let next = tx.query_row(
                        "SELECT max(revision) + 1 FROM task_revisions WHERE task_id=?1",
                        [task.id],
                        |row| row.get(0),
                    )?;
                    commands::write_revision(
                        tx,
                        task.id,
                        next,
                        definition,
                        (false, actor),
                        now,
                        (prior.category.as_ref(), &pins),
                    )?;
                    tx.execute(
                        "UPDATE task_revisions SET change_reason=?3 WHERE task_id=?1 AND revision=?2",
                        params![task.id, next, reason],
                    )?;
                    tx.execute(
                        "UPDATE task_revisions SET lifecycle='retired', change_reason=?5,
                         decided_at_ms=max(created_at_ms,?3), decided_by_kind='ai', decided_by=?4
                         WHERE task_id=?1 AND revision=?2 AND lifecycle='draft'",
                        params![task.id, outcome.revision, now, actor.name, reason],
                    )?;
                    if self.may_approve {
                        commands::decide_in(
                            tx,
                            self.project_id,
                            actor,
                            target,
                            Some(next),
                            true,
                            &reason,
                        )?;
                    } else {
                        bump(tx, target, now)?;
                    }
                    (next, None)
                }
                Change::Merge { merge_task_id } => {
                    bump(tx, target, now)?;
                    (outcome.revision, Some(*merge_task_id))
                }
                Change::ProposeRejection => {
                    bump(tx, target, now)?;
                    (outcome.revision, None)
                }
            };
            let result = Outcome {
                decision,
                reason,
                merge_task_id,
                planner: actor.name.clone(),
            };
            let version = record(tx, self.project_id, task, revision, &result, now)?;
            recorded.push(Recorded {
                task_id: task.id,
                revision,
                version,
                outcome: result,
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
        Ok(recorded)
    }
}

fn record(
    tx: &Transaction<'_>,
    project: i64,
    task: &QueueTask,
    revision: i64,
    outcome: &Outcome,
    now: i64,
) -> Result<i64> {
    tx.execute(
        "INSERT INTO draft_preparations(task_id,revision,decision,reason,merge_task_id,planner,brief_version)
         VALUES (?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(task_id,revision) DO UPDATE SET decision=excluded.decision,
             reason=excluded.reason,merge_task_id=excluded.merge_task_id,
             planner=excluded.planner,brief_version=excluded.brief_version",
        params![
            task.id,
            revision,
            outcome.decision.as_str(),
            outcome.reason,
            outcome.merge_task_id,
            outcome.planner,
            task.brief.as_ref().map(|brief| brief.version),
        ],
    )?;
    let version = tx.query_row(
        "UPDATE tasks SET planner_review=0 WHERE id=?1 RETURNING row_version",
        [task.id],
        |row| row.get(0),
    )?;
    event(
        tx,
        project,
        task.id,
        now,
        "queue_review.outcome",
        &format!(
            "#{} revision {revision} · {} by AI planner · {}",
            task.id,
            outcome.label(),
            outcome.reason
        ),
    )?;
    Ok(version)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl QueueTask {
    fn covers_merge(&self, outcomes: &BTreeMap<i64, &TaskDecision>) -> bool {
        self.definition.lifecycle == "ready"
            || (self.definition.lifecycle == "draft"
                && self
                    .definition
                    .preparation
                    .as_ref()
                    .is_none_or(|prior| prior.decision.retains_work())
                && outcomes
                    .get(&self.id)
                    .is_none_or(|outcome| outcome.action.decision().retains_work()))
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
        plan.preparation = Outcome::read(db, task, revision)?;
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

    /// The queue as an owner's request reviews it, or only what is due a review.
    pub(crate) fn read_queue_review(&self, due: bool, may_approve: bool) -> Result<Snapshot> {
        let tx = self.db.connection().unchecked_transaction()?;
        let snapshot = Snapshot::read(&tx, self.project_id, due, may_approve)?;
        tx.commit()?;
        Ok(snapshot)
    }

    pub(crate) fn planner_review_due(&self) -> Result<bool> {
        Ok(self.db.connection().query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM queue_tasks t WHERE t.project_id=?1 AND {REVIEW_DUE})"
            ),
            [self.project_id],
            |row| row.get(0),
        )?)
    }

    /// A review that cannot finish is not repeated by itself: the owner's next Run, or the
    /// next edit of the task, asks again.
    pub(crate) fn planner_review_failed(&self, tasks: &[(i64, i64)]) -> Result<()> {
        let mut failed = self.db.connection().prepare_cached(
            "UPDATE tasks SET planner_review=2 WHERE id=?1 AND project_id=?2 AND planner_review=1
               AND ?3=(SELECT max(revision) FROM task_revisions WHERE task_id=?1)",
        )?;
        for &(task, revision) in tasks {
            failed.execute(params![task, self.project_id, revision])?;
        }
        Ok(())
    }

    /// With no planner to run, every due review waits like a failed one.
    pub(crate) fn defer_planner_reviews(&self) -> Result<()> {
        self.db.connection().execute(
            "UPDATE tasks SET planner_review=2 WHERE project_id=?1 AND planner_review=1",
            [self.project_id],
        )?;
        Ok(())
    }

    pub(crate) fn retry_planner_reviews(&self) -> Result<()> {
        self.db.connection().execute(
            "UPDATE tasks SET planner_review=1 WHERE project_id=?1 AND planner_review=2",
            [self.project_id],
        )?;
        Ok(())
    }

    pub(crate) fn planner_review_status(&self) -> Result<Option<String>> {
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
        Ok(message.filter(|message| message.starts_with("Reviewing ")))
    }

    pub(crate) fn queue_review_progress(&self, message: &str) -> Result<()> {
        self.db.connection().execute(
            "INSERT INTO events(project_id,occurred_at_ms,kind,level,message)
             VALUES (?1,?2,'queue_review.progress','info',?3)",
            params![self.project_id, now_ms(), message],
        )?;
        Ok(())
    }

    pub(crate) fn record_planner_review(
        &self,
        model: &ModelConfig,
        started: i64,
        error: Option<&Error>,
        interrupted: bool,
        usage: Option<(crate::storage::usage::TokenUsage, Option<i64>)>,
    ) -> Result<()> {
        let (state, error) = if interrupted {
            ("interrupted", Some("Planner review cancelled".to_owned()))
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
