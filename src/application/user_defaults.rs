//! Reusable settings a new project starts with, kept once per user and instance.
//!
//! Models live in `default_models`; the rest is one row, including the profile a new
//! project selects. That row's version guards both: every models writer advances it. A new
//! project copies the settings and inherits the models. An existing project changes only
//! through [`Service::apply_user_defaults`], after [`Service::defaults_preview`] showed each
//! effective value. Commands, directories, remotes and branches are never part of the
//! defaults.
use super::{
    configuration::{self, DeliveryConfig, MODEL_ROLES},
    preferences::{Continuation, PlannerApproval},
    *,
};
use rusqlite::Connection;
use serde::Serialize;
use std::path::Path;

pub const DEFAULT_CHECK_TIMEOUT_MS: i64 = 3_600_000;
pub const QUICK_CHECK_TIMEOUT_MS: i64 = 600_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UserDefaults {
    pub version: i64,
    pub agent_network: bool,
    pub check_before_task: bool,
    pub check_timeout_ms: i64,
    pub continuation: Continuation,
    pub planner_approval: PlannerApproval,
    pub delivery_mode: String,
    /// Name of the profile a newly registered project selects.
    pub default_profile: Option<String>,
}

impl Default for UserDefaults {
    fn default() -> Self {
        Self {
            version: 0,
            agent_network: true,
            check_before_task: true,
            check_timeout_ms: DEFAULT_CHECK_TIMEOUT_MS,
            continuation: Continuation::default(),
            planner_approval: PlannerApproval::default(),
            delivery_mode: "direct".into(),
            default_profile: None,
        }
    }
}

impl UserDefaults {
    pub fn timeout_for_check(&self, quick: bool) -> i64 {
        if quick {
            QUICK_CHECK_TIMEOUT_MS
        } else {
            self.check_timeout_ms
        }
    }
}

/// One setting with the project's value and the value the user defaults would give it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DefaultsRow {
    pub setting: String,
    pub current: String,
    pub default: String,
    /// Applying changes this setting.
    pub changes: bool,
}

pub fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

pub(super) fn validate_user_defaults(value: &UserDefaults) -> Result<()> {
    require(
        matches!(value.delivery_mode.as_str(), "local" | "direct" | "pr"),
        "Delivery mode must be local, direct or pr",
    )?;
    require(
        value.check_timeout_ms > 0,
        "Check timeout must be a positive number of milliseconds",
    )
}

