use super::interventions::{self, Intervention};
use super::lifecycle::{Action, State};
use super::*;
use crate::storage::ordering;

const REOPEN_FORM: &str = "Task changed elsewhere; cancel and reopen this form";
const REFRESH_TASK: &str = "Task changed elsewhere; refresh the task";
pub(crate) const STALE_APPROVAL: &str = "Task changed. Review the draft and approve again";

pub struct PlannedTask {
    pub definition: Definition,
    pub requirements: Vec<dependency::Requirement>,
}

fn checked(tx: &Transaction<'_>, project: i64, target: VersionedTask) -> Result<(String, String)> {
    tx.query_row("SELECT lifecycle, status FROM task_details WHERE project_id = ?1 AND id = ?2 AND row_version = ?3",
        params![project, target.id, target.version], |r| Ok((r.get(0)?, r.get(1)?))).optional()?
        .ok_or_else(|| Error::Conflict(REOPEN_FORM.into()))
}
/// Tasks are editable whenever they are not running or finished. Resume and Retry then
/// continue the work with the new revision.
fn editable(tx: &Transaction<'_>, project: i64, target: VersionedTask) -> Result<()> {
    let lifecycle: String = tx.query_row(
        "SELECT lifecycle FROM tasks WHERE id=?1 AND project_id=?2",
        params![target.id, project],
        |r| r.get(0),
    )?;
    let state = allowed(tx, project, target, Action::Edit)?;
    require(
        matches!(lifecycle.as_str(), "new" | "ready"),
        &state.refusal(Action::Edit),
    )
}
fn insert_revision(
    tx: &Transaction<'_>,
    task: i64,
    number: i64,
    definition: &Definition,
    ready: bool,
    now: i64,
    actor: &Actor,
) -> Result<()> {
    let project: i64 = tx.query_row("SELECT project_id FROM tasks WHERE id = ?1", [task], |r| {
        r.get(0)
    })?;
    let category = categories::pin_for(tx, project, task, definition)?;
    let lenses = lenses::pin_for(tx, project, task, definition)?;
    write_revision(
        tx,
        task,
        number,
        definition,
        (ready, actor),
        now,
        (category.as_ref(), &lenses),
    )
}

pub(super) fn write_revision(
    tx: &Transaction<'_>,
    task: i64,
    number: i64,
    definition: &Definition,
    (ready, actor): (bool, &Actor),
    now: i64,
    (category, lenses): (Option<&categories::Category>, &[lenses::Lens]),
) -> Result<()> {
    definition.validate()?;
    require(
        definition.check_runs == 1 || category.is_some_and(|category| category.checks),
        "Repeat checks require a work category with project checks enabled",
    )?;
    tx.execute("INSERT INTO task_revisions(task_id, revision, lifecycle, kind, title, goal, created_by_kind, created_by, attempt_limit, attempt_timeout_ms, created_at_ms, decided_at_ms, decided_by_kind, decided_by, stage_timeout_ms, check_runs)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![task, number, if ready { "ready" } else { "draft" }, definition.kind.as_str(), definition.title, definition.goal, actor.kind.as_str(), actor.name, definition.attempt_limit, definition.timeout_ms, now,
            ready.then_some(now), ready.then_some(actor.kind.as_str()), ready.then_some(&actor.name), definition.stage_timeout_ms, definition.check_runs])?;
    if let Some(category) = category {
        categories::write_pin(tx, task, number, category)?;
    }
    lenses::write_pin(tx, task, number, lenses)?;
    // Every add and edit, by anyone, is for the planner to review. Its own revisions clear it.
    tx.execute("UPDATE tasks SET planner_review=1 WHERE id=?1", [task])?;
    for (index, criterion) in definition.criteria.iter().enumerate() {
        tx.execute("INSERT INTO acceptance_criteria(task_id, revision, ordinal, description) VALUES (?1, ?2, ?3, ?4)", params![task, number, index as i64 + 1, criterion])?;
    }
    for (role, model) in ROLES.iter().zip(&definition.models) {
        if let Some(model) = model {
            tx.execute("INSERT INTO revision_models(task_id, revision, role, provider, model, effort) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![task, number, role, model.provider, model.model, model.effort])?;
        }
    }
    reversal::open(tx, task, number)
}

/// What became of a finding that was to be filed as a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filing {
    /// Filed as this new draft.
    Filed(i64),
    /// This open task already states the same problem.
    Queued(i64),
    /// Not filed: it states no one-line problem with its place, impact and options.
    Unstated,
}

/// One finding stated as a task of its own: the problem in one line, where it is, what
/// leaving it costs and the ways to fix it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUp {
    pub title: String,
    #[serde(rename = "where")]
    pub location: String,
    pub impact: String,
    pub options: Vec<String>,
}

impl FollowUp {
    /// The longest problem a title states.
    pub const LINE: usize = 100;

    /// The problem in one line, when the finding states one and says where it is, what it
    /// costs and how to fix it. A finding that does not is not worth the owner's review.
    fn line(&self) -> Option<&str> {
        let line = self.title.trim().trim_end_matches('.');
        let stated = !line.is_empty()
            && !line.contains('\n')
            && line.chars().count() <= Self::LINE
            && !self.location.trim().is_empty()
            && !self.impact.trim().is_empty()
            && self.options().next().is_some();
        stated.then_some(line)
    }

    fn options(&self) -> impl Iterator<Item = &str> {
        self.options
            .iter()
            .map(|option| option.trim())
            .filter(|option| !option.is_empty())
    }

