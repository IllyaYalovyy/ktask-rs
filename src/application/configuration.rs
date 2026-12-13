//! Project configuration uses relational rows and compare-before-write transactions.
use super::*;
use crate::instance::Paths;
use rusqlite::Connection;
use serde::Serialize;
use std::{os::unix::ffi::OsStringExt, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheMaintenance {
    pub project: String,
    pub root: PathBuf,
    pub command: Option<String>,
    pub timeout_ms: i64,
    pub version: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeliveryConfig {
    pub version: i64,
    pub mode: String,
    pub remote: String,
    pub base_branch: String,
}

// Older registrations can have no delivery row. Preserve the local policy they started with.
impl Default for DeliveryConfig {
    fn default() -> Self {
        Self {
            version: 0,
            mode: "local".into(),
            remote: "origin".into(),
            base_branch: "main".into(),
        }
    }
}

fn valid_ref_component(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.starts_with('/')
        && !value.ends_with('/')
        && !value.ends_with('.')
        && !value.contains("..")
        && !value.contains("//")
        && !value.contains("@{")
        && value
            .split('/')
            .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'))
}

/// The roles a project, profile or user default can set a model for: planning (breakdown),
/// the four task roles, and ops (summaries, routine calls and plain owner requests).
pub const MODEL_ROLES: [&str; 6] = [
    "planning",
    "execution",
    "review",
    "validation",
    "remediation",
    "ops",
];
/// The cheapest model of the default provider, which ops runs on until another is chosen.
const OPS_DEFAULT: (&str, &str) = ("claude", "haiku");
pub type Defaults = [Option<ModelConfig>; MODEL_ROLES.len()];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCheck {
    pub id: Option<i64>,
    pub name: String,
    pub command: String,
    pub directory: String,
    pub timeout_ms: i64,
    pub enabled: bool,
    pub quick: bool,
    pub report_required: bool,
}

pub(super) fn defaults(db: &Connection, project: i64) -> Result<Defaults> {
    models(
        db,
        "SELECT role,provider,model,effort FROM project_models WHERE project_id=?1",
        [project],
    )
}
/// Writes the user-wide models under the caller's immediate transaction; `merge` keeps the
/// roles `values` leaves unset. A change advances the user defaults version, so every
/// defaults form or preview opened before it is rejected as stale.
pub(super) fn update_default_models(tx: &Connection, values: &Defaults, merge: bool) -> Result<()> {
    let before = default_models(tx)?;
    let mut after = values.clone();
    if merge {
        for (new, old) in after.iter_mut().zip(&before) {
            if new.is_none() {
                new.clone_from(old);
            }
        }
    }
    if after != before {
        super::user_defaults::advance_version(tx)?;
        replace_default_models(tx, &after)?;
    }
    Ok(())
}

/// Replaces every user-wide model; the caller owns the transaction and the version.
pub(super) fn replace_default_models(tx: &Connection, values: &Defaults) -> Result<()> {
    tx.execute(
        "UPDATE user_defaults SET models_configured=1 WHERE id=1",
        [],
    )?;
    tx.execute("DELETE FROM default_models", [])?;
    for (role, model) in MODEL_ROLES.iter().zip(values) {
        if let Some(model) = model {
            tx.execute(
                "INSERT INTO default_models(role,provider,model,effort) VALUES (?1,?2,?3,?4)",
                params![role, model.provider, model.model, model.effort],
            )?;
        }
    }
    Ok(())
}

pub(super) fn default_models(db: &Connection) -> Result<Defaults> {
    Ok(with_builtin_models(
        saved_models(db)?,
        models_configured(db)?,
    ))
}

/// Read the available user defaults from a snapshot taken before schema reconciliation.
pub(super) fn default_models_for_preview(db: &Connection) -> Result<Defaults> {
    let (has_models, has_flag): (bool, bool) = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='default_models'),
                EXISTS(SELECT 1 FROM pragma_table_info('user_defaults') WHERE name='models_configured')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let values = if has_models {
        saved_models(db)?
    } else {
        Defaults::default()
    };
    Ok(with_builtin_models(
        values,
        has_flag && models_configured(db)?,
    ))
}

fn saved_models(db: &Connection) -> Result<Defaults> {
    models(
        db,
        "SELECT role,provider,model,effort FROM default_models",
        [],
    )
}

fn models_configured(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM user_defaults WHERE models_configured=1)",
        [],
        |row| row.get(0),
    )?)
}

