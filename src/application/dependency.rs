//! Durable local prerequisites and their resolution.
use super::{
    Service, VersionedTask,
    execution::Run,
    interventions::{self, Intervention},
    lifecycle, now_ms, require,
};
use crate::instance::Paths;
use crate::storage::{Error, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

mod version;
pub use version::VersionBound;

/// What the setup requirement observes once the admission check passes again.
pub(crate) const SETUP_AVAILABLE: &str = "Project setup is now available";
pub(crate) const INTERRUPTED_RECHECK: &str = "Dependency remediator was interrupted.";
pub(crate) const PROJECT_SETUP: &str = "Project execution setup";
pub(crate) const UNVERIFIED_RESUME: &str =
    "Unverified worker dependency request. Resume to verify it against the task";
pub(crate) const REQUESTED_EVENT: &str = "dependency.requested";
pub(crate) const NO_VERSION_REASON: &str = "no reason given";
const REQUEST_DETAILS_SEPARATOR: &str = " required for ";

pub(crate) fn versioned_request_details_start(
    message: &str,
    workflow_key: Option<&str>,
) -> Option<usize> {
    workflow_key?
        .parse::<usize>()
        .ok()
        .filter(|&start| message.is_char_boundary(start))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub kind: String,
    pub item: String,
    pub version: Option<String>,
    #[serde(default)]
    pub version_bound: VersionBound,
    pub version_reason: Option<String>,
    pub scope: String,
    pub stage: String,
    pub reproduction: String,
}

#[derive(Debug)]
pub(crate) enum InvalidRequirement {
    VersionReason(String),
    Field(Error),
}

impl InvalidRequirement {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::VersionReason(message) => message,
            Self::Field(error) => error.into_message(),
        }
    }
}

