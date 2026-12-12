//! The supervisor. `queue` owns a run's session and picks what may start; `attempt` runs and
//! settles one attempt; `cycle` drives its workflow phases; `turn` runs AI turns and `judge`
//! the remediator; `checks` runs project checks; `worker_io` streams a worker into the
//! attempt; `backoff` bounds automatic retries and waits; `session` continues a detached
//! supervisor; `log` keeps its runner log; `ops` is the small model's summaries, first look
//! at routine cases and plain owner requests; `brief` its summary of a task's discussion.
pub(crate) mod agent;
mod attempt;
mod backoff;
pub(crate) mod brief;
pub(crate) mod callback;
mod check_output;
mod check_timeout;
mod checks;
mod context;
pub mod control;
mod cycle;
pub(crate) mod delivery;
mod dependency;
mod diagnosis;
pub(crate) mod escalation;
pub(crate) mod evidence;
mod judge;
mod knowledge;
mod lens;
mod log;
mod maintenance;
pub(crate) mod observer;
mod observer_diagnosis;
pub(crate) mod ops;
mod output;
pub(crate) mod process;
pub(crate) mod provider;
pub(crate) mod queue;
pub(crate) mod queue_review;
mod recovery;
pub(crate) mod registration;
pub mod remediation;
pub(crate) mod report;
mod reset;
mod resource_breach;
pub(crate) mod reversal;
pub(crate) mod sandbox;
mod session;
pub mod setup;
mod turn;
mod worker_io;
pub(crate) mod workspace;

pub use backoff::{wait_for_limit_reset, wait_for_limit_reset_on};
pub(crate) use log::rotate_log;
pub use queue::{holds_own_work, run};
pub(crate) use session::{
    TerminalLaunch, TerminalStartup, background_from_terminal, terminal_queue_start,
};
pub use session::{background, background_run, continue_after_intervention, supervisor_alive};
pub(crate) use turn::provider_invocation;

use crate::{
    application::{
        Service, execution::Run, resource_limits::PauseCause, retention::LaunchStoragePause,
    },
    resource::{Limit, PauseLimit, StorageRefusal},
    storage::{Error, Result},
};
use context::Context;
use std::{os::unix::fs::PermissionsExt, path::PathBuf};
use workspace::Workspace;

#[derive(Default)]
pub struct Options {
    pub notify: bool,
    pub(crate) terminal_startup: bool,
    pub continue_session: bool,
    pub observed_launch: Option<crate::application::session::ObservedLaunch>,
    pub storage_resume: Option<StorageResume>,
    /// This run finishes a Restart, already recorded as the owner's one action.
    pub restarted: bool,
    pub(crate) fixture_active_clock: bool,
    /// A fixture holds runners back before they answer their launcher, so no startup wait
    /// ends by time: a launcher waits for the answer however long that takes, and a failed
    /// startup check is not tried again by itself.
    pub(crate) fixture_startup_clock: bool,
}

/// Set for the Development instance by a test that holds a runner's startup.
pub(crate) const FIXTURE_STARTUP_CLOCK: &str = "KTASK_TEST_STARTUP_CLOCK";

impl Options {
    /// Whether `instance` runs on a fixture's startup clock. Only the Development instance
    /// honours the hook.
    pub(crate) fn fixture_startup_clock(instance: crate::instance::Instance) -> bool {
        instance == crate::instance::Instance::Development
            && std::env::var(FIXTURE_STARTUP_CLOCK).as_deref() == Ok("1")
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct StorageResume {
    pub pause: LaunchStoragePause,
    pub value: Option<u64>,
}

enum Outcome {
    Passed(String),
    Failed(&'static str, String),
    /// The remediator or a configured limit settled the failure.
    FinalFailure(&'static str, String),
    /// The remediator settled the work of this attempt: accepted, fixed, or back to the worker.
    Remediated(agent::Judgment),
    /// The supervisor settled the blocker and explicitly recorded who may act next.
    ObserverStop {
        stop: Box<Outcome>,
        handoff: crate::application::execution::ObserverHandoff,
        blocker: String,
    },
    Changes {
        report: String,
        repair_summary: Option<String>,
    },
    VerificationFailed {
        check: String,
        report: String,
    },
    /// The worker reports that what it was asked to fix is not caused by this task.
    NotCaused(String),
    CheckTimedOut,
    /// A read-only judgment on a check timeout or a storage-limit breach.
    Diagnosis(diagnosis::Judgment),
    /// The judgment could not run: what was being diagnosed, why, and the failure message.
    DiagnosisUnavailable(&'static str, &'static str, String),
    Paused,
    DeliveryPreparationFailure(String),
    DeliveryFailure(String),
    DeliveryBlocked(String),
    /// The shared storage budget refused work: the attempt pauses on it.
    StorageBlocked(Box<StorageRefusal>),
    /// The worker cannot decide something: the remediator reads it before the owner does.
    WorkerQuestion(String),
    /// Only the owner can decide: the task returns to draft with this question.
    Question(Box<crate::application::escalation::Escalation>),
    /// The worker declared a prerequisite: the remediator settles it before the next turn.
    Dependency,
    /// The task's brief changed under a review or validation turn: the workflow picks the
    /// turn to give again.
    Rebriefed,
    /// Provider rate or usage limit, with its own reset time when it names one.
    RateLimit(Option<i64>),
    /// The remediator changed the plan (task revised or work inserted);
    /// this attempt ends without spending budget, the plan is applied, and the loop goes on.
    Replanned(agent::Judgment),
}

/// Records the limit a pausing attempt waits on, `(limit, value, measured)`. The source
/// tree is kept where changed source could change the outcome: the cumulative output budget
/// is spent whatever the source holds.
fn record_pause(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    (limit, value, measured): (Limit, u64, u64),
    deterministic: bool,
) -> Result<()> {
    let tree = if limit.is_output() {
        None
    } else {
        Some(ctx.workspace.fingerprint(&ctx.scratch_root())?)
    };
    service.record_resource_pause(
        run.attempt,
        &PauseCause {
            limit: PauseLimit::Resource(limit),
            value,
            measured: Some(measured),
            deterministic,
            source_tree: tree.as_deref(),
            claim: 0,
        },
    )
}

/// The reason of a resource-limit pause: capacity, not the work, stopped the attempt.
fn resource_limit(error: &Error) -> Option<&str> {
    match error {
        Error::Conflict(reason) if reason.starts_with("Resource limit:") => Some(reason),
        Error::Breach(breach) => Some(&breach.reason),
        Error::Capacity(refusal) => Some(&refusal.reason),
        _ => None,
    }
}

pub(crate) fn executable(name: &str) -> Result<PathBuf> {
    let path = std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
    )
    .map(|p| p.join(name))
    .find(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
    .ok_or_else(|| Error::Conflict(format!("{name} executable not found on PATH")))?;
    path.canonicalize().map_err(Into::into)
}
