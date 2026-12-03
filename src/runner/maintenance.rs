//! Project-owned cache maintenance at the fresh-task boundary.
use super::{
    Context, Outcome,
    process::{Received, Worker},
    workspace::git,
};
use crate::{
    application::{Service, execution::Run},
    storage::{Error, Result},
};
use std::time::Duration;

pub(super) fn run(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    fresh: bool,
) -> Result<Option<Outcome>> {
    // The workspace lease excludes the previous guardian even after a lost runner.
    // Check its worktree without running the command again.
    if let Some(command) = service.pending_cache_maintenance(run)? {
        return verify_worktree(service, run, ctx, &command);
    }
    if !fresh {
        return Ok(None);
    }
    let saved = service.cache_maintenance()?;
    let Some(command) = saved.command else {
        return Ok(None);
    };
    if ctx.interrupted(service, run)? {
        return Ok(Some(Outcome::Paused));
    }
    let limit_ms = ctx
        .remaining_task_ms(run)
        .map_or(saved.timeout_ms, |remaining| {
            remaining.min(saved.timeout_ms)
        });
    if limit_ms <= 0 {
        return Ok(None);
    }
    let message = format!(
        "Build cache maintenance started for {:?} ({:?}), limit {limit_ms} ms: {command}",
        saved.project, ctx.workspace.root,
    );
    service.record_cache_maintenance(
        run,
        "cache_maintenance.started",
        "info",
        &message,
        Some(&command),
    )?;
    note!("{message}");

    let advisory = match run_command(service, run, ctx, &command, limit_ms as u64) {
        Ok(CommandEnd::Finished) => None,
        Ok(CommandEnd::TimedOut) => Some((
            "cache_maintenance.timed_out",
            format!("Build cache maintenance timed out after {limit_ms} ms: {command}"),
        )),
        Err(error) => Some((
            "cache_maintenance.failed",
            format!("Build cache maintenance failed: {command}. {error}"),
        )),
    };
    if let Some((kind, message)) = advisory {
        note!("{message}");
        service.record_cache_maintenance(run, kind, "warning", &message, None)?;
    }
    verify_worktree(service, run, ctx, &command)
}

fn verify_worktree(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    command: &str,
) -> Result<Option<Outcome>> {
    let reason = match git(
        &ctx.workspace.root,
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    ) {
        Ok(paths) if paths.is_empty() => {
            service.record_cache_maintenance(
                run,
                "cache_maintenance.checked",
                "info",
                "Build cache maintenance worktree verified clean",
                None,
            )?;
            return Ok(ctx.interrupted(service, run)?.then_some(Outcome::Paused));
        }
        Ok(paths) => format!(
            "Build cache maintenance changed the worktree: {command}\nChanged paths:\n{paths}\nPreserve or remove the changes, then resume."
        ),
        Err(error) => format!(
            "Could not verify the worktree after build cache maintenance: {command}\n{error}"
        ),
    };
    note!("{reason}");
    Ok(Some(Outcome::DeliveryBlocked(reason)))
}

enum CommandEnd {
    Finished,
    TimedOut,
}

fn run_command(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    command: &str,
    limit_ms: u64,
) -> Result<CommandEnd> {
    let mut spec = ctx.invocation(
        "/bin/sh".into(),
        vec!["-c".into(), command.into()],
        ctx.workspace.root.clone(),
    );
    spec.scratch_limits = Some(service.scratch_limits(run.attempt)?);
    spec.time_limit_ms = Some(limit_ms);
    // Same worker lease and lifeline as project checks. Pause, stop, and a lost runner
    // all reap descendants before a task or another runner can use the workspace.
    let mut worker = Worker::spawn(&ctx.paths.executable, &spec)?;
    let mut output = Vec::new();
    let mut interrupted = false;
    const OUTPUT_LIMIT: usize = 4096;
    loop {
        if !interrupted && ctx.interrupted(service, run)? {
            // Drain the terminal message so a timeout that raced with Pause is recorded.
            worker.stop();
            interrupted = true;
        }
        match worker.receive(Duration::from_millis(25))? {
            Received::Output { bytes, .. } => {
                let take = bytes.len().min(OUTPUT_LIMIT - output.len());
                output.extend_from_slice(&bytes[..take]);
            }
            Received::Note(message) => note!("Build cache maintenance: {message}"),
            Received::Idle => {}
            Received::Exited(_) if worker.timed_out() => {
                return Ok(CommandEnd::TimedOut);
            }
            Received::Exited(code) if code == 0 || interrupted => return Ok(CommandEnd::Finished),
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