fn with_builtin_models(mut values: Defaults, configured: bool) -> Defaults {
    for (role, value) in MODEL_ROLES.into_iter().zip(&mut values) {
        let (model, effort) = match role {
            // A model set saved before ops existed, or without one, still gets the default.
            "ops" => (OPS_DEFAULT.1, None),
            _ if configured => continue,
            "planning" | "review" => ("opus", Some("high")),
            "execution" | "validation" => ("sonnet", Some("high")),
            "remediation" => ("fable", Some("high")),
            _ => continue,
        };
        value.get_or_insert_with(|| ModelConfig {
            provider: OPS_DEFAULT.0.into(),
            model: model.into(),
            effort: effort.map(str::to_owned),
        });
    }
    values
}

pub(super) fn models(
    db: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Defaults> {
    let mut values = std::array::from_fn(|_| None);
    let mut stmt = db.prepare(sql)?;
    for row in stmt.query_map(params, |r| {
        Ok((
            r.get::<_, String>(0)?,
            ModelConfig {
                provider: r.get(1)?,
                model: r.get(2)?,
                effort: r.get(3)?,
            },
        ))
    })? {
        let (role, model) = row?;
        if let Some(index) = MODEL_ROLES.iter().position(|r| *r == role) {
            values[index] = Some(model);
        }
    }
    Ok(values)
}
/// Set up an empty check list under the registration or init transaction. Disabled and
/// customized checks count as existing configuration.
pub(super) fn discover_checks(
    db: &Connection,
    project: i64,
    root: &Path,
    name: &str,
    timeout: Option<i64>,
) -> Result<Option<&'static str>> {
    if !checks(db, project)?.is_empty() {
        return Ok(None);
    }
    let detected = crate::runner::setup::detect_checks(root);
    let Some(first) = detected.first() else {
        return Ok(None);
    };
    let source = first.source;
    require_checks_idle(db, project)?;
    let defaults = super::user_defaults::read_user_defaults(db)?;
    for (index, check) in detected.into_iter().enumerate() {
        let name = if index == 0 && name != "check" {
            name
        } else if index > 0 && name == check.name {
            "quick"
        } else {
            check.name
        };
        write_check(
            db,
            project,
            &ProjectCheck {
                id: None,
                name: name.into(),
                command: check.command,
                directory: ".".into(),
                quick: check.quick,
                report_required: false,
                enabled: true,
                timeout_ms: if index == 0 { timeout } else { None }
                    .unwrap_or_else(|| defaults.timeout_for_check(check.quick)),
            },
        )?;
    }
    Ok(Some(source))
}

