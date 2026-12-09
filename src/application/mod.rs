//! Shared application commands. Neither terminal state nor demo fixtures enter this layer.

/// A closed set of names stored as TEXT: `as_str` is the stored and displayed name, the
/// one spelling Rust code and SQL parameters share, and reading any other name fails.
macro_rules! stored_names {
    ($(#[$meta:meta])* pub enum $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)+
        }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant,)+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }

            pub fn parse(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.as_str() == name)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl rusqlite::ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
                Ok(self.as_str().into())
            }
        }

        impl rusqlite::types::FromSql for $name {
            fn column_result(
                value: rusqlite::types::ValueRef<'_>,
            ) -> rusqlite::types::FromSqlResult<Self> {
                let name = value.as_str()?;
                Self::parse(name).ok_or_else(|| {
                    rusqlite::types::FromSqlError::Other(
                        format!("unknown {} {name:?}", stringify!($name)).into(),
                    )
                })
            }
        }
    };
}

pub(crate) mod artifacts;
pub mod brief;
pub mod cause;
pub(crate) mod check_report;
pub(crate) mod check_timeout;
mod commands;
mod evidence;
mod evidence_path;
pub mod evidence_pin;
mod model_validation;
mod output_text;
pub(crate) mod repeat_checks;
pub(crate) mod resource_breach;
pub mod resource_limits;
mod review_bundle;
pub use commands::{Filing, FollowUp, PlannedTask};
pub use evidence::{EvidenceCursor, EvidenceMatch, EvidenceSearch};
pub(crate) use output_text::visible_controls;
pub mod categories;
pub mod collection;
pub mod configuration;
pub mod delivery;
pub mod dependency;
pub(crate) mod direction;
pub mod discussion;
pub(crate) mod escalation;
pub mod execution;
pub(crate) mod explanation;
pub mod factory;
pub mod interventions;
pub(crate) mod knowledge;
pub mod lenses;
pub mod lifecycle;
pub mod limits;
pub(crate) mod ops;
pub mod overview;
pub mod preferences;
pub mod profiles;
pub mod progress;
pub mod prompt;
mod queries;
pub(crate) mod queue_review;
pub mod registry;
pub(crate) mod repair_round;
pub mod retention;
pub(crate) mod reversal;
pub(crate) mod scoped;
pub mod search;
pub mod session;
pub mod settings;
pub(crate) mod situation;
pub mod stats;
pub mod stop;
pub mod usage_report;
pub mod user_defaults;
pub(crate) mod workflow;
pub use queries::{Event, WaitingResume};
pub mod transfer;

