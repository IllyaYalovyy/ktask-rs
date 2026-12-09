//! The factory report: one read-only planner turn over the stats of every project, run by the
//! instance observer beside any runner (or by `ktask report run`), so writing a report never
//! holds up a task. A failed report is recorded and tried again at the next threshold; one
//! that `stop` cut short records nothing and stays due.
use super::{
    agent::{self, ReadOnlyTurn, readonly_proposal_observed},
    process,
    provider::Provider,
};
use crate::{
    application::{
        factory::{self, Proposal, Settled},
        now_ms,
    },
    instance::Paths,
    scratch::Scratch,
    storage::{Database, Error, Result},
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// What a call to [`run_due`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// No report was due, or another process holds it.
    Idle,
    /// A report was written.
    Written(i64),
    /// The report could not be written; the failure is recorded.
    Failed(String),
    /// Told to stop before the report was written; it stays due.
    Stopped,
}

/// Writes the report that is due, if one is.
pub(crate) fn run_due(paths: &Paths, stop: &AtomicBool) -> Result<Outcome> {
    let Some(mut db) = Database::open_existing(paths)? else {
        return Ok(Outcome::Idle);
    };
    if factory::due(db.connection())?.is_none() {
        return Ok(Outcome::Idle);
    }
    let directory = paths.state.join("runners");
    std::fs::create_dir_all(&directory)?;
    let _lease = match process::lock(&directory.join("factory-report.lock")) {
        Ok(lease) => lease,
        Err(Error::Conflict(reason)) if reason == process::WORKSPACE_BUSY => {
            return Ok(Outcome::Idle);
        }
        Err(error) => return Err(error),
    };
    // Whoever held the lease may have written it.
    let Some(due) = factory::due(db.connection())? else {
        return Ok(Outcome::Idle);
    };
    let go_on = || Ok::<_, Error>(!stop.load(Ordering::Relaxed));
    let started = now_ms();
    let failed = |db: &Database, error: &str| -> Result<Outcome> {
        factory::fail(db.connection(), due, error)?;
        Ok(Outcome::Failed(error.to_owned()))
    };
    let Some(model) = factory::planner_model(db.connection())? else {
        return failed(&db, "No planning model is configured");
    };
    if let Err(error) = Provider::of(&model).and_then(|provider| provider.executable()) {
        return failed(&db, &error.to_string());
    }
    let prepared = match factory::prepare(db.connection(), due) {
        Ok(prepared) => prepared,
        Err(error) => return failed(&db, &error.to_string()),
    };
    let prompt = format!(
        "{}\nMetrics (lower is better for each): {}.\nRecords:\n{}\n",
        factory::TEMPLATE,
        factory::Metric::catalogue(),
        prepared.data()
    );
    // The turn needs no project: it reads only the records in its prompt.
    let scratch = Scratch::new(&paths.cache.join("workers"))?;
    let mut usage = None;
    let answer = readonly_proposal_observed(
        ReadOnlyTurn {
            name: "factory report",
            model: &model,
            schema: factory::schema(agent::follow_up_schema()),
            prompt,
            timeout: TIMEOUT,
        },
        paths,
        scratch.path(),
        |_| Ok(()),
        go_on,
        &mut usage,
    );
    let stopped = !go_on()?;
    let recorded = factory::record_call(
        db.connection(),
        &model,
        started,
        answer.as_ref().err().map(ToString::to_string).as_deref(),
        stopped,
        usage,
    );
    if let Err(error) = recorded {
        note!("Factory report could not record its usage: {error}");
    }
    if stopped {
        return Ok(Outcome::Stopped);
    }
    let proposal = answer.and_then(|answer| {
        serde_json::from_str::<Proposal>(&answer)
            .map_err(|error| Error::Conflict(format!("Invalid factory report: {error}")))
    });
    let settled = proposal.and_then(|proposal| {
        factory::settle(
            db.connection_mut(),
            &prepared,
            &model.identifier(),
            proposal,
        )
    });
    match settled {
        Ok(Settled::Report(report)) => {
            note!(
                "Factory report #{} written · {} improvement task(s) filed",
                report.id,
                report.filed.len()
            );
            Ok(Outcome::Written(report.id))
        }
        Ok(Settled::Stale) => Ok(Outcome::Idle),
        Err(error) => failed(&db, &error.to_string()),
    }
}