    /// The task's description: where, impact and options, and nothing else.
    fn goal(&self) -> String {
        let options: String = self
            .options()
            .enumerate()
            .map(|(index, option)| format!("\n{}. {option}", index + 1))
            .collect();
        format!(
            "Where: {}\nImpact: {}\nOptions:{options}",
            self.location.trim(),
            self.impact.trim()
        )
    }
}

/// The problem a finding's title states, without the tag that names its source: a task
/// (`#N`) or a commit.
fn stated_problem(title: &str) -> &str {
    title
        .strip_prefix("[finding ")
        .or_else(|| title.strip_prefix("[factory report "))
        .and_then(|rest| rest.split_once("] "))
        .filter(|(source, _)| {
            let digits = source.strip_prefix('#').unwrap_or(source);
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .map_or(title, |(_, problem)| problem)
}

/// What an improvement task of a factory report is to move.
pub(super) struct Target<'a> {
    pub report: i64,
    pub metric: &'a str,
    pub baseline: &'a str,
    pub baseline_tasks: i64,
    pub expected: &'a str,
    pub target: &'a str,
}

/// Appends the draft of a factory report that improves one metric of the project that owns
/// the problem, once for one problem. The planner's review then approves or holds it like any
/// other task.
pub(super) fn file_improvement(
    tx: &Transaction<'_>,
    project: i64,
    defaults: &[Option<ModelConfig>; 4],
    finding: &FollowUp,
    target: &Target<'_>,
    actor: &Actor,
) -> Result<Filing> {
    let Some(problem) = finding.line() else {
        return Ok(Filing::Unstated);
    };
    if let Some(id) = open_task_stating(tx, project, problem)? {
        return Ok(Filing::Queued(id));
    }
    let measured = format!(
        "Metric: {} per delivered task. Baseline: {} over {} delivered task(s) when report #{} was written. Expected: {} (target {}).",
        target.metric,
        target.baseline,
        target.baseline_tasks,
        target.report,
        target.expected.trim(),
        target.target,
    );
    let definition = Definition {
        title: format!("[factory report #{}] {problem}", target.report),
        goal: format!("{}\n{measured}", finding.goal()),
        kind: Kind::Ai,
        category: None,
        lenses: None,
        criteria: vec![
            "The problem is fixed, or shown with evidence not to apply.".into(),
            format!(
                "The change targets {} per delivered task (baseline {}, expected {}); a later factory report measures whether it moved.",
                target.metric, target.baseline, target.target
            ),
        ],
        models: defaults.clone(),
        attempt_limit: Some(3),
        timeout_ms: None,
        stage_timeout_ms: None,
        check_runs: 1,
    };
    let key = ordering::keys_before(tx, project, None, 1)?.remove(0);
    let now = now_ms();
    tx.execute("INSERT INTO tasks(project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms) VALUES (?1,?2,'new','planner',?3,?3)",
        params![project, key, now])?;
    let id = tx.last_insert_rowid();
    insert_revision(tx, id, 1, &definition, false, now, actor)?;
    event(
        tx,
        project,
        id,
        now,
        "task.created",
        &format!(
            "#{id} improvement draft of factory report #{}: {}",
            target.report, definition.title
        ),
    )?;
    Ok(Filing::Filed(id))
}

/// Appends the draft that reconciles a decision commit made outside ktask.
pub(super) fn file_reconciliation(
    tx: &Transaction<'_>,
    project: i64,
    defaults: &[Option<ModelConfig>; 4],
    commit: &str,
    finding: &FollowUp,
    actor: &Actor,
) -> Result<Filing> {
    let Some(problem) = finding.line() else {
        return Ok(Filing::Unstated);
    };
    if let Some(id) = open_task_stating(tx, project, problem)? {
        return Ok(Filing::Queued(id));
    }
    let definition = Definition {
        title: format!("[finding {commit}] {problem}"),
        goal: finding.goal(),
        kind: Kind::Ai,
        category: None,
        lenses: None,
        criteria: vec![format!(
            "The decision documents, knowledge and code state one decision about what commit {commit} changed, or it is shown with evidence to contradict nothing."
        )],
        models: defaults.clone(),
        attempt_limit: Some(3),
        timeout_ms: None,
        stage_timeout_ms: None,
        check_runs: 1,
    };
    let key = ordering::keys_before(tx, project, None, 1)?.remove(0);
    let now = now_ms();
    tx.execute("INSERT INTO tasks(project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms) VALUES (?1,?2,'new','planner',?3,?3)",
        params![project, key, now])?;
    let id = tx.last_insert_rowid();
    insert_revision(tx, id, 1, &definition, false, now, actor)?;
    event(
        tx,
        project,
        id,
        now,
        "task.created",
        &format!(
            "#{id} draft to reconcile commit {commit}: {}",
            definition.title
        ),
    )?;
    Ok(Filing::Filed(id))
}

/// The oldest open task that states the problem `title` states, whichever task filed it.
fn open_task_stating(db: &Connection, project: i64, title: &str) -> Result<Option<i64>> {
    let problem = |title: &str| {
        stated_problem(title.trim())
            .trim_end_matches('.')
            .to_lowercase()
    };
    let wanted = problem(title);
    let open: Vec<(i64, String)> = db
        .prepare(
            "SELECT id, title FROM task_details WHERE project_id=?1
             AND lifecycle IN ('new','ready','blocked') ORDER BY id",
        )?
        .query_map(params![project], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(open
        .into_iter()
        .find_map(|(id, title)| (problem(&title) == wanted).then_some(id)))
}

/// Appends a draft to the end of the queue as follow-up work of `origin` (task, attempt).
fn insert_follow_up(
    tx: &Transaction<'_>,
    project: i64,
    (origin_task, origin_attempt): (i64, i64),
    definition: &Definition,
    actor: &str,
) -> Result<i64> {
    let key = ordering::keys_before(tx, project, None, 1)?.remove(0);
    let now = now_ms();
    tx.execute("INSERT INTO tasks(project_id,order_key,lifecycle,origin,origin_task_id,origin_attempt_id,created_at_ms,updated_at_ms) VALUES (?1,?2,'new','worker',?3,?4,?5,?5)",
        params![project,key,origin_task,origin_attempt,now])?;
    let id = tx.last_insert_rowid();
    insert_revision(
        tx,
        id,
        1,
        definition,
        false,
        now,
        &Actor {
            kind: ActorKind::Ai,
            name: actor.to_owned(),
        },
    )?;
    event(
        tx,
        project,
        id,
        now,
        "task.created",
        &format!(
            "#{id} follow-up draft from task #{origin_task}, attempt #{origin_attempt}: {}",
            definition.title
        ),
    )?;
    Ok(id)
}

impl Service {
    /// A worker capability can only append a draft to the end of the queue.
    pub fn file_follow_up(
        &mut self,
        token: &str,
        expected_task: i64,
        expected_attempt: i64,
        definition: &Definition,
    ) -> Result<Filing> {
        require(!token.trim().is_empty(), "Worker token is required")?;
        definition.validate()?;
        self.validate_definition_models(definition)?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let source: Option<(i64, i64, String)> = tx.query_row(
            "SELECT a.task_id, a.id, s.role FROM attempts a JOIN current_tasks t ON t.id=a.task_id AND t.project_id=a.project_id JOIN attempt_steps s ON s.attempt_id=a.id AND s.role IN ('execution','remediation') AND s.state='running' WHERE a.project_id=?1 AND a.execution_token=?2 AND a.state='running'",
            params![self.project_id, token],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?;
        let (origin_task, origin_attempt, role) = source.ok_or_else(|| {
            Error::Conflict(
                "Worker callback requires an active execution attempt on current task".into(),
            )
        })?;
        require(
            origin_task == expected_task && origin_attempt == expected_attempt,
            "Worker callback source changed",
        )?;
        // A turn repeated after an interruption files what it filed before only once.
        if let Some(id) = open_task_stating(&tx, self.project_id, &definition.title)? {
            return Ok(Filing::Queued(id));
        }
        let by = if role == "remediation" {
            "remediator"
        } else {
            "worker"
        };
        let id = insert_follow_up(
            &tx,
            self.project_id,
            (origin_task, origin_attempt),
            definition,
            &format!("{by} attempt #{origin_attempt}"),
        )?;
        tx.commit()?;
        Ok(Filing::Filed(id))
    }
    /// The open tasks of the queue other than `task`, for the final judge: a finding one of
    /// them already covers is not deferred again.
    pub fn queue_digest(&self, task: i64) -> Result<String> {
        let mut statement = self.db.connection().prepare(
            "SELECT id, title, lifecycle FROM task_details WHERE project_id=?1 AND id<>?2
             AND lifecycle IN ('new','ready','blocked') ORDER BY order_key LIMIT 200",
        )?;
        let rows = statement
            .query_map(params![self.project_id, task], |r| {
                Ok(format!(
                    "\n#{} {}{}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    if r.get::<_, String>(2)? == "new" {
                        " (draft)"
                    } else {
                        ""
                    }
                ))
            })?
            .collect::<rusqlite::Result<String>>()?;
        Ok(if rows.is_empty() {
            "\nQueued tasks: none.".into()
        } else {
            format!("\nQueued tasks (never defer what one of these already covers):{rows}")
        })
    }

    /// The findings the final judge threw away in any round, attempt or revision of `task`,
    /// oldest first and without repeats: the first line of each. Reviewers and judges are
    /// shown them, and one raised again unchanged is dropped again.
    pub fn dropped_findings(&self, task: i64) -> Result<Vec<String>> {
        let mut statement = self.db.connection().prepare(
            "SELECT report FROM attempt_steps WHERE task_id=?1 AND project_id=?2
             AND role='validation' AND report LIKE '%Dropped: %' ORDER BY id",
        )?;
        let reports = statement
            .query_map(params![task, self.project_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut dropped: Vec<String> = Vec::new();
        for line in reports.iter().flat_map(|report| report.lines()) {
            if let Some(finding) = line.strip_prefix("Dropped: ") {
                let finding = finding.trim().to_owned();
                if !finding.is_empty() && !dropped.contains(&finding) {
                    dropped.push(finding);
                }
            }
        }
        Ok(dropped)
    }

    /// Files one finding of `by` (the final judge or the remediator) as its own draft at the
    /// end of the queue, for the owner to approve. Its title names the task it was found in
    /// and states the problem; its description says where, the impact and the options. An
    /// open task that states the same problem is the same finding: it is named instead, so a
    /// finding raised in every round is filed once. A finding without a one-line problem is
    /// not filed.
    pub fn file_finding(
        &mut self,
        run: &execution::Run,
        by: &str,
        finding: &FollowUp,
    ) -> Result<Filing> {
        let Some(problem) = finding.line() else {
            return Ok(Filing::Unstated);
        };
        if let Some(id) = open_task_stating(self.db.connection(), self.project_id, problem)? {
            return Ok(Filing::Queued(id));
        }
        let definition = Definition {
            title: format!("[finding #{}] {problem}", run.task),
            goal: finding.goal(),
            kind: run.definition.kind,
            category: run.definition.category.clone(),
            lenses: run.definition.lenses.clone(),
            criteria: vec!["The problem is fixed, or shown with evidence not to apply.".into()],
            models: self.defaults()?,
            attempt_limit: Some(3),
            timeout_ms: run.definition.timeout_ms,
            stage_timeout_ms: run.definition.stage_timeout_ms,
            check_runs: 1,
        };
        self.validate_definition_models(&definition)?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = insert_follow_up(
            &tx,
            self.project_id,
            (run.task, run.attempt),
            &definition,
            &format!("{by}, attempt #{}", run.attempt),
        )?;
        tx.commit()?;
        Ok(Filing::Filed(id))
    }

    /// Automatic judge handoffs share one durable budget, including inserted prerequisites.
    pub fn automatic_replans(&self, task: i64) -> Result<i64> {
        let count = self.db.connection().query_row(
            "SELECT root.automatic_replans FROM tasks current JOIN tasks root ON root.id=coalesce(current.recovery_root_id,current.id) WHERE current.id=?1 AND current.project_id=?2",
            params![task, self.project_id], |row| row.get(0),
        )?;
        Ok(count)
    }

    pub fn record_automatic_replan(&mut self, task: i64) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let root: i64 = tx.query_row(
            "SELECT coalesce(recovery_root_id,id) FROM tasks WHERE id=?1 AND project_id=?2",
            params![task, self.project_id],
            |row| row.get(0),
        )?;
        require(tx.execute(
            "UPDATE tasks SET automatic_replans=automatic_replans+1 WHERE id=?1 AND project_id=?2 AND automatic_replans<10",
            params![root, self.project_id],
        )? == 1, "Automatic recovery exhausted after 10 judge replans; edit current or apply manual remediation")?;
        tx.commit()?;
        Ok(())
    }
    /// Replace pending work or failed current with planner tasks in one transaction.
    pub fn apply_breakdown(
        &mut self,
        target: VersionedTask,
        subtasks: &[PlannedTask],
        reason: &str,
        ready: bool,
    ) -> Result<Vec<i64>> {
        require(!subtasks.is_empty(), "Breakdown needs subtasks")?;
        require(!reason.trim().is_empty(), "Breakdown needs a reason")?;
        for subtask in subtasks {
            subtask.definition.validate()?;
            self.validate_definition_models(&subtask.definition)?;
            require(
                subtask.requirements.len() <= 16,
                "Task can have at most 16 requirements",
            )?;
            for requirement in &subtask.requirements {
                requirement.validate()?;
            }
        }
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Breaking a task down supersedes it, so only Pending work qualifies.
        allowed(&tx, self.project_id, target, Action::Supersede)?;
        let keys = ordering::keys_before(&tx, self.project_id, Some(target.id), subtasks.len())?;
        let now = now_ms();
        let planner = Actor {
            kind: ActorKind::Ai,
            name: "planner".into(),
        };
        let mut ids = Vec::new();
        for (subtask, key) in subtasks.iter().zip(keys) {
            tx.execute("INSERT INTO tasks(project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms) VALUES (?1,?2,?3,'planner',?4,?4)", params![self.project_id,key,if ready {"ready"} else {"new"},now])?;
            let id = tx.last_insert_rowid();
            insert_revision(&tx, id, 1, &subtask.definition, ready, now, &planner)?;
            for requirement in &subtask.requirements {
                requirement.insert_planned(&tx, self.project_id, id, now)?;
            }
            tx.execute(
                "UPDATE task_revisions SET change_reason=?2 WHERE task_id=?1 AND revision=1",
                params![id, reason],
            )?;
            event(&tx, self.project_id, id, now, "task.planned", reason)?;
            ids.push(id);
        }
        tx.execute("UPDATE tasks SET lifecycle='superseded', stop_after_completion=0, closed_at_ms=max(created_at_ms,?2), resolution_reason=?3, resolved_by_kind='ai', resolved_by='planner' WHERE id=?1", params![target.id,now,reason])?;
        lifecycle_event(
            &tx,
            target.id,
            "closed",
            Some("superseded"),
            ("ai", "planner"),
            reason,
            now,
        )?;
        bump(&tx, target, now)?;
        event(
            &tx,
            self.project_id,
            target.id,
            now,
            "task.superseded",
            reason,
        )?;
        interventions::record(
            &tx,
            self.project_id,
            target.id,
            &self.actor,
            Intervention::Breakdown,
        )?;
        tx.commit()?;
        Ok(ids)
    }
    /// Apply a validated remediation proposal atomically to failed current.
    pub fn apply_remediation(
        &mut self,
        target: VersionedTask,
        repairs: &[Definition],
        reason: &str,
        ready: bool,
    ) -> Result<Vec<i64>> {
        require(
            !reason.trim().is_empty(),
            "A remediation reason is required",
        )?;
        require(!repairs.is_empty(), "Choose a remediation strategy")?;
        let existing = self
            .task(target.id)?
            .ok_or_else(|| Error::Conflict("Task disappeared".into()))?
            .definition()
            .definition
            .clone();
        self.validate_definition_models(&existing)?;
        for definition in repairs {
            self.validate_definition_models(definition)?;
        }
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (lifecycle, status) = checked(&tx, self.project_id, target)?;
        // The remediator applies its plan after ending the attempt it took over.
        require(
            lifecycle == "ready" && matches!(status.as_str(), "ready" | "failed"),
            "Only a stopped current task can be remediated",
        )?;
        let current: Option<i64> = tx
            .query_row(
                "SELECT id FROM current_tasks WHERE project_id=?1",
                [self.project_id],
                |r| r.get(0),
            )
            .optional()?;
        require(
            current == Some(target.id),
            "Only failed current can be remediated",
        )?;
        let now = now_ms();
        let remediator = Actor {
            kind: ActorKind::Ai,
            name: "remediator".into(),
        };
        let mut ids = Vec::new();
        for definition in repairs {
            definition.validate()?;
        }
        let used: i64 = tx.query_row(
            "SELECT attempts_used FROM task_details WHERE id=?1",
            [target.id],
            |row| row.get(0),
        )?;
        if existing.attempt_limit.is_some_and(|limit| limit <= used) {
            let mut revised = existing.clone();
            revised.attempt_limit = Some(used.saturating_add(1));
            let number: i64 = tx.query_row(
                "SELECT max(revision)+1 FROM task_revisions WHERE task_id=?1",
                [target.id],
                |row| row.get(0),
            )?;
            insert_revision(&tx, target.id, number, &revised, true, now, &remediator)?;
            tx.execute(
                "UPDATE task_revisions SET change_reason=?3 WHERE task_id=?1 AND revision=?2",
                params![
                    target.id,
                    number,
                    "One bounded retry after prerequisite work"
                ],
            )?;
            bump(&tx, target, now)?;
            event(
                &tx,
                self.project_id,
                target.id,
                now,
                "remediation.retry_reserved",
                "One bounded retry reserved in a new revision; earlier attempts and failures retained",
            )?;
        }
        let keys = ordering::keys_before(&tx, self.project_id, Some(target.id), repairs.len())?;
        for (definition, key) in repairs.iter().zip(keys) {
            tx.execute("INSERT INTO tasks(project_id,order_key,lifecycle,origin,recovery_root_id,created_at_ms,updated_at_ms) VALUES (?1,?2,?3,'remediator',(SELECT coalesce(recovery_root_id,id) FROM tasks WHERE id=?5),?4,?4)", params![self.project_id,key,if ready {"ready"} else {"new"},now,target.id])?;
            let id = tx.last_insert_rowid();
            insert_revision(&tx, id, 1, definition, ready, now, &remediator)?;
            tx.execute(
                "UPDATE task_revisions SET change_reason=?2 WHERE task_id=?1 AND revision=1",
                params![id, reason],
            )?;
            event(
                &tx,
                self.project_id,
                id,
                now,
                "task.remediation_inserted",
                reason,
            )?;
            ids.push(id);
        }

        interventions::drop_wait(&tx, target.id)?;
        if let Some(first) = ids.first() {
            tx.execute("UPDATE attempt_delivery SET handoff_target=?2 WHERE handoff_target=?1 AND handoff_claimed_by IS NULL AND attempt_id IN (SELECT id FROM attempts WHERE project_id=?3 AND state IN ('failed','interrupted'))",params![target.id,first,self.project_id])?;
        }
        tx.commit()?;
        Ok(ids)
    }
    /// Atomic batch command, also used for imports. No partially imported queue on failure.
    pub fn create(
        &mut self,
        definitions: &[Definition],
        before: Option<i64>,
        ready: bool,
    ) -> Result<Vec<i64>> {
        self.create_with_origin(
            definitions,
            before,
            ready,
            match self.actor.kind {
                ActorKind::Human => "human",
                ActorKind::Ai => "planner",
            },
        )
    }
    pub fn import(&mut self, definitions: &[Definition], before: Option<i64>) -> Result<Vec<i64>> {
        self.create_with_origin(definitions, before, true, "import")
    }
    fn create_with_origin(
        &mut self,
        definitions: &[Definition],
        before: Option<i64>,
        ready: bool,
        origin: &str,
    ) -> Result<Vec<i64>> {
        require(!definitions.is_empty(), "No tasks to create")?;
        for definition in definitions {
            self.validate_definition_models(definition)?;
        }
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let keys = ordering::keys_before(&tx, self.project_id, before, definitions.len())?;
        let now = now_ms();
        let mut ids = Vec::new();
        for (definition, key) in definitions.iter().zip(keys) {
            tx.execute("INSERT INTO tasks(project_id, order_key, lifecycle, origin, created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?5, ?4, ?4)", params![self.project_id, key, if ready { "ready" } else { "new" }, now, origin])?;
            let id = tx.last_insert_rowid();
            insert_revision(&tx, id, 1, definition, ready, now, &self.actor)?;
            event(
                &tx,
                self.project_id,
                id,
                now,
                "task.created",
                &format!("#{id} created: {}", definition.title),
            )?;
            ids.push(id);
        }
        tx.commit()?;
        Ok(ids)
    }

    pub fn revise(
        &mut self,
        target: VersionedTask,
        definition: &Definition,
        ready: bool,
    ) -> Result<()> {
        let actor = self.actor.clone();
        self.revise_as(target, definition, ready, &actor, None)
    }
    /// A revision by an explicit actor, such as the remediator, with its reason recorded.
    pub fn revise_as(
        &mut self,
        target: VersionedTask,
        definition: &Definition,
        ready: bool,
        actor: &Actor,
        reason: Option<&str>,
    ) -> Result<()> {
        self.validate_definition_models(definition)?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        editable(&tx, self.project_id, target)?;
        let (number, old_kind): (i64, String) = tx.query_row(
            "SELECT revision + 1, kind FROM task_revisions WHERE task_id = ?1 ORDER BY revision DESC LIMIT 1",
            [target.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let attempted = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts WHERE task_id=?1)",
            [target.id],
            |r| r.get::<_, bool>(0),
        )?;
        require(
            !attempted || old_kind == definition.kind.as_str(),
            "Keep the kind of an attempted task",
        )?;
        if attempted {
            // Another category would change which checks gate the work already started.
            let old = categories::pinned(
                &tx,
                target.id,
                number - 1,
                Kind::parse(&old_kind).unwrap_or(Kind::Human),
            )?;
            let new = categories::pin_for(&tx, self.project_id, target.id, definition)?;
            require(
                old.map(|c| c.name.to_lowercase()) == new.map(|c| c.name.to_lowercase()),
                "Keep the category of an attempted task",
            )?;
        }
        let now = now_ms();
        insert_revision(&tx, target.id, number, definition, ready, now, actor)?;
        if let Some(reason) = reason {
            tx.execute(
                "UPDATE task_revisions SET change_reason=?3 WHERE task_id=?1 AND revision=?2",
                params![target.id, number, reason],
            )?;
        }
        if ready {
            tx.execute(
                "UPDATE tasks SET lifecycle = 'ready' WHERE id = ?1",
                [target.id],
            )?;
        }
        bump(&tx, target, now)?;
        event(
            &tx,
            self.project_id,
            target.id,
            now,
            "revision.created",
            &reason.map_or_else(
                || format!("#{} revision {number} saved", target.id),
                |reason| {
                    format!(
                        "#{} revision {number} saved by {}: {reason}",
                        target.id, actor.name
                    )
                },
            ),
        )?;
        interventions::record(&tx, self.project_id, target.id, actor, Intervention::Edit)?;
        tx.commit()?;
        Ok(())
    }

    pub fn decide(&mut self, target: VersionedTask, approve: bool, reason: &str) -> Result<()> {
        self.decide_pending(target, None, approve, reason)
    }

    /// A screen can only decide the revision it showed, at the task version it read.
    pub(crate) fn decide_revision(
        &mut self,
        target: VersionedTask,
        revision: i64,
        approve: bool,
        reason: &str,
    ) -> Result<()> {
        self.decide_pending(target, Some(revision), approve, reason)
    }

    fn decide_pending(
        &mut self,
        target: VersionedTask,
        expected_revision: Option<i64>,
        approve: bool,
        reason: &str,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        decide_in(
            &tx,
            self.project_id,
            &self.actor,
            target,
            expected_revision,
            approve,
            reason,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn move_before(&mut self, target: VersionedTask, before: Option<i64>) -> Result<()> {
        self.move_task(target, before, None)
    }

    /// Commit the same gap the owner previewed, even when other clients edit the queue.
    pub fn move_between(
        &mut self,
        target: VersionedTask,
        after: Option<i64>,
        before: Option<i64>,
    ) -> Result<()> {
        self.move_task(target, before, Some(after))
    }

    fn move_task(
        &mut self,
        target: VersionedTask,
        before: Option<i64>,
        expected_after: Option<Option<i64>>,
    ) -> Result<()> {
        require(
            before != Some(target.id),
            "Cannot move a task before itself",
        )?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(&tx, self.project_id, target, Action::Move)?;
        let key = ordering::keys_before(&tx, self.project_id, before, 1)?.remove(0);
        if let Some(expected) = expected_after {
            // The allocation key is in the requested gap. Historical tasks contribute
            // allocation keys but are not execution neighbors.
            let after = tx
                .query_row(
                    "SELECT id FROM tasks WHERE project_id = ?1 AND id <> ?2
                 AND closed_at_ms IS NULL AND order_key < ?3 ORDER BY order_key DESC LIMIT 1",
                    params![self.project_id, target.id, key],
                    |r| r.get(0),
                )
                .optional()?;
            require(
                after == expected,
                "Queue position changed elsewhere; cancel and reopen Move mode",
            )?;
        }
        tx.execute(
            "UPDATE tasks SET order_key = ?2 WHERE id = ?1",
            params![target.id, key],
        )?;
        let now = now_ms();
        bump(&tx, target, now)?;
        event(
            &tx,
            self.project_id,
            target.id,
            now,
            "task.moved",
            &format!("#{} moved", target.id),
        )?;
        interventions::record(
            &tx,
            self.project_id,
            target.id,
            &self.actor,
            Intervention::Move,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Set the scheduling marker on this exact unfinished task.
    pub fn set_stop_after(&mut self, target: VersionedTask, enabled: bool) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(&tx, self.project_id, target, Action::SetStopAfter)?;
        let changed = tx.execute(
            "UPDATE tasks SET stop_after_completion=?2 WHERE id=?1 AND stop_after_completion<>?2",
            params![target.id, enabled],
        )?;
        if changed != 0 {
            let now = now_ms();
            // The marker is independent of definition and attempt admission. A marker edit
            // can serialize with completion without invalidating an in-flight launch.
            event(
                &tx,
                self.project_id,
                target.id,
                now,
                "task.stop_after",
                if enabled {
                    "Stop after completion set"
                } else {
                    "Stop after completion cleared"
                },
            )?;
            interventions::record(
                &tx,
                self.project_id,
                target.id,
                &self.actor,
                Intervention::StopAfter,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Pending only: give up on the task. It moves to History with any earlier attempts.
    pub fn cancel(&mut self, target: VersionedTask, reason: &str) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(&tx, self.project_id, target, Action::Cancel)?;
        let reason = reason_or(reason, "Cancelled", &self.actor);
        close(
            &tx,
            self.project_id,
            &self.actor,
            target,
            "cancelled",
            &reason,
            now_ms(),
        )?;
        interventions::record(
            &tx,
            self.project_id,
            target.id,
            &self.actor,
            Intervention::Cancel,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Pending only: record that other tasks of this project replace this one.
    pub fn supersede(&mut self, target: VersionedTask, by: &[i64], reason: &str) -> Result<()> {
        require(
            !by.is_empty(),
            "Supersede needs at least one replacing task (--by ID)",
        )?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(&tx, self.project_id, target, Action::Supersede)?;
        for &id in by {
            require(id != target.id, "A task cannot supersede itself")?;
            require(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND project_id=?2)",
                    params![id, self.project_id],
                    |r| r.get::<_, bool>(0),
                )?,
                &format!("Task #{id} is not in this project"),
            )?;
            tx.execute("INSERT OR IGNORE INTO task_links(project_id,task_id,related_task_id,kind) VALUES (?1,?2,?3,'replaces')", params![self.project_id,id,target.id])?;
        }
        let list = by
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ");
        let reason = if reason.trim().is_empty() {
            format!("Superseded by {list}")
        } else {
            format!("Superseded by {list}: {}", reason.trim())
        };
        close(
            &tx,
            self.project_id,
            &self.actor,
            target,
            "superseded",
            &reason,
            now_ms(),
        )?;
        interventions::record(
            &tx,
            self.project_id,
            target.id,
            &self.actor,
            Intervention::Supersede,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// A finished task runs again as a new Pending task with the same definition, linked
    /// to the original. The original and its attempts stay in History unchanged.
    pub fn copy_to_queue(&mut self, target: VersionedTask, before: Option<i64>) -> Result<i64> {
        let task = self
            .task(target.id)?
            .filter(|t| t.version == target.version)
            .ok_or_else(|| Error::Conflict(REFRESH_TASK.into()))?;
        task.require(Action::CopyToQueue)?;
        let definition = task.definition().definition.clone();
        let ready = matches!(self.actor.kind, ActorKind::Human);
        let id = self.create(&[definition], before, ready)?.remove(0);
        self.db.connection().execute("INSERT INTO task_links(project_id,task_id,related_task_id,kind) VALUES (?1,?2,?3,'derived_from')", params![self.project_id,id,target.id])?;
        interventions::record(
            self.db.connection(),
            self.project_id,
            target.id,
            &self.actor,
            Intervention::Copy,
        )?;
        Ok(id)
    }
}

/// Approves or rejects the pending revision, for the owner and for the planner alike.
pub(super) fn decide_in(
    tx: &Transaction<'_>,
    project: i64,
    actor: &Actor,
    target: VersionedTask,
    expected_revision: Option<i64>,
    approve: bool,
    reason: &str,
) -> Result<()> {
    let action = if approve {
        Action::Approve
    } else {
        Action::Reject
    };
    let stale = if approve {
        STALE_APPROVAL
    } else if expected_revision.is_some() {
        REOPEN_FORM
    } else {
        REFRESH_TASK
    };
    allowed_with_conflict(tx, project, target, action, stale)?;
    let revision: Option<i64> = tx.query_row(
        "SELECT pending_revision FROM task_details WHERE id = ?1",
        [target.id],
        |r| r.get(0),
    )?;
    let revision = revision.ok_or_else(|| Error::Conflict("No pending revision".into()))?;
    if expected_revision.is_some_and(|expected| expected != revision) {
        let message = if approve {
            STALE_APPROVAL
        } else {
            "Pending revision changed; cancel and reopen this form"
        };
        return Err(Error::Conflict(message.into()));
    }
    require(approve || !reason.trim().is_empty(), "A reason is required")?;
    let now = now_ms();
    tx.execute("UPDATE task_revisions SET lifecycle = ?3, decided_at_ms = max(created_at_ms, ?4), decided_by_kind = ?6, decided_by = ?7, change_reason = ?5 WHERE task_id = ?1 AND revision = ?2",
        params![target.id, revision, if approve { "ready" } else { "rejected" }, now, reason, actor.kind.as_str(), actor.name])?;
    let has_ready: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_revisions WHERE task_id = ?1 AND lifecycle = 'ready')",
        [target.id],
        |r| r.get(0),
    )?;
    if has_ready {
        // A decided revision makes a stopped task Pending: the next Run starts fresh.
        tx.execute(
            "UPDATE tasks SET lifecycle = 'ready', reset_pending = CASE WHEN EXISTS(SELECT 1 FROM attempts WHERE task_id = ?1 AND state IN ('running','paused','waiting')) THEN reset_pending ELSE 1 END WHERE id = ?1",
            [target.id],
        )?;
    } else {
        tx.execute("UPDATE tasks SET lifecycle = 'cancelled', stop_after_completion=0, closed_at_ms = max(created_at_ms, ?2), resolution_reason = ?3, resolved_by_kind = ?4, resolved_by = ?5 WHERE id = ?1", params![target.id, now, reason, actor.kind.as_str(), actor.name])?;
        lifecycle_event(
            tx,
            target.id,
            "closed",
            Some("cancelled"),
            (actor.kind.as_str(), &actor.name),
            reason,
            now,
        )?;
    }
    bump(tx, target, now)?;
    event(
        tx,
        project,
        target.id,
        now,
        "revision.decided",
        &format!(
            "#{} revision {revision} {} by {}: {}",
            target.id,
            if approve { "approved" } else { "rejected" },
            actor.kind.as_str(),
            actor.name
        ),
    )?;
    let decision = if approve {
        Intervention::Approve
    } else {
        Intervention::Reject
    };
    interventions::record(tx, project, target.id, actor, decision)?;
    Ok(())
}

/// Refuse the planner's `action` unless this exact task version's state allows it.
pub(super) fn planner_allowed(
    tx: &Transaction<'_>,
    project: i64,
    target: VersionedTask,
    action: Action,
) -> Result<()> {
    let state = state_of(tx, project, target, REFRESH_TASK)?;
    require(state.planner_allows(action), &state.refusal(action))
}

/// Refuse `action` unless this exact task version's state offers it.
pub(super) fn allowed(
    tx: &Transaction<'_>,
    project: i64,
    target: VersionedTask,
    action: Action,
) -> Result<State> {
    allowed_with_conflict(tx, project, target, action, REFRESH_TASK)
}

fn allowed_with_conflict(
    tx: &Transaction<'_>,
    project: i64,
    target: VersionedTask,
    action: Action,
    stale: &str,
) -> Result<State> {
    let state = state_of(tx, project, target, stale)?;
    require(state.allows(action), &state.refusal(action))?;
    Ok(state)
}

fn state_of(
    tx: &Transaction<'_>,
    project: i64,
    target: VersionedTask,
    stale: &str,
) -> Result<State> {
    let status: String = tx
        .query_row(
            "SELECT status FROM task_details WHERE project_id=?1 AND id=?2 AND row_version=?3",
            params![project, target.id, target.version],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict(stale.into()))?;
    Ok(State::of(&status))
}

/// The owner's reason, or who did it when none was given.
pub(super) fn reason_or(reason: &str, verb: &str, actor: &Actor) -> String {
    if reason.trim().is_empty() {
        format!("{verb} by {}", actor.name)
    } else {
        reason.trim().to_owned()
    }
}

/// What happened, with the owner's reason: "Stopped: too slow", or "Stopped by owner".
pub(super) fn labelled(reason: &str, verb: &str, actor: &Actor) -> String {
    if reason.trim().is_empty() {
        format!("{verb} by {}", actor.name)
    } else {
        format!("{verb}: {}", reason.trim())
    }
}

/// Move a task to History with its final lifecycle; attempts and evidence are untouched.
pub(super) fn close(
    tx: &Transaction<'_>,
    project: i64,
    actor: &Actor,
    target: VersionedTask,
    lifecycle: &str,
    reason: &str,
    now: i64,
) -> Result<()> {
    tx.execute("UPDATE tasks SET lifecycle = ?2, stop_after_completion=0, closed_at_ms = max(created_at_ms, ?3), resolution_reason = ?4, resolved_by_kind = ?5, resolved_by = ?6 WHERE id = ?1", params![target.id, lifecycle, now, reason, actor.kind.as_str(), actor.name])?;
    lifecycle_event(
        tx,
        target.id,
        "closed",
        Some(lifecycle),
        (actor.kind.as_str(), &actor.name),
        reason,
        now,
    )?;
    bump(tx, target, now)?;
    event(
        tx,
        project,
        target.id,
        now,
        "task.resolved",
        &format!("#{} {lifecycle}: {reason}", target.id),
    )
}

pub(super) fn lifecycle_event(
    tx: &Transaction<'_>,
    task: i64,
    action: &str,
    outcome: Option<&str>,
    actor: (&str, &str),
    reason: &str,
    now: i64,
) -> Result<()> {
    tx.execute("INSERT INTO task_lifecycle_events(task_id,action,outcome,actor_kind,actor,reason,occurred_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7)", params![task,action,outcome,actor.0,actor.1,reason,now])?;
    Ok(())
}

#[cfg(test)]
mod finding_tests {
    use super::{FollowUp, stated_problem};

    fn finding(title: &str) -> FollowUp {
        FollowUp {
            title: title.into(),
            location: " src/export.rs, write_rows ".into(),
            impact: "The last row is lost.".into(),
            options: vec![" Write the row before closing. ".into(), "  ".into()],
        }
    }

    #[test]
    fn a_finding_is_a_task_only_with_a_one_line_problem_its_place_impact_and_an_option() {
        let stated = finding(" Export drops the last row. ");
        assert_eq!(stated.line(), Some("Export drops the last row"));
        assert_eq!(
            stated.goal(),
            "Where: src/export.rs, write_rows\nImpact: The last row is lost.\nOptions:\n1. Write the row before closing."
        );
        assert_eq!(finding("  ").line(), None);
        assert_eq!(finding("Export drops rows\nand more").line(), None);
        let limit = "x".repeat(FollowUp::LINE);
        assert_eq!(finding(&limit).line(), Some(limit.as_str()));
        assert_eq!(finding(&format!("{limit}x")).line(), None);
        for blank in [
            FollowUp {
                location: " ".into(),
                ..finding("Export drops the last row")
            },
            FollowUp {
                impact: String::new(),
                ..finding("Export drops the last row")
            },
            FollowUp {
                options: vec![" ".into()],
                ..finding("Export drops the last row")
            },
        ] {
            assert_eq!(blank.line(), None, "{blank:?}");
        }
    }

    #[test]
    fn the_same_problem_is_recognised_whatever_task_its_title_names() {
        assert_eq!(
            stated_problem("[finding #12] Export drops the last row"),
            "Export drops the last row"
        );
        assert_eq!(
            stated_problem("Export drops the last row"),
            "Export drops the last row"
        );
        assert_eq!(stated_problem("[finding #x] Export"), "[finding #x] Export");
        assert_eq!(stated_problem("[finding #] Export"), "[finding #] Export");
    }
}