impl From<Error> for InvalidRequirement {
    fn from(error: Error) -> Self {
        Self::Field(error)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Dependency {
    pub id: i64,
    pub requirement: Requirement,
    pub state: String,
    pub requested_by_kind: String,
    pub requested_by: String,
    pub observed: Option<String>,
    pub version_dropped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub necessity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub necessity_reason: Option<String>,
    #[serde(skip)]
    pub(super) attempt: Option<i64>,
    #[serde(skip)]
    pub(super) confirmed: bool,
    #[serde(skip)]
    pub(crate) install_tree: Option<String>,
}

impl Dependency {
    pub(crate) fn can_drop_version(&self) -> bool {
        self.requirement.version.is_some() && !self.version_dropped
    }

    pub(crate) fn version_text(&self) -> Option<String> {
        let version = self.requirement.version_text()?;
        Some(if self.version_dropped {
            format!("{version} (dropped)")
        } else {
            version
        })
    }

    pub(crate) fn acceptable_versions(&self) -> Option<String> {
        if self.version_dropped {
            return Some("Any version".into());
        }
        let version = self.requirement.version.as_ref()?;
        Some(match self.requirement.version_bound {
            VersionBound::Minimum => format!("{version} or newer"),
            VersionBound::Exact => format!("Exactly {version}"),
            VersionBound::Maximum => format!("{version} or older"),
        })
    }

    pub(crate) fn label(&self) -> String {
        self.requirement.label_with(self.version_text())
    }

    pub(crate) fn is_project_setup(&self) -> bool {
        self.requested_by_kind == "system"
            && self.requested_by == "supervisor"
            && self.requirement.kind == "registered_tool"
            && self.requirement.item == PROJECT_SETUP
    }

    pub(crate) fn probe_ready(&self) -> bool {
        self.confirmed
    }
}

pub(super) fn task_dependencies(
    db: &Connection,
    project: i64,
    task: i64,
) -> Result<Vec<Dependency>> {
    let mut statement = db.prepare_cached(
        "SELECT q.id,q.kind,q.item,q.required_version,q.scope,q.stage,q.reproduction,q.state,q.observed,
                (q.necessity IS NOT 'dismissed'
                 AND (q.attempt_id IS NULL OR q.requested_by_kind<>'ai' OR q.necessity IS 'confirmed')
                 AND (a.state IS NOT 'interrupted' OR q.state='satisfied') OR q.install_tree IS NOT NULL),
                q.attempt_id,q.necessity,q.necessity_reason,q.requested_by_kind,q.requested_by,q.install_tree,
                q.version_bound,CASE WHEN q.required_version IS NOT NULL
                    THEN coalesce(q.version_reason,?3) END,q.version_dropped
         FROM task_requirements q LEFT JOIN attempts a ON a.id=q.attempt_id
         WHERE q.project_id=?1 AND q.task_id=?2 ORDER BY q.id",
    )?;
    let rows = statement.query_map(params![project, task, NO_VERSION_REASON], |r| {
        let dependency = Dependency {
            id: r.get(0)?,
            requirement: Requirement {
                kind: r.get(1)?,
                item: r.get(2)?,
                version: r.get(3)?,
                version_bound: r.get(16)?,
                version_reason: r.get(17)?,
                scope: r.get(4)?,
                stage: r.get(5)?,
                reproduction: r.get(6)?,
            },
            state: r.get(7)?,
            observed: r.get(8)?,
            version_dropped: r.get(18)?,
            confirmed: r.get(9)?,
            attempt: r.get(10)?,
            necessity: r.get(11)?,
            necessity_reason: r.get(12)?,
            requested_by_kind: r.get(13)?,
            requested_by: r.get(14)?,
            install_tree: r.get(15)?,
        };
        Ok(dependency)
    })?;
    rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
}

pub(crate) enum LocalProbe {
    Executable,
    Capability,
}

impl LocalProbe {
    pub(crate) fn for_kind(kind: &str) -> Option<Self> {
        match kind {
            "executable" => Some(Self::Executable),
            "capability" => Some(Self::Capability),
            _ => None,
        }
    }
}

impl Requirement {
    pub(super) fn insert_planned(
        &self,
        tx: &Transaction<'_>,
        project: i64,
        task: i64,
        now: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO task_requirements(project_id,task_id,kind,item,required_version,
                version_bound,version_reason,scope,stage,reproduction,requested_by_kind,requested_by,state,created_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'ai','planner','unverified',?11)",
            params![project, task, self.kind, self.item, self.version, self.version_bound.as_str(),
                self.version_reason, self.scope, self.stage, self.reproduction, now],
        )?;
        Ok(())
    }

    pub(crate) fn version_text(&self) -> Option<String> {
        Some(format!(
            "{} · {}",
            self.version_constraint()?,
            self.version_reason.as_deref().unwrap_or(NO_VERSION_REASON)
        ))
    }

    fn version_constraint(&self) -> Option<String> {
        Some(format!(
            "{}{}",
            self.version_bound.symbol(),
            self.version.as_ref()?
        ))
    }

    pub(crate) fn label(&self) -> String {
        self.label_with(self.version_text())
    }

    fn label_with(&self, version: Option<String>) -> String {
        let name = format!("{} {}", self.kind, self.item);
        match version {
            Some(version) => format!("{name} {version}"),
            None => name,
        }
    }

    pub(crate) fn unsupported_probe(&self) -> Option<String> {
        LocalProbe::for_kind(&self.kind)
            .is_none()
            .then(|| format!("{}: no supported local probe", self.label()))
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.validate_fields().map_err(|error| match error {
            InvalidRequirement::VersionReason(_) => Error::Conflict(
                "Drop the version or give the reason for it (--version-reason or version_reason, up to 240 characters on one line)".into(),
            ),
            InvalidRequirement::Field(error) => error,
        })
    }

    pub(crate) fn validate_fields(&self) -> std::result::Result<(), InvalidRequirement> {
        require(
            matches!(
                self.kind.as_str(),
                "executable" | "capability" | "sdk_component" | "registered_tool"
            ),
            "Unknown requirement kind",
        )?;
        require(
            matches!(self.scope.as_str(), "task" | "project" | "host"),
            "Requirement scope must be task, project or host",
        )?;
        require(
            matches!(
                self.stage.as_str(),
                "baseline" | "execution" | "check" | "review" | "validation"
            ),
            "Requirement stage must be baseline, execution, check, review or validation",
        )?;
        for (field, value, limit) in [
            ("item", &self.item, 160),
            ("reproduction", &self.reproduction, 1024),
        ] {
            require(
                !value.contains('\0'),
                &format!("Requirement {field} contains a NUL character"),
            )?;
            require(
                !value.trim().is_empty(),
                &format!("Requirement {field} is empty"),
            )?;
            require(
                value.len() <= limit,
                &format!("Requirement {field} exceeds {limit} bytes"),
            )?;
        }
        require(
            !self.item.contains('\n'),
            "Requirement item contains a newline",
        )?;
        if let Some(version) = &self.version {
            let reason = self.version_reason.as_deref().unwrap_or_default();
            let problem = if reason.chars().any(char::is_control) {
                Some("has a reason containing a control character")
            } else if reason.trim().is_empty() {
                Some("needs a reason")
            } else if reason.chars().count() > 240 {
                Some("has a reason longer than 240 characters")
            } else {
                None
            };
            if let Some(problem) = problem {
                return Err(InvalidRequirement::VersionReason(format!(
                    "Version {} {problem}",
                    quoted_requirement_value(version)
                )));
            }
            require(!version.is_empty(), "Requirement version is empty")?;
            require(version.len() <= 80, "Requirement version exceeds 80 bytes")?;
            require(
                !version.chars().any(char::is_control),
                "Requirement version contains a control character",
            )?;
            require(
                !version.chars().any(char::is_whitespace),
                "Requirement version contains whitespace",
            )?;
            require(
                !version.starts_with(['<', '>', '=']),
                "Requirement version starts with a comparison operator. Set the version bound separately",
            )?;
        } else {
            require(
                self.version_reason.is_none(),
                "Requirement version reason needs a version",
            )?;
            require(
                self.version_bound == VersionBound::Minimum,
                "Requirement version bound needs a version",
            )?;
        }
        if self.kind == "executable" {
            require(
                !self.item.contains('/') || Path::new(&self.item).is_absolute(),
                "Executable must be a name on PATH or an absolute path",
            )?;
        }
        if self.kind == "capability" {
            require(
                Path::new(&self.item).is_absolute(),
                "Capability must be an absolute local path",
            )?;
            require(
                self.version.is_none(),
                "Capability paths do not have a version; declare a versioned executable separately",
            )?;
        }
        Ok(())
    }
}

/// Leave room for the diagnosis and retry instruction even on the smallest terminal.
pub(crate) fn quoted_requirement_value(value: &str) -> String {
    const MAX_ESCAPED_BYTES: usize = 80;
    let mut quoted = String::from("\"");
    for ch in value.chars() {
        let start = quoted.len();
        // The CLI renders \n in conflict messages as a line break.
        if matches!(ch, '\n' | '\\') {
            quoted.extend(ch.escape_unicode());
        } else {
            quoted.extend(ch.escape_debug());
        }
        if quoted.len() - 1 > MAX_ESCAPED_BYTES {
            quoted.truncate(start);
            quoted.push('…');
            break;
        }
    }
    quoted.push('"');
    quoted
}

impl Service {
    pub fn dependencies(&self, task: i64) -> Result<Vec<Dependency>> {
        task_dependencies(self.db.connection(), self.project_id, task)
    }

