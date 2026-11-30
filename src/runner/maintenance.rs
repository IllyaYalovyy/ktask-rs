//! Project-owned cache maintenance at the fresh-task boundary.
use super::{
    Context,
    process::{Received, Worker},
};
use crate::{
    application::{Service, execution::Run},
    storage::{Error, Result},
};
use std::time::Duration;

/// True when a Pause or Stop interrupted maintenance and it has finished draining.
pub(super) fn run(service: &Service, run: &Run, ctx: &Context<'_>) -> bool {
    match run_command(service, run, ctx) {
        Ok(interrupted) => interrupted,
        Err(error) => {
            note!(
                "Build cache maintenance failed for {:?}: {error}",
                service.project_name
            );
            false
        }
    }
}

fn run_command(service: &Service, run: &Run, ctx: &Context<'_>) -> Result<bool> {
    let saved = service.cache_maintenance()?;
    let Some(command) = saved.command else {
        return Ok(false);
    };
    if ctx.interrupted(service, run)? {
        return Ok(true);
    }
    note!(
        "Build cache maintenance for {:?} ({:?}): {}",
        saved.project,
        ctx.workspace.root,
        command,
    );
    let mut spec = ctx.invocation(
        "/bin/sh".into(),
        vec!["-c".into(), command],
        ctx.workspace.root.clone(),
    );
    spec.scratch_limits = Some(service.scratch_limits(run.attempt)?);
    spec.time_limit_ms = ctx
        .remaining_task_ms(run)
        .map(|remaining| remaining.max(1) as u64);
    // Same worker lease and lifeline as project checks. Pause, stop, and a lost runner
    // all reap descendants before a task or another runner can use the workspace.
    let mut worker = Worker::spawn(&ctx.paths.executable, &spec)?;
    let mut output = Vec::new();
    const OUTPUT_LIMIT: usize = 4096;
    loop {
        if ctx.interrupted(service, run)? {
            worker.join()?;
            return Ok(true);
        }
        match worker.receive(Duration::from_millis(25))? {
            Received::Output { bytes, .. } => {
                let take = bytes.len().min(OUTPUT_LIMIT - output.len());
                output.extend_from_slice(&bytes[..take]);
            }
            Received::Note(message) => note!("Build cache maintenance: {message}"),
            Received::Idle => {}
            Received::Exited(_) if worker.timed_out() => {
                return Err(Error::Conflict(
                    "command reached the task's active time limit".into(),
                ));
            }
            Received::Exited(0) => return Ok(false),
            Received::Exited(code) => {
                return Err(Error::Conflict(format!(
                    "command exited {code}. Output (up to {OUTPUT_LIMIT} bytes) {:?}",
                    String::from_utf8_lossy(&output).trim(),
                )));
            }
            Received::Failed(message) => return Err(worker.failure(message)),
            Received::Disconnected => {
                return Err(Error::Conflict("Maintenance worker disconnected".into()));
            }
        }
    }
}