use crate::storage::{Database, Error, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const ROLES: [&str; 4] = ["execution", "review", "validation", "remediation"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Ai,
    Human,
    /// Documents and plans: runs like an AI task, but no project checks.
    Docs,
}
impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ai => "ai",
            Self::Human => "human",
            Self::Docs => "docs",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "ai" => Some(Self::Ai),
            "human" => Some(Self::Human),
            "docs" => Some(Self::Docs),
            _ => None,
        }
    }
    /// Whether the supervisor runs this kind with AI workers, judges and validators.
    pub fn runs_ai(self) -> bool {
        self != Self::Human
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct ModelConfig {
    pub provider: String,
    pub model: String,
    pub effort: Option<String>,
}

impl ModelConfig {
    /// Effort spellings each provider accepts.
    pub fn accepted_efforts(provider: &str) -> Option<&'static [&'static str]> {
        match provider {
            "codex" => Some(&["minimal", "low", "medium", "high", "xhigh", "max", "ultra"]),
            "claude" => Some(&["low", "medium", "high", "xhigh", "max"]),
            "opencode" => Some(&["low", "medium", "high", "max"]),
            _ => None,
        }
    }

    /// Context-free shape validation; Service also checks effort spellings.
    pub fn validate_for_role(&self, role: &str) -> Result<()> {
        require(
            !self.provider.trim().is_empty() && !self.model.trim().is_empty(),
            &format!("{role} provider and model are required together"),
        )?;
        require(
            Self::accepted_efforts(&self.provider).is_some(),
            &format!(
                "{role} model {}/{}: unsupported provider; use codex, claude or opencode",
                self.provider, self.model
            ),
        )?;
        if let Some(effort) = &self.effort {
            require(
                !effort.trim().is_empty(),
                &format!("{role} effort must be nonempty or none"),
            )?;
        }
        Ok(())
    }
    /// The model a provider uses when only the provider is named: Claude Code runs Sonnet.
    pub fn default_model(provider: &str) -> Option<&'static str> {
        (provider == "claude").then_some("sonnet")
    }

    /// "provider/model" (OpenCode models keep their own "vendor/model" after the first slash),
    /// or a provider alone when it has a default model.
    pub fn split_identifier(identifier: &str) -> std::result::Result<(String, String), String> {
        let identifier = identifier.trim();
        let (provider, model) = match identifier.split_once('/') {
            Some((provider, model)) => (provider.trim(), model.trim()),
            None => (
                identifier,
                Self::default_model(identifier).unwrap_or_default(),
            ),
        };
        if provider.is_empty() || model.is_empty() {
            return Err("Use provider/model (for example claude/sonnet), or leave blank".into());
        }
        Ok((provider.into(), model.into()))
    }

    /// "provider/model", the inverse of [`Self::split_identifier`].
    pub fn identifier(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    /// A dialog's identifier and effort fields; both blank means unconfigured.
    pub fn from_fields(
        identifier: &str,
        effort: &str,
    ) -> std::result::Result<Option<Self>, String> {
        if identifier.trim().is_empty() {
            return if effort.trim().is_empty() {
                Ok(None)
            } else {
                Err("Effort requires a provider/model".into())
            };
        }
        let (provider, model) = Self::split_identifier(identifier)?;
        Ok(Some(Self {
            provider,
            model,
            effort: (!effort.trim().is_empty()).then(|| effort.trim().into()),
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    pub title: String,
    pub goal: String,
    pub kind: Kind,
    /// The work category by name; `None` takes the default of the kind. A stored revision
    /// always names the category it pinned (none for Human work).
    pub category: Option<String>,
    /// The review lenses by name, in review order. `None` takes the project's defaults and
    /// an empty list keeps the ordinary single review; a stored revision always names the
    /// lenses it pinned.
    pub lenses: Option<Vec<String>>,
    pub criteria: Vec<String>,
    pub models: [Option<ModelConfig>; 4],
    pub attempt_limit: Option<i64>,
    /// Task limit: active time across all attempts.
    pub timeout_ms: Option<i64>,
    /// Stage limit: one agent turn; restarts with every result.
    pub stage_timeout_ms: Option<i64>,
    /// Consecutive full check runs required to verify the task's work.
    pub check_runs: i64,
}
impl Definition {
    pub(crate) fn validate_text(&self) -> std::result::Result<(), &'static str> {
        if self.title.trim().is_empty() || self.goal.trim().is_empty() {
            return Err("Title and goal are required");
        }
        if self.criteria.is_empty() || self.criteria.iter().any(|s| s.trim().is_empty()) {
            return Err("At least one nonempty acceptance criterion is required");
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_text()
            .map_err(|message| Error::Conflict(message.into()))?;
        require(self.check_runs > 0, "Check runs must be positive")?;
        require(
            self.attempt_limit.is_none_or(|n| n > 0)
                && self.timeout_ms.is_none_or(|n| n > 0)
                && self.stage_timeout_ms.is_none_or(|n| n > 0),
            "Limits must be positive or unlimited",
        )?;
        for (role, model) in ROLES.iter().zip(&self.models) {
            if let Some(model) = model {
                model.validate_for_role(role)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Revision {
    pub number: i64,
    pub lifecycle: String,
    pub definition: Definition,
    pub actor: Option<String>,
    /// The category and templates this revision pinned; `None` for Human work.
    pub category: Option<categories::Category>,
    /// The review lenses this revision pinned, in review order; none means the ordinary
    /// single review.
    pub lenses: Vec<lenses::Lens>,
    pub(crate) preparation: Option<queue_review::Outcome>,
    /// What the planner found against earlier decisions, when it found something.
    pub(crate) reversal: Option<reversal::Record>,
}
impl Revision {
    /// Whether the project's checks gate this revision's work.
    pub fn runs_checks(&self) -> bool {
        self.category.as_ref().is_some_and(|c| c.checks)
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct Attempt {
    pub id: i64,
    pub revision: i64,
    pub state: String,
    pub outcome: Option<String>,
    /// check, review, validation, agent, transport, protocol, environment, timeout, ...
    pub failure_category: Option<String>,
    /// Work time recorded by the supervisor, through its last heartbeat after a crash.
    pub active_ms: i64,
    /// Live waits advance until the attempt finishes; closed intervals remain fixed.
    pub waiting_ms: i64,
    #[serde(flatten)]
    pub owner: interventions::OwnerEffort,
    pub usage: usage_report::UsageTotals,
    pub role_usage: Vec<usage_report::RoleUsage>,
    pub wait_reason: Option<String>,
    pub resume_at_ms: Option<i64>,
    pub session: Option<i64>,
    pub logs: Vec<String>,
    pub output_pruned: bool,
    /// Bytes already removed while a bounded output cleanup is still in progress.
    pub output_pruning_bytes: i64,
    pub output_pruning_records: i64,
    pub cost_microusd: Option<i64>,
    /// Supervisor outcome or wait message; worker claims live on execution steps.
    pub report: Option<String>,
    #[serde(skip)]
    pub(crate) repair: Option<progress::Repair>,
    #[serde(skip)]
    pub(crate) observer_handoff: Option<execution::ObserverHandoff>,
    #[serde(skip)]
    pub(crate) observer_blocker: Option<String>,
    #[serde(skip)]
    pub(crate) workflow: Option<workflow::Workflow>,
    pub(crate) repair_rounds: Vec<repair_round::RepairRound>,
    /// The final judge's call after each validation, oldest first.
    pub(crate) direction_calls: Vec<direction::Recorded>,
    /// Most recent completed execution step's claim, separate from supervisor evidence.
    pub worker_claim: Option<String>,
    /// The ops model's one sentence for what the owner has to read about this attempt.
    pub summary: Option<String>,
    pub steps: Vec<Step>,
    /// Every specialist review of this attempt, each attributed to its lens.
    pub lens_reviews: Vec<lenses::Review>,
    pub artifacts: Vec<Artifact>,
    /// Set while the attempt is paused on a resource limit.
    #[serde(default)]
    pub resource_pause: Option<resource_limits::ResourcePause>,
    /// Set when some of the attempt's evidence was not archived.
    #[serde(default)]
    pub truncated_evidence: Option<collection::Truncated>,
}
impl Attempt {
    /// Keep in step with the `attempts_used` predicate in the task_details view.
    pub(crate) fn spends_coding_attempt(&self) -> bool {
        self.state == "succeeded"
            || self.state == "failed"
                && matches!(
                    self.failure_category.as_deref(),
                    Some("check" | "review" | "validation" | "agent" | "unknown")
                )
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct Artifact {
    pub id: i64,
    pub name: String,
    pub media_type: String,
    pub size_bytes: i64,
    pub checksum_sha256: Option<String>,
    pub source_tree: Option<String>,
    pub pruned: bool,
}
/// One supervisor step of an attempt (execution, check, review, validation, remediation).
#[derive(Clone, Debug, Serialize)]
pub struct Step {
    pub role: String,
    pub state: String,
    pub report: Option<String>,
    /// Provenance of `report` in CLI JSON.
    pub report_kind: String,
    /// The review lens a specialist review step ran through.
    pub lens: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub check_name: Option<String>,
    pub counts: Option<CheckCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_report: Option<check_report::Report>,
    /// The ktask release that recorded the step; null on steps older than the record.
    pub ktask_version: Option<String>,
    /// SHA-256 of the AI turn's prompt template; null for checks and older steps.
    pub prompt_hash: Option<String>,
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct CheckCounts {
    pub passed: i64,
    pub failed: i64,
    pub ignored: i64,
}
#[derive(Clone, Debug)]
pub struct Task {
    pub id: i64,
    pub discussion: discussion::Counts,
    pub version: i64,
    pub lifecycle: String,
    pub status: String,
    pub order_key: String,
    pub stop_after_completion: bool,
    /// The one question this task asks the owner, while it is open.
    pub escalation: Option<String>,
    pub origin_task_id: Option<i64>,
    pub origin_attempt_id: Option<i64>,
    pub follow_ups: Vec<(i64, String)>,
    pub resolution_reason: Option<String>,
    pub resolved_by: Option<String>,
    pub lifecycle_events: Vec<LifecycleEvent>,
    pub dependency_history: Vec<Event>,
    pub revisions: Vec<Revision>,
    pub attempts: Vec<Attempt>,
    pub attempts_used: i64,
    /// Owner effort on the task, over all its attempts and before the first one.
    pub owner: interventions::OwnerEffort,
    /// Whether a remediator turn was recorded on any attempt of this task.
    pub remediated: bool,
    /// Attempts before this count belong to earlier runs; Run and Retry restart the limits.
    pub counted_from: i64,
    /// When the task completed, failed-skipped, was cancelled or superseded; None while open.
    pub closed_at_ms: Option<i64>,
    /// Ops' latest brief of the discussion.
    pub brief: Option<brief::Brief>,
    pub(crate) ops_summaries: Vec<ops::Summary>,
    /// The cause ops tagged on each failed check, blocker, remediation turn, failed attempt
    /// and escalation of this task.
    pub causes: Vec<cause::Tagged>,
}
#[derive(Clone, Debug, Serialize)]
pub struct LifecycleEvent {
    pub action: String,
    pub outcome: Option<String>,
    pub actor: String,
    pub reason: String,
    pub occurred_at_ms: i64,
}
impl Task {
    /// A historical outcome is more specific than the state machine's action status.
    pub(crate) fn history_outcome(&self) -> Option<&'static str> {
        match self.lifecycle.as_str() {
            "succeeded_override" => Some("Marked done"),
            "succeeded" if self.definition().definition.kind == Kind::Human => {
                Some("Owner completed")
            }
            "succeeded"
                if self
                    .attempts
                    .last()
                    .is_some_and(|attempt| attempt.state == "succeeded") =>
            {
                Some("Verified AI success")
            }
            "succeeded" => Some("Completed"),
            "cancelled" => Some("Cancelled"),
            "superseded" => Some("Superseded"),
            "failed_skipped" => Some("Failed and skipped"),
            _ => None,
        }
    }

    /// The attempts that count toward this run's limits: those since the latest Run or Retry.
    pub fn counted_attempts(&self) -> &[Attempt] {
        let start = usize::try_from(self.counted_from).unwrap_or(0);
        &self.attempts[start.min(self.attempts.len())..]
    }
    pub fn definition(&self) -> &Revision {
        self.ready_revision()
            .or_else(|| self.pending_revision())
            .unwrap_or_else(|| {
                self.revisions
                    .last()
                    .expect("commands create task and revision atomically")
            })
    }

    pub(crate) fn ready_revision(&self) -> Option<&Revision> {
        self.revisions.iter().rev().find(|r| r.lifecycle == "ready")
    }

    /// The open attempt that continuation ends in order to adopt a newer revision.
    pub(crate) fn attempt_to_replace(&self) -> Option<&Attempt> {
        self.attempts.last().filter(|attempt| {
            matches!(self.status.as_str(), "paused" | "waiting")
                && attempt.revision != self.definition().number
        })
    }

    /// An open attempt masks the approval state that would take effect when it ends.
    pub(crate) fn revision_adoption_blocker(&self) -> Option<String> {
        self.attempt_to_replace()?;
        self.pending_revision()
            .map(|draft| format!("Revision {} needs approval", draft.number))
    }

    pub(crate) fn pending_revision(&self) -> Option<&Revision> {
        self.pending_revisions().next()
    }

    /// Drafts newer than the effective ready revision, most recent first.
    pub(crate) fn pending_revisions(&self) -> impl Iterator<Item = &Revision> {
        let ready = self.ready_revision().map_or(0, |revision| revision.number);
        self.revisions
            .iter()
            .rev()
            .filter(move |r| r.lifecycle == "draft" && r.number > ready)
    }
}
pub struct Snapshot {
    pub(crate) session: Option<session::ExecutionSession>,
    pub(crate) workflow_config: workflow::Config,
    pub queue: Vec<Task>,
    pub history: Vec<Task>,
    /// Newest first.
    pub events: Vec<queries::Event>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct VersionedTask {
    pub id: i64,
    pub version: i64,
}

/// How a command names a registered project.
#[derive(Clone, Copy, Debug)]
pub enum Selector<'a> {
    Id(i64),
    /// The project registered at exactly this absolute folder.
    Folder(&'a Path),
    /// The deepest registered project whose folder contains this directory.
    Containing(&'a Path),
}

pub struct Service {
    db: Database,
    observed_data_version: i64,
    live_output: queries::LiveOutput,
    actor: Actor,
    /// Why the one-time incremental-vacuum conversion failed in this process; it is not retried.
    vacuum_failure: Option<String>,
    /// Unsafe evidence paths housekeeping has already reported in this process.
    reported_evidence: std::collections::BTreeSet<String>,
    pub project_id: i64,
    pub project_name: String,
}
#[derive(Clone, Debug)]
pub struct Actor {
    pub kind: ActorKind,
    pub name: String,
}
#[derive(Clone, Copy, Debug)]
pub enum ActorKind {
    Human,
    Ai,
}
impl ActorKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Ai => "ai",
        }
    }
}
impl Default for Actor {
    fn default() -> Self {
        Self {
            kind: ActorKind::Human,
            name: "owner".into(),
        }
    }
}
impl Service {
    pub(crate) fn setup_workspace(&self) -> Result<std::path::PathBuf> {
        self.db
            .state_file(&format!("setup-workspaces/{}", self.project_id))
    }
}

impl Service {
    /// Read commands select a registered root without registering another project.
    pub fn find(db: Database, root: &Path) -> Result<Option<Self>> {
        retention::initialize_capacity_admission(&db)?;
        execution::backfill_output_usage(db.connection())?;
        let root = root.canonicalize()?;
        let project: Option<(i64, String)> = db
            .connection()
            .query_row(
                "SELECT id, name FROM projects WHERE root_path = ?1",
                [root.as_os_str().as_encoded_bytes()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        project
            .map(|(id, name)| Self::registered(db, id, name))
            .transpose()
    }

    /// Opens one registered project by ID, exact folder, or the folder containing a directory,
    /// without registering anything. The folder itself may be missing: reads and drafts only
    /// touch the database.
    pub fn select(db: Database, selector: Selector<'_>) -> Result<Option<Self>> {
        let registrations = Self::project_registrations(&db)?;
        let found = match selector {
            Selector::Id(id) => registrations.into_iter().find(|(known, ..)| *known == id),
            Selector::Folder(folder) => {
                let canonical = folder.canonicalize().ok();
                registrations
                    .into_iter()
                    .find(|(_, _, root)| root == folder || canonical.as_ref() == Some(root))
            }
            Selector::Containing(directory) => {
                let canonical = directory.canonicalize().ok();
                registrations
                    .into_iter()
                    .filter(|(_, _, root)| {
                        directory.starts_with(root)
                            || canonical.as_ref().is_some_and(|dir| dir.starts_with(root))
                    })
                    .max_by_key(|(_, _, root)| root.components().count())
            }
        };
        let Some((id, name, _)) = found else {
            return Ok(None);
        };
        retention::initialize_capacity_admission(&db)?;
        execution::backfill_output_usage(db.connection())?;
        Self::registered(db, id, name).map(Some)
    }

    pub(crate) fn registered(db: Database, project_id: i64, project_name: String) -> Result<Self> {
        let service = Self::for_inspection(db, project_id, project_name);
        service.reconcile_artifact_reservations()?;
        Ok(service)
    }

    pub(crate) fn for_inspection(db: Database, project_id: i64, project_name: String) -> Self {
        Self {
            db,
            project_id,
            project_name,
            observed_data_version: 0,
            live_output: Default::default(),
            actor: Actor::default(),
            vacuum_failure: None,
            reported_evidence: Default::default(),
        }
    }
    pub(crate) fn actor(&self) -> &Actor {
        &self.actor
    }
    pub fn set_actor(&mut self, actor: Actor) -> Result<()> {
        require(!actor.name.trim().is_empty(), "Actor name is required")?;
        self.actor = actor;
        Ok(())
    }
    /// The canonical working directory selects the project, never the instance data root.
    pub fn open(db: Database, root: &Path, name: Option<&str>) -> Result<Self> {
        Self::open_for_registration(db, root, name, true)
    }

    pub(crate) fn open_for_registration(
        mut db: Database,
        root: &Path,
        name: Option<&str>,
        discover_check: bool,
    ) -> Result<Self> {
        retention::initialize_capacity_admission(&db)?;
        execution::backfill_output_usage(db.connection())?;
        let root = root.canonicalize()?;
        require(root.is_dir(), "Project root must be a directory")?;
        let bytes = root.as_os_str().as_encoded_bytes();
        let tx = db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, name FROM projects WHERE root_path = ?1",
                [bytes],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (project_id, project_name) = if let Some(project) = existing {
            require(
                name.is_none_or(|n| n == project.1),
                "Project already has a different name",
            )?;
            project
        } else {
            let project = register(&tx, &root, name)?;
            if discover_check {
                configuration::discover_checks(&tx, project.0, &root, "check", None)?;
            }
            project
        };
        tx.commit()?;
        let service = Self {
            db,
            observed_data_version: 0,
            live_output: Default::default(),
            actor: Actor::default(),
            vacuum_failure: None,
            reported_evidence: Default::default(),
            project_id,
            project_name,
        };
        service.reconcile_artifact_reservations()?;
        Ok(service)
    }
    /// The four execution-role models a task defined now starts with: this project's
    /// override, else its selected profile, else the user defaults.
    pub fn defaults(&self) -> Result<[Option<ModelConfig>; 4]> {
        let effective = self.effective_models()?;
        Ok(std::array::from_fn(|index| {
            effective
                .iter()
                .find(|row| row.role == ROLES[index])
                .and_then(|row| row.model.clone())
        }))
    }
    /// The definition as a run sees it: review, validation and remediation use the project's
    /// current defaults, because a task owns only its executor model.
    pub fn inheriting_oversight(&self, definition: &Definition) -> Result<Definition> {
        let mut inherited = definition.clone();
        let defaults = self.defaults()?;
        for (model, default) in inherited.models.iter_mut().zip(defaults).skip(1) {
            *model = default;
        }
        Ok(inherited)
    }
    pub fn externally_changed(&self) -> Result<bool> {
        Ok(self.data_version()? != self.observed_data_version)
    }

    pub(crate) fn data_version(&self) -> Result<i64> {
        Ok(self
            .db
            .connection()
            .query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }
}

/// Adds the folder `root` (canonical) as a project that starts with the user defaults; the
/// caller owns the transaction. Returns the new project's id and name.
fn register(tx: &Connection, root: &Path, name: Option<&str>) -> Result<(i64, String)> {
    let default_name = root
        .file_name()
        .unwrap_or(root.as_os_str())
        .to_string_lossy();
    let name = name.unwrap_or(&default_name).trim();
    require(!name.is_empty(), "Project name is required")?;
    let taken: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE name = ?1)",
        [name],
        |r| r.get(0),
    )?;
    require(
        !taken,
        "Project name already exists; use --project-name with a unique name",
    )?;
    let user = user_defaults::read_user_defaults(tx)?;
    tx.execute(
        "INSERT INTO projects(name, root_path, created_at_ms, check_before_task, agent_network, initial_planner_approval, profile_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, (SELECT default_profile_id FROM user_defaults WHERE id = 1))",
        params![
            name,
            root.as_os_str().as_encoded_bytes(),
            now_ms(),
            user.check_before_task,
            user.agent_network,
            user.planner_approval.name()
        ],
    )?;
    let id = tx.last_insert_rowid();
    lenses::write_defaults(
        tx,
        id,
        &lenses::builtin::NEW_PROJECT_DEFAULTS.map(String::from),
    )?;
    // Only the mode is inherited; the remote and branch are this project's own.
    let (remote, base_branch) = crate::runner::setup::delivery_target(root);
    tx.execute(
        "INSERT INTO project_delivery(project_id,row_version,mode,remote,base_branch) VALUES (?1,0,?2,?3,?4)",
        params![id, user.delivery_mode, remote, base_branch],
    )?;
    Ok((id, name.to_owned()))
}

pub(crate) fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::Conflict(message.into()))
    }
}
/// A failed `nix` call as the I/O error it is.
pub(super) fn io(error: nix::errno::Errno) -> Error {
    Error::Io(std::io::Error::from_raw_os_error(error as i32))
}
#[cfg(test)]
thread_local! {
    static TEST_CLOCK: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}
/// Pins the clock of the calling test thread to `ms`, or releases it.
#[cfg(test)]
pub(crate) fn set_test_clock(ms: Option<i64>) {
    TEST_CLOCK.with(|clock| clock.set(ms));
}
pub(crate) fn now_ms() -> i64 {
    #[cfg(test)]
    if let Some(ms) = TEST_CLOCK.with(std::cell::Cell::get) {
        return ms;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock predates epoch")
        .as_millis()
        .try_into()
        .expect("timestamp fits i64")
}
fn event(
    tx: &Transaction<'_>,
    project: i64,
    task: i64,
    now: i64,
    kind: &str,
    message: &str,
) -> Result<()> {
    tx.execute("INSERT INTO events(project_id, task_id, occurred_at_ms, kind, level, message) VALUES (?1, ?2, ?3, ?4, 'info', ?5)", params![project, task, now, kind, message])?;
    Ok(())
}
fn bump(tx: &Transaction<'_>, target: VersionedTask, now: i64) -> Result<()> {
    require(tx.execute("UPDATE tasks SET row_version = row_version + 1, updated_at_ms = max(updated_at_ms, ?3) WHERE id = ?1 AND row_version = ?2", params![target.id, target.version, now])? == 1,
        "Task changed elsewhere; cancel and reopen this form")
}