pub(super) fn read_user_defaults(db: &Connection) -> Result<UserDefaults> {
    Ok(db
        .query_row(
            "SELECT row_version,agent_network,check_before_task,check_timeout_ms,continuation,planner_approval,delivery_mode,(SELECT name FROM model_profiles WHERE id=default_profile_id) FROM user_defaults WHERE id=1",
            [],
            |r| {
                let continuation: String = r.get(4)?;
                let approval: String = r.get(5)?;
                Ok(UserDefaults {
                    version: r.get(0)?,
                    agent_network: r.get(1)?,
                    check_before_task: r.get(2)?,
                    check_timeout_ms: r.get(3)?,
                    continuation: Continuation::parse(&continuation).unwrap_or_default(),
                    planner_approval: PlannerApproval::parse(&approval).unwrap_or_default(),
                    delivery_mode: r.get(6)?,
                    default_profile: r.get(7)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

/// Advances the version under the caller's immediate transaction when another part of
/// the defaults, such as the models, changed; a missing row starts from the defaults.
pub(super) fn advance_version(tx: &Connection) -> Result<()> {
    let current = read_user_defaults(tx)?;
    write_user_defaults(tx, next_version(current.version)?, &current)
}

pub(super) fn next_version(version: i64) -> Result<i64> {
    version
        .checked_add(1)
        .ok_or_else(|| Error::Conflict("User defaults version exhausted".into()))
}

pub(super) fn write_user_defaults(
    tx: &Connection,
    version: i64,
    value: &UserDefaults,
) -> Result<()> {
    let profile: Option<i64> = match &value.default_profile {
        Some(name) => Some(
            tx.query_row("SELECT id FROM model_profiles WHERE name=?1", [name], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::Conflict(format!("Unknown profile {name}")))?,
        ),
        None => None,
    };
    tx.execute(
        "INSERT INTO user_defaults(id,row_version,agent_network,check_before_task,check_timeout_ms,continuation,planner_approval,delivery_mode,default_profile_id) VALUES (1,?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(id) DO UPDATE SET row_version=excluded.row_version,agent_network=excluded.agent_network,check_before_task=excluded.check_before_task,check_timeout_ms=excluded.check_timeout_ms,continuation=excluded.continuation,planner_approval=excluded.planner_approval,delivery_mode=excluded.delivery_mode,default_profile_id=excluded.default_profile_id",
        params![
            version,
            value.agent_network,
            value.check_before_task,
            value.check_timeout_ms,
            value.continuation.name(),
            value.planner_approval.name(),
            value.delivery_mode,
            profile
        ],
    )?;
    Ok(())
}

pub fn model_text(model: Option<&ModelConfig>) -> String {
    model.map_or_else(
        || "unconfigured".into(),
        |model| match &model.effort {
            Some(effort) => format!("{} / {effort}", model.identifier()),
            None => model.identifier(),
        },
    )
}

fn live_attempt(db: &Connection, project: i64) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts WHERE project_id=?1 AND state IN ('running','paused','waiting'))",
        [project],
        |r| r.get(0),
    )?)
}

fn row(setting: &str, current: String, default: String) -> DefaultsRow {
    DefaultsRow {
        setting: setting.into(),
        changes: current != default,
        current,
        default,
    }
}

impl Service {
    pub fn user_defaults(&self) -> Result<UserDefaults> {
        read_user_defaults(self.db.connection())
    }

    /// Replaces the non-model defaults new projects start with. Existing projects keep theirs.
    pub fn save_user_defaults(
        &mut self,
        expected: &UserDefaults,
        value: &UserDefaults,
    ) -> Result<UserDefaults> {
        self.save_defaults(expected, value, None)
    }

    /// Saves the settings and the role models in one transaction under the settings
    /// version, which every models writer also advances: a form opened before any of
    /// those writes is rejected and nothing changes.
    pub fn save_new_project_setup(
        &mut self,
        expected: &UserDefaults,
        value: &UserDefaults,
        models: &configuration::Defaults,
    ) -> Result<UserDefaults> {
        self.save_defaults(expected, value, Some(models))
    }

    fn save_defaults(
        &mut self,
        expected: &UserDefaults,
        value: &UserDefaults,
        models: Option<&configuration::Defaults>,
    ) -> Result<UserDefaults> {
        validate_user_defaults(value)?;
        for (role, model) in MODEL_ROLES.iter().zip(models.into_iter().flatten()) {
            if let Some(model) = model {
                self.validate_model(role, model)?;
            }
        }
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(
            read_user_defaults(&tx)? == *expected,
            "User defaults changed elsewhere; reopen the form",
        )?;
        let version = next_version(expected.version)?;
        write_user_defaults(&tx, version, value)?;
        if let Some(models) = models {
            configuration::replace_default_models(&tx, models)?;
        }
        tx.commit()?;
        Ok(UserDefaults {
            version,
            ..value.clone()
        })
    }

    /// This project's effective values beside what the user defaults would set.
    pub fn defaults_preview(&self, config: &Path) -> Result<Vec<DefaultsRow>> {
        let preferences = self.preferences(config)?;
        preview_rows(self.db.connection(), self.project_id, &preferences)
    }

    /// Applies the previewed defaults to this project. `expected` is the preview the user
    /// saw. One immediate transaction refuses during live work, requires the preview to
    /// still be current, and writes delivery mode, flags, check timeouts and models; the
    /// preferences file follows under its own lock. If that last step fails, the error is
    /// returned and a new preview shows the remaining difference. Remote, base branch and
    /// check commands stay.
    pub fn apply_user_defaults(
        &mut self,
        config: &Path,
        expected: &[DefaultsRow],
    ) -> Result<Vec<DefaultsRow>> {
        let saved = self.preferences(config)?;
        let user = self.user_defaults()?;
        for row in self.new_project_effective()? {
            if let Some(model) = &row.model {
                self.validate_model(row.role, model)?;
            }
        }
        let project = self.project_id;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(
            !live_attempt(&tx, project)?,
            "Cannot apply defaults during a live attempt",
        )?;
        require(
            !tx.query_row("SELECT EXISTS(SELECT 1 FROM execution_sessions WHERE project_id=?1 AND state IN ('running','resume_requested'))", [project], |r| r.get::<_, bool>(0))?,
            "Cannot apply defaults during a live queue session",
        )?;
        require(
            read_user_defaults(&tx)? == user && preview_rows(&tx, project, &saved)? == expected,
            "Project or defaults changed since the preview; preview them again",
        )?;
        let delivery = configuration::delivery(&tx, project)?;
        if delivery.mode != user.delivery_mode {
            let version = delivery
                .version
                .checked_add(1)
                .ok_or_else(|| Error::Conflict("Delivery version exhausted".into()))?;
            let value = DeliveryConfig {
                mode: user.delivery_mode.clone(),
                ..delivery
            };
            configuration::write_delivery(&tx, project, version, &value)?;
        }
        tx.execute(
            "UPDATE projects SET agent_network=?2,check_before_task=?3 WHERE id=?1",
            params![project, user.agent_network, user.check_before_task],
        )?;
        for check in configuration::checks(&tx, project)? {
            tx.execute(
                "UPDATE project_checks SET timeout_ms=?2 WHERE id=?1",
                params![check.id, user.timeout_for_check(check.quick)],
            )?;
        }
        // The project inherits what a new project would: the default profile, and for each
        // role the user's value. A role with no such value keeps its current model, pinned
        // as the project's own when it came from a layer that is about to change.
        let now = profiles::resolve(&tx, Some(project))?;
        let target = profiles::resolve(&tx, None)?;
        for (now, target) in now.iter().zip(&target) {
            if target.model.is_some() {
                tx.execute(
                    "DELETE FROM project_models WHERE project_id=?1 AND role=?2",
                    params![project, now.role],
                )?;
            } else if let (Some(model), false) =
                (&now.model, now.source == profiles::Source::Project)
            {
                tx.execute("INSERT INTO project_models(project_id,role,provider,model,effort) VALUES (?1,?2,?3,?4,?5)", params![project, now.role, model.provider, model.model, model.effort])?;
            }
        }
        tx.execute(
            "UPDATE projects SET profile_id=(SELECT default_profile_id FROM user_defaults WHERE id=1) WHERE id=?1",
            [project],
        )?;
        tx.commit()?;
        if saved.continuation != user.continuation
            || saved.planner_approval != user.planner_approval
        {
            let value = preferences::Preferences {
                continuation: user.continuation,
                planner_approval: user.planner_approval,
                ..saved.clone()
            };
            self.save_preferences(config, &saved, &value)?;
        }
        self.defaults_preview(config)
    }
}

/// The project's effective values beside the defaults, read from one connection so an
/// open transaction sees a consistent snapshot. `preferences` are file-backed.
fn preview_rows(
    db: &Connection,
    project: i64,
    preferences: &preferences::Preferences,
) -> Result<Vec<DefaultsRow>> {
    let user = read_user_defaults(db)?;
    let own = profiles::resolve(db, Some(project))?;
    let new = profiles::resolve(db, None)?;
    let profile_name = |id: Option<i64>| -> Result<String> {
        Ok(id
            .map(|id| {
                db.query_row("SELECT name FROM model_profiles WHERE id=?1", [id], |r| {
                    r.get(0)
                })
            })
            .transpose()?
            .unwrap_or_else(|| "none".into()))
    };
    let mut rows = vec![row(
        "profile",
        profile_name(db.query_row(
            "SELECT profile_id FROM projects WHERE id=?1",
            [project],
            |r| r.get(0),
        )?)?,
        profile_name(
            db.query_row(
                "SELECT default_profile_id FROM user_defaults WHERE id=1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .flatten(),
        )?,
    )];
    for (own, new) in own.iter().zip(&new) {
        let current = model_text(own.model.as_ref());
        // A role without a user value keeps the project's own model.
        let default = new
            .model
            .as_ref()
            .map_or_else(|| current.clone(), |model| model_text(Some(model)));
        rows.push(row(&format!("{} model", own.role), current, default));
    }
    let checks = configuration::checks(db, project)?;
    let describe = |defaults: bool| {
        if checks.is_empty() {
            return "no checks".to_owned();
        }
        checks
            .iter()
            .map(|check| {
                let ms = if defaults {
                    user.timeout_for_check(check.quick)
                } else {
                    check.timeout_ms
                };
                if checks.len() == 1 {
                    format!("{ms} ms")
                } else {
                    format!("{} {ms} ms", check.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let current_timeout = describe(false);
    let default_timeout = describe(true);
    let (network, baseline): (bool, bool) = db.query_row(
        "SELECT agent_network,check_before_task FROM projects WHERE id=?1",
        [project],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    rows.extend([
        row(
            "agent network",
            on_off(network).into(),
            on_off(user.agent_network).into(),
        ),
        row(
            "baseline checks",
            on_off(baseline).into(),
            on_off(user.check_before_task).into(),
        ),
        row("check timeout", current_timeout, default_timeout),
        row(
            "run mode",
            preferences.continuation.name().into(),
            user.continuation.name().into(),
        ),
        row(
            "planner approval",
            preferences.planner_approval.name().into(),
            user.planner_approval.name().into(),
        ),
        row(
            "delivery mode",
            configuration::delivery(db, project)?.mode,
            user.delivery_mode,
        ),
    ]);
    Ok(rows)
}