    /// A declaration is allowed before the first run. A live worker uses the separate
    /// capability method, which proves task, attempt and execution token in one transaction.
    pub fn declare_requirement(&mut self, target: VersionedTask, req: &Requirement) -> Result<i64> {
        req.validate()?;
        let task = self
            .current_task()?
            .ok_or_else(|| Error::Conflict("Queue is empty".into()))?;
        require(
            task.id == target.id
                && task.version == target.version
                && task.state() == lifecycle::State::Pending,
            "Declare prerequisites on the pending current task before execution",
        )?;
        let id = self.insert_requirement(task.id, None, None, Some(target.version), req, None)?;
        interventions::record(
            self.db.connection(),
            self.project_id,
            task.id,
            &self.actor,
            Intervention::Require,
        )?;
        Ok(id)
    }

    pub fn request_live_requirement(
        &mut self,
        task: i64,
        attempt: i64,
        token: &str,
        req: &Requirement,
    ) -> Result<i64> {
        req.validate()?;
        require(
            req.kind != "executable" || !req.item.contains('/'),
            "Worker executable requests must name a tool on the supervisor PATH",
        )?;
        let current = self
            .current_task()?
            .ok_or_else(|| Error::Conflict("Queue is empty".into()))?;
        require(
            current.id == task
                && current
                    .attempts
                    .last()
                    .is_some_and(|a| a.id == attempt && a.state == "running"),
            "Worker requirement is stale",
        )?;
        let owns: bool = self.db.connection().query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND task_id=?2 AND project_id=?3 AND execution_token=?4 AND state='running')",params![attempt,task,self.project_id,token],|r|r.get(0))?;
        require(owns, "Worker requirement capability is stale")?;
        let lower = req.reproduction.to_ascii_lowercase();
        let denied = lower.contains("permission denied")
            || lower.contains("operation not permitted")
            || lower.contains("read-only file system")
            || lower.contains("command not found");
        let host_present = req.kind == "executable"
            && executable_on_path(&req.item, &self.project_root()?).is_ok();
        let observed = (denied && host_present).then_some(
            "PROVIDER_DENIED|Host tool is present and the worker reported it inaccessible",
        );
        self.insert_requirement(task, Some(attempt), Some(token), None, req, observed)
    }