pub(super) fn checks(db: &Connection, project: i64) -> Result<Vec<ProjectCheck>> {
    Ok(db.prepare("SELECT id,name,command,working_directory,timeout_ms,enabled,quick,report_required FROM project_checks WHERE project_id=?1 ORDER BY id")?.query_map([project], |r| Ok(ProjectCheck { id: Some(r.get(0)?), name: r.get(1)?, command: r.get(2)?, directory: r.get(3)?, timeout_ms: r.get(4)?, enabled: r.get(5)?, quick: r.get(6)?, report_required: r.get(7)? }))?.collect::<rusqlite::Result<_>>()?)
}
pub(super) fn delivery(db: &Connection, project: i64) -> Result<DeliveryConfig> {
    Ok(db
        .query_row(
            "SELECT row_version,mode,remote,base_branch FROM project_delivery WHERE project_id=?1",
            [project],
            |r| {
                Ok(DeliveryConfig {
                    version: r.get(0)?,
                    mode: r.get(1)?,
                    remote: r.get(2)?,
                    base_branch: r.get(3)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}
pub(super) fn validate_delivery(value: &DeliveryConfig) -> Result<()> {
    require(
        matches!(value.mode.as_str(), "local" | "direct" | "pr"),
        "Delivery mode must be local, direct or pr",
    )?;
    require(
        (value.mode == "local" && value.remote.is_empty())
            || (valid_ref_component(&value.remote) && !value.remote.contains('/')),
        "Remote must be a Git remote name",
    )?;
    require(
        (value.mode == "local" && value.base_branch.is_empty())
            || valid_ref_component(&value.base_branch),
        "Base branch must be a valid branch name",
    )
}
/// Delivery is fixed while an attempt or a queue session is live.
pub(super) fn require_delivery_idle(db: &Connection, project: i64) -> Result<()> {
    require(!db.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE project_id=?1 AND state IN ('running','paused','waiting'))", [project], |r| r.get::<_, bool>(0))?, "Cannot change delivery during a live attempt")?;
    require(!db.query_row("SELECT EXISTS(SELECT 1 FROM execution_sessions WHERE project_id=?1 AND state IN ('running','resume_requested'))", [project], |r| r.get::<_, bool>(0))?, "Cannot change delivery during a live queue session")
}
pub(super) fn require_checks_idle(db: &Connection, project: i64) -> Result<()> {
    let permitted = db.query_row(
        "SELECT NOT EXISTS (
            SELECT 1 FROM attempts a WHERE a.project_id=?1 AND a.state IN ('running','paused','waiting')
              AND NOT (a.wait_reason IS 'dependency'
                AND NOT EXISTS (SELECT 1 FROM project_checks c WHERE c.project_id=?1 AND c.enabled=1)
                AND EXISTS (SELECT 1 FROM task_requirements q
                    WHERE q.attempt_id=a.id AND q.item=?2 AND q.state='waiting'
                      AND q.kind='registered_tool' AND q.requested_by_kind='system' AND q.requested_by='supervisor'))
        )",
        params![project, super::dependency::PROJECT_SETUP],
        |row| row.get(0),
    )?;
    require(permitted, "Cannot change checks during a live attempt")
}
/// A check needs its parts and a working directory that exists inside the project at `root`.
pub(super) fn validate_check(root: &std::path::Path, value: &ProjectCheck) -> Result<()> {
    require(
        !value.name.trim().is_empty() && !value.command.trim().is_empty() && value.timeout_ms > 0,
        "Check needs a name, command and positive timeout",
    )?;
    let directory = std::path::Path::new(&value.directory);
    require(
        !value.directory.trim().is_empty()
            && !directory.is_absolute()
            && !directory
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
        "Check directory must be relative within the project",
    )?;
    require(
        root.join(directory).canonicalize()?.starts_with(root) && root.join(directory).is_dir(),
        "Check directory must exist within the project",
    )
}
/// Updates the check `value.id` names, or adds a new one.
pub(super) fn write_check(db: &Connection, project: i64, value: &ProjectCheck) -> Result<()> {
    if let Some(id) = value.id {
        require(db.execute("UPDATE project_checks SET name=?3,command=?4,working_directory=?5,timeout_ms=?6,enabled=?7,quick=?8,report_required=?9 WHERE project_id=?1 AND id=?2", params![project,id,value.name,value.command,value.directory,value.timeout_ms,value.enabled,value.quick,value.report_required])? == 1, "Check no longer exists")?;
    } else {
        db.execute("INSERT INTO project_checks(project_id,name,command,working_directory,timeout_ms,enabled,quick,report_required) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)", params![project,value.name,value.command,value.directory,value.timeout_ms,value.enabled,value.quick,value.report_required])?;
    }
    Ok(())
}
/// Sets this project's own model for `role`.
pub(super) fn write_override(
    db: &Connection,
    project: i64,
    role: &str,
    model: &ModelConfig,
) -> Result<()> {
    db.execute("INSERT INTO project_models(project_id,role,provider,model,effort) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(project_id,role) DO UPDATE SET provider=excluded.provider,model=excluded.model,effort=excluded.effort", params![project,role,model.provider,model.model,model.effort])?;
    Ok(())
}
/// Stores `value` as delivery version `version`; the branch and owned tip survive only when
/// mode, remote and base branch are unchanged.
pub(super) fn write_delivery(
    tx: &Transaction<'_>,
    project: i64,
    version: i64,
    value: &DeliveryConfig,
) -> Result<()> {
    tx.execute("INSERT INTO project_delivery(project_id,row_version,mode,remote,base_branch) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(project_id) DO UPDATE SET row_version=excluded.row_version,mode=excluded.mode,remote=excluded.remote,base_branch=excluded.base_branch,branch=CASE WHEN project_delivery.mode=excluded.mode AND project_delivery.remote=excluded.remote AND project_delivery.base_branch=excluded.base_branch THEN project_delivery.branch ELSE NULL END,owned_tip=CASE WHEN project_delivery.mode=excluded.mode AND project_delivery.remote=excluded.remote AND project_delivery.base_branch=excluded.base_branch THEN project_delivery.owned_tip ELSE NULL END", params![project,version,value.mode,value.remote,value.base_branch])?;
    Ok(())
}
impl Service {
    pub fn delivery_config(&self) -> Result<DeliveryConfig> {
        delivery(self.db.connection(), self.project_id)
    }
    pub fn save_delivery_config(
        &mut self,
        expected: &DeliveryConfig,
        value: &DeliveryConfig,
    ) -> Result<DeliveryConfig> {
        validate_delivery(value)?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_delivery_idle(&tx, self.project_id)?;
        let current = delivery(&tx, self.project_id)?;
        require(
            &current == expected,
            "Delivery configuration changed elsewhere; reopen the form",
        )?;
        let version = current
            .version
            .checked_add(1)
            .ok_or_else(|| Error::Conflict("Delivery version exhausted".into()))?;
        write_delivery(&tx, self.project_id, version, value)?;
        tx.commit()?;
        Ok(DeliveryConfig {
            version,
            ..value.clone()
        })
    }
    /// The models a task defined now starts with, resolved through the project override,
    /// the selected profile and the user defaults. A role no layer sets stays unset.
    pub fn project_defaults(&self) -> Result<Defaults> {
        Ok(profiles::effective_models(&profiles::resolve(
            self.db.connection(),
            Some(self.project_id),
        )?))
    }
    /// Only this project's own overrides; an unset role inherits.
    pub fn project_overrides(&self) -> Result<Defaults> {
        defaults(self.db.connection(), self.project_id)
    }
    /// The user-wide model defaults every project inherits below its profile.
    pub fn new_project_defaults(&self) -> Result<Defaults> {
        default_models(self.db.connection())
    }
    /// Replaces the user-wide defaults; a project's own overrides still win.
    pub fn save_new_project_defaults(&mut self, values: &Defaults) -> Result<()> {
        self.write_new_project_defaults(values, false)
    }
    /// Sets the user-wide default of every role `values` configures and leaves the others.
    pub fn merge_new_project_defaults(&mut self, values: &Defaults) -> Result<()> {
        self.write_new_project_defaults(values, true)
    }
    fn write_new_project_defaults(&mut self, values: &Defaults, merge: bool) -> Result<()> {
        for (role, model) in MODEL_ROLES.iter().zip(values) {
            if let Some(model) = model {
                self.validate_model(role, model)?;
            }
        }
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        update_default_models(&tx, values, merge)?;
        tx.commit()?;
        Ok(())
    }
    /// Whether writable agent turns in this project may use the network.
    pub fn agent_network(&self) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT agent_network FROM projects WHERE id=?1",
            [self.project_id],
            |r| r.get(0),
        )?)
    }
    pub fn set_agent_network(&mut self, enabled: bool) -> Result<()> {
        self.db.connection().execute(
            "UPDATE projects SET agent_network=?2 WHERE id=?1",
            params![self.project_id, enabled],
        )?;
        Ok(())
    }
    /// Whether a task's first attempt runs the project checks before any agent works.
    pub fn check_before_task(&self) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT check_before_task FROM projects WHERE id=?1",
            [self.project_id],
            |r| r.get(0),
        )?)
    }
    pub fn set_check_before_task(&mut self, enabled: bool) -> Result<()> {
        self.db.connection().execute(
            "UPDATE projects SET check_before_task=?2 WHERE id=?1",
            params![self.project_id, enabled],
        )?;
        Ok(())
    }

    pub fn cache_maintenance(&self) -> Result<CacheMaintenance> {
        Ok(self.db.connection().query_row(
            "SELECT name,root_path,cache_maintenance_command,cache_maintenance_timeout_ms,
                    cache_maintenance_version FROM projects WHERE id=?1",
            [self.project_id],
            |r| {
                Ok(CacheMaintenance {
                    project: r.get(0)?,
                    root: std::ffi::OsString::from_vec(r.get(1)?).into(),
                    command: r.get(2)?,
                    timeout_ms: r.get(3)?,
                    version: r.get(4)?,
                })
            },
        )?)
    }

    /// The last start stays pending until the runner has verified a clean worktree.
    /// A revised task can open another attempt while keeping the old one's workspace.
    pub(crate) fn pending_cache_maintenance(&self, run: &execution::Run) -> Result<Option<String>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT workflow_key FROM events WHERE project_id=?1 AND task_id=?2
             AND kind IN ('cache_maintenance.started','cache_maintenance.checked')
             ORDER BY id DESC LIMIT 1",
                params![self.project_id, run.task],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    pub(crate) fn record_cache_maintenance(
        &self,
        run: &execution::Run,
        kind: &str,
        level: &str,
        message: &str,
        command: Option<&str>,
    ) -> Result<()> {
        require(
            self.db.connection().execute(
                "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message,workflow_key)
                 SELECT project_id,task_id,id,?3,?4,?5,?6,?7 FROM attempts
                 WHERE id=?1 AND execution_token=?2 AND state='running'",
                params![run.attempt, run.token, now_ms(), kind, level, message, command],
            )? == 1,
            "Runner lost ownership during cache maintenance",
        )
    }

    /// A local opt-in cannot change while a runner holds this project's registration.
    pub fn save_cache_maintenance(
        &self,
        paths: &Paths,
        expected: &CacheMaintenance,
        command: Option<&str>,
        timeout_ms: i64,
    ) -> Result<CacheMaintenance> {
        require(
            matches!(self.actor.kind, ActorKind::Human),
            "Only the project owner can change cache maintenance",
        )?;
        if let Some(command) = command {
            require(
                !command.trim().is_empty() && !command.chars().any(char::is_control),
                "Enter a nonempty shell command on one line",
            )?;
        }
        require(timeout_ms > 0, "Enter a positive timeout in milliseconds")?;
        let _idle =
            crate::runner::registration::claim(paths, self.project_id)?.ok_or_else(|| {
                Error::Conflict(
                    "Stop the project's runner before changing cache maintenance".into(),
                )
            })?;
        let updated = self.db.connection().execute(
            "UPDATE projects SET cache_maintenance_command=?2, cache_maintenance_timeout_ms=?3,
             cache_maintenance_version=cache_maintenance_version+1
             WHERE id=?1 AND cache_maintenance_version=?4 AND root_path=?5",
            params![
                self.project_id,
                command,
                timeout_ms,
                expected.version,
                expected.root.as_os_str().as_encoded_bytes()
            ],
        )?;
        require(
            updated == 1,
            "Cache maintenance changed elsewhere; read it again",
        )?;
        self.cache_maintenance()
    }
    pub(crate) fn discover_checks(
        &mut self,
        name: &str,
        timeout: Option<i64>,
    ) -> Result<Option<&'static str>> {
        let root = self.project_root()?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let source = discover_checks(&tx, self.project_id, &root, name, timeout)?;
        tx.commit()?;
        Ok(source)
    }

    pub fn project_checks(&self) -> Result<Vec<ProjectCheck>> {
        checks(self.db.connection(), self.project_id)
    }
    /// Replaces this project's overrides. `expected` is what [`Self::project_overrides`]
    /// returned; an unset role is cleared and inherits again.
    pub fn save_project_overrides(&mut self, expected: &Defaults, values: &Defaults) -> Result<()> {
        for (role, model) in MODEL_ROLES.iter().zip(values) {
            if let Some(model) = model {
                self.validate_model(role, model)?;
            }
        }
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(
            &defaults(&tx, self.project_id)? == expected,
            "Defaults changed elsewhere; cancel and reopen this form",
        )?;
        for (role, model) in MODEL_ROLES.iter().zip(values) {
            if let Some(model) = model {
                write_override(&tx, self.project_id, role, model)?;
            } else {
                tx.execute(
                    "DELETE FROM project_models WHERE project_id=?1 AND role=?2",
                    params![self.project_id, role],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn save_check(&mut self, expected: &[ProjectCheck], value: &ProjectCheck) -> Result<()> {
        validate_check(&self.project_root()?, value)?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_checks_idle(&tx, self.project_id)?;
        require(
            checks(&tx, self.project_id)? == expected,
            "Checks changed elsewhere; cancel and reopen this form",
        )?;
        require(
            !expected
                .iter()
                .any(|c| c.name == value.name && c.id != value.id),
            "A check with this name already exists",
        )?;
        write_check(&tx, self.project_id, value)?;
        tx.commit()?;
        Ok(())
    }
}