    fn insert_requirement(
        &mut self,
        task: i64,
        attempt: Option<i64>,
        token: Option<&str>,
        expected_version: Option<i64>,
        req: &Requirement,
        observed: Option<&str>,
    ) -> Result<i64> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(version) = expected_version {
            require(tx.query_row("SELECT EXISTS(SELECT 1 FROM current_tasks WHERE id=?1 AND project_id=?2 AND row_version=?3 AND status='ready')",params![task,self.project_id,version],|r|r.get::<_,bool>(0))?,"Current task changed before requirement declaration")?;
        }
        if let Some(token) = token {
            require(tx.query_row("SELECT EXISTS(SELECT 1 FROM attempts a JOIN current_tasks c ON c.latest_attempt_id=a.id WHERE a.id=?1 AND a.task_id=?2 AND a.project_id=?3 AND a.execution_token=?4 AND a.state='running' AND c.id=?2)",params![attempt,task,self.project_id,token],|r|r.get::<_,bool>(0))?,"Worker requirement capability is stale")?;
        }
        if let Some(attempt) = attempt
            && let Some(id) = tx.query_row(
                "SELECT q.id FROM task_requirements q
                 LEFT JOIN attempts a ON a.id=q.attempt_id
                 WHERE q.task_id=?1 AND q.kind=?2 AND q.item=?3 AND q.scope=?4 AND q.stage=?5
                   AND q.required_version IS ?6 AND q.version_bound=?9 AND q.version_reason IS ?10
                   AND q.state='satisfied' AND q.necessity IS NOT NULL
                   AND (a.revision IS NULL OR a.revision=(SELECT revision FROM attempts WHERE id=?7))
                   AND q.reproduction=?8 LIMIT 1",
                params![task, req.kind, req.item, req.scope, req.stage, req.version, attempt, req.reproduction, req.version_bound.as_str(), req.version_reason],
                |row| row.get::<_, i64>(0),
            ).optional()?
        {
            tx.commit()?;
            return Ok(id);
        }
        let count: i64 = tx.query_row(
            "SELECT count(*) FROM task_requirements WHERE task_id=?1",
            [task],
            |r| r.get(0),
        )?;
        if count >= 16 {
            require(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_requirements WHERE task_id=?1 AND kind=?2
                 AND item=?3 AND coalesce(required_version,'')=coalesce(?4,'') AND scope=?5 AND stage=?6 AND version_bound=?7)",
                params![task, req.kind, req.item, req.version, req.scope, req.stage, req.version_bound.as_str()],
                |r| r.get::<_, bool>(0),
            )?, "Task already has 16 requirements")?;
        }
        let changed = tx.execute("INSERT INTO task_requirements(project_id,task_id,attempt_id,kind,item,required_version,scope,stage,reproduction,requested_by_kind,requested_by,state,observed,created_at_ms,version_bound,version_reason) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'unverified',?13,?12,?14,?15) ON CONFLICT DO UPDATE SET attempt_id=excluded.attempt_id,reproduction=excluded.reproduction,version_reason=excluded.version_reason,version_dropped=0,requested_by_kind=excluded.requested_by_kind,requested_by=excluded.requested_by,created_at_ms=excluded.created_at_ms,state='unverified',observed=excluded.observed,checked_at_ms=NULL,necessity=NULL,necessity_reason=NULL WHERE (excluded.attempt_id IS NULL OR (
            task_requirements.attempt_id IS NOT NULL AND
            ((task_requirements.necessity IS NULL OR
              (task_requirements.necessity='confirmed' AND (task_requirements.reproduction<>excluded.reproduction
                 OR task_requirements.version_reason IS NOT excluded.version_reason)))
             OR (SELECT revision FROM attempts WHERE id=task_requirements.attempt_id)
                 <> (SELECT revision FROM attempts WHERE id=excluded.attempt_id))
        )) AND (task_requirements.state='satisfied' OR excluded.attempt_id IS NULL
                 OR (task_requirements.attempt_id<>excluded.attempt_id AND task_requirements.necessity IS NULL))
           OR (task_requirements.state<>'satisfied'
                 AND EXISTS (SELECT 1 FROM attempts WHERE id=task_requirements.attempt_id AND state='interrupted'))",params![self.project_id,task,attempt,req.kind,req.item,req.version,req.scope,req.stage,req.reproduction,self.actor.kind.as_str(),self.actor.name,now_ms(),observed,req.version_bound.as_str(),req.version_reason])?;
        let id: i64 = tx.query_row("SELECT id FROM task_requirements WHERE task_id=?1 AND kind=?2 AND item=?3 AND coalesce(required_version,'')=coalesce(?4,'') AND scope=?5 AND stage=?6 AND version_bound=?7",params![task,req.kind,req.item,req.version,req.scope,req.stage,req.version_bound.as_str()],|r|r.get(0))?;
        if changed > 0 {
            let label = req.label_with(req.version_constraint());
            let details_start = req
                .version
                .as_ref()
                .map(|_| (label.len() + REQUEST_DETAILS_SEPARATOR.len()).to_string());
            let message = format!(
                "{label}{REQUEST_DETAILS_SEPARATOR}{}: {}",
                req.stage, req.reproduction
            );
            tx.execute(
                "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message,workflow_key)
                 VALUES (?1,?2,?3,?4,?5,'warning',?6,?7)",
                params![self.project_id, task, attempt, now_ms(), REQUESTED_EVENT, message, details_start],
            )?;
            if attempt.is_some() && recorded_missing_check(&tx, attempt, req)? {
                let confirmed_at = now_ms();
                let reason = format!(
                    "{} {}: The supervisor's direct check reported the executable missing",
                    req.kind, req.item
                );
                tx.execute(
                    "UPDATE task_requirements SET necessity='confirmed',necessity_reason=?2 WHERE id=?1",
                    params![id, reason],
                )?;
                tx.execute(
                    "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
                     VALUES (?1,?2,?3,?4,'dependency.confirmed','info',?5)",
                    params![self.project_id, task, attempt, confirmed_at, reason],
                )?;
            }
            tx.execute(
                "UPDATE tasks SET row_version=row_version+1,updated_at_ms=?2 WHERE id=?1",
                params![task, now_ms()],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn pending_dependency(&self, attempt: i64) -> Result<Option<String>> {
        pending_reason(self.db.connection(), attempt)
    }

    /// Reopen a prior verdict only when fresh machine evidence differs. The new
    /// observation goes to the remediator, even if the tool still runs.
    pub(crate) fn refresh_dependency_evidence(&self, run: &Run, paths: &Paths) -> Result<()> {
        for dependency in self.dependencies(run.task)? {
            if dependency.state != "satisfied"
                || dependency.necessity.as_deref() != Some("confirmed")
                || dependency.requested_by_kind == "system"
            {
                continue;
            }
            let observed = self.probe_dependency(&dependency, paths)?;
            if dependency.observed.as_deref() != Some(observed.as_str()) {
                self.db.connection().execute(
                    "UPDATE task_requirements SET state='unverified'
                     WHERE id=?1 AND state='satisfied' AND necessity='confirmed'
                       AND EXISTS(SELECT 1 FROM attempts WHERE id=?2 AND execution_token=?3 AND state='running')",
                    params![dependency.id, run.attempt, run.token],
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn unresolved_dependencies(
        &self,
        task: i64,
        attempt: Option<i64>,
    ) -> Result<Vec<Dependency>> {
        Ok(self
            .dependencies(task)?
            .into_iter()
            .filter(|dependency| {
                dependency.state != "satisfied"
                    && (dependency.attempt.is_none()
                        || dependency.attempt == attempt
                        || dependency.probe_ready())
            })
            .collect())
    }

    pub(crate) fn probe_dependency(
        &self,
        dependency: &Dependency,
        paths: &Paths,
    ) -> Result<String> {
        self.probe_dependency_with_version(dependency, paths, !dependency.version_dropped)
    }

    pub(crate) fn probe_dependency_with_version(
        &self,
        dependency: &Dependency,
        paths: &Paths,
        use_version: bool,
    ) -> Result<String> {
        if let Some(reason) = dependency.requirement.unsupported_probe() {
            return Ok(reason);
        }
        let scratch = crate::scratch::Scratch::new(&paths.cache.join("workers"))?;
        let worker_context = dependency.requested_by_kind == "ai"
            || dependency
                .observed
                .as_deref()
                .is_some_and(|value| value.starts_with("PROVIDER_DENIED|"));
        let requirement = &dependency.requirement;
        let version = requirement.version.as_deref().filter(|_| use_version);
        let result = probe(
            requirement,
            version,
            scratch.path(),
            &self.project_root()?,
            &paths.executable,
            if worker_context {
                Some(self.agent_network()?)
            } else {
                None
            },
        );
        Ok(
            preserve_provider_denial(result, dependency.observed.as_deref())
                .chars()
                .take(1024)
                .collect(),
        )
    }

    /// Keep the verdict, the explanation and the discussion reply in one transaction.
    pub(crate) fn decide_dependency(
        &mut self,
        run: &Run,
        dependency: &Dependency,
        resolution: Resolution<'_>,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        let (state, necessity, event) = match resolution.action {
            Action::Continue => ("satisfied", "confirmed", "dependency.confirmed"),
            Action::DropVersion => ("satisfied", "confirmed", "dependency.version_dropped"),
            Action::Dismiss => ("satisfied", "dismissed", "dependency.dismissed"),
            Action::Wait => ("waiting", "confirmed", "dependency.owner_action"),
            Action::Failed => ("waiting", "confirmed", "dependency.remediator_failed"),
        };
        require(
            tx.execute(
                "UPDATE task_requirements SET necessity=?3,state=?4,necessity_reason=?5,
                observed=?6,checked_at_ms=?7,version_dropped=max(version_dropped,?10)
             WHERE id=?1 AND task_id=?2 AND state<>'satisfied'
               AND (?4='waiting' OR install_tree IS NULL)
               AND EXISTS(SELECT 1 FROM attempts WHERE id=?8 AND task_id=?2
                   AND execution_token=?9 AND state='running')",
                params![
                    dependency.id,
                    run.task,
                    necessity,
                    state,
                    resolution.message,
                    resolution.observation,
                    now,
                    run.attempt,
                    run.token,
                    matches!(resolution.action, Action::DropVersion)
                ],
            )? == 1,
            "Dependency changed while the remediator was working",
        )?;
        tx.execute(
            "UPDATE tasks SET row_version=row_version+1,updated_at_ms=?2 WHERE id=?1",
            params![run.task, now],
        )?;
        tx.execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             VALUES (?1,?2,?3,?4,?5,'info',?6)",
            params![
                self.project_id,
                run.task,
                run.attempt,
                now,
                event,
                format!(
                    "{} {}: {}",
                    dependency.requirement.kind, dependency.requirement.item, resolution.message
                )
            ],
        )?;
        if let Some(model) = resolution.model {
            super::discussion::dependency_reply(&tx, run, model, resolution.message)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Persist the checkpointable tree before either setup command can write to disk.
    pub(crate) fn begin_dependency_install(&self, run: &Run, id: i64, tree: &str) -> Result<()> {
        require(
            self.db.connection().execute(
                "UPDATE task_requirements SET install_tree=?3,state='waiting',necessity='confirmed',
                    necessity_reason=?4,checked_at_ms=?5
                 WHERE id=?1 AND task_id=?2 AND state<>'satisfied' AND install_tree IS NULL
                   AND EXISTS(SELECT 1 FROM attempts WHERE id=?6 AND task_id=?2
                       AND execution_token=?7 AND state='running')",
                params![id, run.task, tree, INTERRUPTED_RECHECK, now_ms(), run.attempt, run.token],
            )? == 1,
            "Dependency changed before the installation began",
        )
    }

    pub(crate) fn clear_dependency_install(&self, run: &Run, id: i64, tree: &str) -> Result<()> {
        require(
            self.db.connection().execute(
                "UPDATE task_requirements SET install_tree=NULL
                 WHERE id=?1 AND task_id=?2 AND install_tree=?3
                   AND EXISTS(SELECT 1 FROM attempts WHERE id=?4 AND task_id=?2
                       AND execution_token=?5 AND state='running')",
                params![id, run.task, tree, run.attempt, run.token],
            )? == 1,
            "Dependency changed before the installation was checked",
        )
    }

    pub(crate) fn dependency_setup(
        &mut self,
        run: &Run,
        item: &str,
        problem: Option<&str>,
    ) -> Result<()> {
        let now = now_ms();
        let db = self.db.connection();
        if let Some(problem) = problem {
            db.execute(
                "INSERT INTO task_requirements(project_id,task_id,attempt_id,kind,item,scope,stage,
                    reproduction,requested_by_kind,requested_by,state,created_at_ms)
                 VALUES (?1,?2,?3,'registered_tool',?4,'project','baseline',?5,'system','supervisor','unverified',?6)
                 ON CONFLICT DO UPDATE SET attempt_id=excluded.attempt_id,reproduction=excluded.reproduction,
                    state=CASE WHEN task_requirements.state='waiting' THEN 'waiting' ELSE 'unverified' END",
                params![self.project_id,run.task,run.attempt,item,problem,now],
            )?;
        } else {
            db.execute(
                "UPDATE task_requirements SET reproduction=?4
                 WHERE task_id=?1 AND attempt_id=?2 AND item=?3 AND requested_by='supervisor' AND state<>'satisfied'",
                params![run.task,run.attempt,item,SETUP_AVAILABLE],
            )?;
        }
        Ok(())
    }

    /// Keep the decision with the request, so a restarted supervisor gives the same direction.
    pub(crate) fn settled_worker_dependencies(&self, run: &Run) -> Result<String> {
        let mut statement = self.db.connection().prepare_cached(
            "SELECT coalesce(q.necessity_reason,q.kind || ' ' || q.item) || CASE WHEN q.observed IS NOT NULL
                                  THEN '\nSupervisor probe: ' || q.observed ELSE '' END
             FROM task_requirements q LEFT JOIN attempts a ON a.id=q.attempt_id
             WHERE q.project_id=?1 AND q.task_id=?2 AND (a.revision=?3 OR q.attempt_id IS NULL)
               AND q.necessity IS NOT NULL AND q.state='satisfied'
             ORDER BY q.id",
        )?;
        Ok(statement
            .query_map(params![self.project_id, run.task, run.revision], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .join("\n"))
    }

    /// Prior judgments for this exact tool can guide an independent decision about a new task.
    pub(crate) fn worker_dependency_history(
        &self,
        run: &Run,
        request: &Requirement,
    ) -> Result<Vec<serde_json::Value>> {
        let mut statement = self.db.connection().prepare_cached(
            "SELECT e.task_id,substr(r.title,1,200),a.revision,a.state,substr(a.outcome,1,240),
                    e.kind,substr(e.message,1,512)
             FROM events e JOIN attempts a ON a.id=e.attempt_id
             JOIN task_revisions r ON r.task_id=e.task_id AND r.revision=a.revision
             WHERE e.project_id=?1 AND e.attempt_id<>?2
               AND e.kind IN ('dependency.confirmed','dependency.dismissed')
               AND substr(e.message,1,length(?3))=?3
             ORDER BY e.id DESC LIMIT 6",
        )?;
        let prefix = format!("{} {}: ", request.kind, request.item);
        let entries = statement.query_map(params![self.project_id, run.attempt, prefix], |r| {
            Ok(serde_json::json!({
                "task": r.get::<_, i64>(0)?,
                "title": r.get::<_, String>(1)?,
                "revision": r.get::<_, i64>(2)?,
                "attempt_state": r.get::<_, String>(3)?,
                "outcome": r.get::<_, Option<String>>(4)?,
                "decision": r.get::<_, String>(5)?,
                "reason": r.get::<_, String>(6)?,
            }))
        })?;
        entries.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Continue,
    DropVersion,
    Dismiss,
    Wait,
    Failed,
}

pub(crate) struct Resolution<'a> {
    pub action: Action,
    pub message: &'a str,
    pub observation: &'a str,
    pub model: Option<&'a super::ModelConfig>,
}

fn preserve_provider_denial(result: String, observed: Option<&str>) -> String {
    let denied = observed.is_some_and(|value| value.starts_with("PROVIDER_DENIED|"));
    if denied && !result.starts_with("OK:") {
        format!("PROVIDER_DENIED|Worker access is still denied. Observed: {result}")
    } else {
        result
    }
}

/// A simple direct command accepted by the shell and reported missing by the supervisor
/// is independent evidence. More complex scripts and runtime failures need diagnosis.
fn recorded_missing_check(
    tx: &Transaction<'_>,
    attempt: Option<i64>,
    req: &Requirement,
) -> Result<bool> {
    if req.kind != "executable"
        || req.version.is_some()
        || !matches!(req.stage.as_str(), "baseline" | "check")
    {
        return Ok(false);
    }
    let failed: Option<(String, String)> = tx
        .query_row(
            "SELECT command,report FROM attempt_steps WHERE id=(
             SELECT id FROM attempt_steps WHERE attempt_id=?1 AND role='check'
             ORDER BY ordinal DESC LIMIT 1
         ) AND state='failed' AND exit_code=127",
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(failed.is_some_and(|(command, report)| {
        // A shell list can report one optional tool missing and exit 127 for another.
        // Infer causality only for a literal invocation with no shell syntax.
        command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _./-\t".contains(&b))
            && command.split_ascii_whitespace().next() == Some(req.item.as_str())
            && report.lines().any(|line| {
                line.contains(&format!(": {}: not found", req.item))
                    || line.contains(&format!(": {}: command not found", req.item))
            })
    }))
}

fn pending_reason(db: &rusqlite::Connection, attempt: i64) -> Result<Option<String>> {
    db.query_row(
        "SELECT kind,item,required_version,version_bound,version_reason,scope,stage,reproduction
         FROM task_requirements WHERE attempt_id=?1 AND state<>'satisfied' ORDER BY id LIMIT 1",
        [attempt],
        |r| {
            let req = Requirement {
                kind: r.get(0)?,
                item: r.get(1)?,
                version: r.get(2)?,
                version_bound: r.get(3)?,
                version_reason: r.get(4)?,
                scope: r.get(5)?,
                stage: r.get(6)?,
                reproduction: r.get(7)?,
            };
            Ok(format!("{}: {}", req.label(), req.reproduction))
        },
    )
    .optional()
    .map_err(Into::into)
}

fn probe(
    req: &Requirement,
    version: Option<&str>,
    scratch: &Path,
    project: &Path,
    supervisor: &Path,
    // Some(network): run inside the worker's own restrictions.
    worker_network: Option<bool>,
) -> String {
    let args = vec![
        "__dependency_probe".into(),
        req.kind.clone(),
        req.item.clone(),
    ];
    let mut spec = crate::runner::process::Invocation::new(
        supervisor.to_owned(),
        args,
        project.to_owned(),
        scratch.join("guardian"),
        scratch.join("worker.lock"),
    );
    // Inside the worker's own restrictions a failing start is the denial being probed.
    let must_run = worker_network.is_some();
    if let Some(network) = worker_network {
        spec.sandbox = match crate::runner::sandbox::Sandbox::for_worker_probe(project, network) {
            Ok(sandbox) => Some(sandbox),
            Err(error) => return format!("DENIED: provider context unavailable: {error}"),
        };
    }
    // The deadline includes sandbox setup, tool execution, and guardian cleanup.
    let timeout = if spec.sandbox.is_some() {
        std::time::Duration::from_secs(15)
    } else {
        std::time::Duration::from_secs(3)
    };
    let (code, stdout, stderr) =
        match crate::runner::process::capture_probe(supervisor, &spec, timeout) {
            Ok(result) => result,
            Err(error) => return format!("TRANSIENT: {error}"),
        };
    if req.kind != "executable" {
        return if code == 0 {
            String::from_utf8_lossy(&stdout).trim().to_owned()
        } else {
            format!(
                "TRANSIENT: local probe exited {code}: {}",
                String::from_utf8_lossy(&stderr).trim()
            )
        };
    }
    if code == 125
        && let Some(observed) = String::from_utf8_lossy(&stdout)
            .trim()
            .strip_prefix("KTASK_PROBE_LOOKUP_ERROR: ")
    {
        return observed.to_owned();
    }
    let output = format!(
        "{} {}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    classify_version(
        code,
        &output,
        must_run,
        version.map(|version| (req.version_bound, version)),
    )
}

/// Runs inside the guardian deadline. The selected path remains a symlink so a tool
/// that dispatches on argv[0] observes the same invocation name as the task would.
pub fn probe_executable(item: &str) -> ExitCode {
    let selected = std::env::current_dir()
        .map_err(|error| format!("TRANSIENT: project directory: {error}"))
        .and_then(|project| {
            if item.contains('/') {
                executable_candidate(PathBuf::from(item))
            } else {
                executable_on_path(item, &project)
            }
        });
    let path = match selected {
        Ok(path) => path,
        Err(observed) => {
            use std::io::Write as _;
            let _ = writeln!(std::io::stdout(), "KTASK_PROBE_LOOKUP_ERROR: {observed}");
            return ExitCode::from(125);
        }
    };
    // Cargo starts a plugin as `cargo-NAME NAME ARGS`; many reject a bare `--version`.
    let plugin = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("cargo-"))
        .map(str::to_owned);
    if let Some(plugin) = plugin
        && Command::new(&path)
            .args([plugin.as_str(), "--version"])
            .stdin(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    {
        return ExitCode::SUCCESS;
    }
    match Command::new(path).arg("--version").status() {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(error) => {
            use std::io::Write as _;
            let category = match error.kind() {
                std::io::ErrorKind::PermissionDenied => "DENIED",
                std::io::ErrorKind::NotFound => "MISSING",
                _ => "TRANSIENT",
            };
            let _ = writeln!(
                std::io::stdout(),
                "KTASK_PROBE_LOOKUP_ERROR: {category}: {error}"
            );
            ExitCode::from(125)
        }
    }
}

fn classify_version(
    code: i32,
    output: &str,
    must_run: bool,
    required: Option<(VersionBound, &str)>,
) -> String {
    let brief: String = output.trim().chars().take(256).collect();
    match code {
        0 => match required {
            Some((bound, version)) => bound.observe(version, &brief),
            None => format!("OK: {brief}"),
        },
        126 | 127 => format!("FAILED: --version exited {code}: {brief}"),
        _ if must_run || required.is_some() => format!("FAILED: --version exited {code}: {brief}"),
        _ => format!("FOUND: --version exited {code}: {brief}"),
    }
}

fn executable_candidate(path: PathBuf) -> std::result::Result<PathBuf, String> {
    match fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 => {
            Ok(path)
        }
        Ok(_) => Err(format!("DENIED: {} is not executable", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(format!("DENIED: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!("MISSING: {e}")),
        Err(e) => Err(format!("TRANSIENT: executable metadata: {e}")),
    }
}

fn executable_on_path(name: &str, project: &Path) -> std::result::Result<PathBuf, String> {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into());
    let mut denied = false;
    for directory in std::env::split_paths(&path) {
        let directory = if directory.is_absolute() {
            directory
        } else {
            project.join(directory)
        };
        match executable_candidate(directory.join(name)) {
            Ok(path) => return Ok(path),
            Err(observed) if observed.starts_with("DENIED:") => denied = true,
            Err(observed) if observed.starts_with("MISSING:") => {}
            Err(observed) => return Err(observed),
        }
    }
    Err(if denied {
        format!("DENIED: {name} exists on PATH but cannot be executed")
    } else {
        format!("MISSING: {name} is not executable on PATH")
    })
}

/// Runs inside the managed guardian, so even a blocking device or metadata filesystem
/// cannot hold the owner's Recheck past the guardian deadline.
pub fn probe_capability(item: &str) -> String {
    let metadata = match fs::metadata(item) {
        Ok(metadata) => metadata,
        Err(e) => return capability_error(item, e),
    };
    if metadata.file_type().is_fifo() {
        return "FAILED: a FIFO is not a stable local capability".into();
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).custom_flags(nix::libc::O_NONBLOCK);
    if item.starts_with("/dev/") {
        options.write(true);
    }
    match options.open(item) {
        Ok(_) => "OK: local capability is accessible".into(),
        Err(e) => capability_error(item, e),
    }
}

fn capability_error(item: &str, error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        format!("DENIED: {error}")
    } else if error.kind() == std::io::ErrorKind::NotFound && item.starts_with("/dev/") {
        format!("ABSENT_HARDWARE: {error}")
    } else if error.kind() == std::io::ErrorKind::NotFound
        && item.to_ascii_lowercase().contains("license")
    {
        format!("MISSING_LICENSE: {error}")
    } else if error.kind() == std::io::ErrorKind::NotFound {
        format!("MISSING: {error}")
    } else {
        format!("TRANSIENT: {error}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn provider_denial_requires_a_successful_restricted_recheck() {
        let denied = "PROVIDER_DENIED|Host tool is present and the worker reported it inaccessible";
        assert_eq!(
            preserve_provider_denial("OK: rg found".into(), Some(denied)),
            "OK: rg found"
        );
        assert!(
            preserve_provider_denial("MISSING: rg".into(), Some(denied))
                .starts_with("PROVIDER_DENIED|Worker access is still denied")
        );
        assert_eq!(
            preserve_provider_denial("MISSING: rg".into(), None),
            "MISSING: rg"
        );
    }

    #[test]
    fn local_probes_distinguish_denied_license_hardware_and_failed_command() {
        let root = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
        let mut req = Requirement {
            kind: "capability".into(),
            item: root
                .path()
                .join("licenses/vendor-license")
                .to_string_lossy()
                .into_owned(),
            version: None,
            version_bound: VersionBound::Minimum,
            version_reason: None,
            scope: "host".into(),
            stage: "execution".into(),
            reproduction: "license absent".into(),
        };
        assert!(probe_capability(&req.item).starts_with("MISSING_LICENSE:"));
        req.item = format!("/dev/ktask-test-absent-{}", std::process::id());
        assert!(probe_capability(&req.item).starts_with("ABSENT_HARDWARE:"));
        let tool = root.path().join("tool");
        fs::write(
            &tool,
            "#!/bin/sh\necho 'rg: command not found' >&2\nexit 3\n",
        )
        .unwrap();
        assert!(
            executable_candidate(tool.clone())
                .unwrap_err()
                .starts_with("DENIED:")
        );
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(classify_version(127, "rg: command not found", false, None).starts_with("FAILED:"));
        // A found tool that rejects `--version` is present; only a required version blocks.
        assert!(classify_version(1, "unknown option --version", false, None).starts_with("FOUND:"));
        assert!(classify_version(1, "Permission denied", true, None).starts_with("FAILED:"));
        assert!(classify_version(0, "tool 1.0", true, None).starts_with("OK:"));
        assert!(classify_version(1, "unknown option", false, None).starts_with("FOUND:"));
        assert!(classify_version(0, "tool 2.0", false, None).starts_with("OK:"));
    }

    #[test]
    fn versioned_requirements_need_a_short_reason() {
        let mut req: Requirement = serde_json::from_value(serde_json::json!({
            "kind":"executable", "item":"tool", "version":"1.2.3", "scope":"task",
            "stage":"check", "reproduction":"the check requires tool"
        }))
        .unwrap();
        for bound in [
            VersionBound::Minimum,
            VersionBound::Exact,
            VersionBound::Maximum,
        ] {
            req.version_bound = bound;
            for reason in [None, Some("  ".into()), Some("a".repeat(241))] {
                req.version_reason = reason;
                assert!(
                    req.validate()
                        .unwrap_err()
                        .to_string()
                        .contains("Drop the version or give the reason")
                );
            }
            req.version_reason = Some("build.sh: `tool --new-flag` requires 1.2.3".into());
            req.validate().unwrap();
        }
    }

    #[test]
    fn probes_apply_minimum_exact_and_maximum_bounds() {
        use VersionBound::{Exact, Maximum, Minimum};
        for (bound, required, observed, expected) in [
            (Minimum, "1.2.3", "tool 1.2.3", "OK:"),
            (Minimum, "1.2.3", "tool 1.10.0", "OK:"),
            (Minimum, "1.2.3", "tool v2.0", "OK:"),
            (Minimum, "1.2.3", "tool 1.2.2", "VERSION MISMATCH:"),
            (Minimum, "1.2.3", "tool 1.2.3-rc.1", "VERSION MISMATCH:"),
            (
                Minimum,
                "1.2.3",
                "tool development build",
                "VERSION UNKNOWN:",
            ),
            (Minimum, "1.2.3", "x86_64-linux-gnu", "VERSION UNKNOWN:"),
            (Exact, "1.2", "tool 1.2.0", "OK:"),
            (Exact, "1.2.3", "tool 1.2.3", "OK:"),
            (Exact, "1.2.3", "tool 1.2.3+build.5", "OK:"),
            (Exact, "1.2.3", "tool 1.2.30", "VERSION MISMATCH:"),
            (Exact, "1.2.3", "tool 1.2.4", "VERSION MISMATCH:"),
            (Exact, "1.2.3", "tool 1.2.3-rc.1", "VERSION MISMATCH:"),
            (Exact, "nightly", "tool nightly 1.2.3", "OK:"),
            (
                Exact,
                "nightly",
                "tool nightly-preview 1.2.3",
                "VERSION UNKNOWN:",
            ),
            (Maximum, "1.2.3", "tool 1.2.3", "OK:"),
            (Maximum, "1.2.3", "tool 1.2", "OK:"),
            (Maximum, "1.2.3", "tool 1.10.0", "VERSION MISMATCH:"),
            (Minimum, "1.7", "jq-1.7.1", "OK:"),
            (Minimum, "1.8", "jq-1.7.1", "VERSION MISMATCH:"),
            (Maximum, "1.6", "jq-1.7.1", "VERSION MISMATCH:"),
        ] {
            let actual = classify_version(0, observed, true, Some((bound, required)));
            assert!(
                actual.starts_with(expected),
                "{bound:?} {required} for {observed}: {actual}"
            );
        }
        assert!(
            classify_version(1, "unknown option", false, Some((Minimum, "1.2.3")))
                .starts_with("FAILED:")
        );
    }
}
