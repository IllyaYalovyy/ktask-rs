use super::{
    Context, Outcome,
    backoff::{self, Notice},
    check_output,
    worker_io::{Finish, execute, producer_notice},
};
use crate::{
    application::{
        Service,
        artifacts::Publication,
        check_report::Report as CheckReport,
        execution::{Check, CheckResult, Run},
        repeat_checks::{RecordedRepeatCheck, RepeatCheck},
        require,
    },
    evidence_path::check_transcript_path,
    storage::{Error, Result},
};
use std::{
    io::{self, Write},
    ops::ControlFlow,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

/// Tells a check the commit the change under verification starts from.
const BASE_COMMIT: &str = "KTASK_BASE_COMMIT";
const CHECK_NAME: &str = "KTASK_CHECK_NAME";
const DIAGNOSTIC_TAIL_BYTES: usize = 16 * 1024;

pub(super) enum Purpose {
    Baseline,
    Verification,
}

pub(super) fn run(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    checks: &[Check],
    // The source being verified and the commit its change starts from.
    (tree, base): (&str, &str),
    purpose: Purpose,
) -> Result<Outcome> {
    let review_base = match purpose {
        Purpose::Baseline => None,
        Purpose::Verification => Some(base),
    };
    let mut evidence = String::new();
    for (index, check) in checks.iter().enumerate() {
        let observed = ctx.workspace.fingerprint(&ctx.scratch_root())?;
        if observed != tree {
            let paths = ctx.workspace.tree_difference(tree, &observed)?;
            let when = if index == 0 {
                "before the first check launched"
            } else {
                "after an earlier check, before the next check launched"
            };
            return Ok(Outcome::VerificationFailed {
                check: check.name.clone(),
                report: format!(
                    "Worktree changed {when}; check {} cannot verify a stable source state. Expected tree {tree}; observed tree {observed}; differing paths: {paths}. Make verification read-only with respect to project source.",
                    check.name
                ),
            });
        }
        let check = effective_check(service, run, check)?;
        match recorded_result(service, run, ctx, &check, (tree, base))? {
            Some(Outcome::Passed(recorded)) => {
                evidence.push_str(&recorded);
                continue;
            }
            Some(failed) => return Ok(failed),
            None => {}
        }
        if let Some(source) =
            service.reuse_check(run, &check, (tree, review_base), &ctx.paths.state)?
        {
            service.note(
                run,
                &format!(
                    "Check {}: reused passing result from attempt #{} step #{} · transcript: {}",
                    check.name,
                    source.attempt,
                    source.step,
                    source.transcript.display()
                ),
            )?;
            evidence.push_str(&format!(
                "\nSupervisor check evidence: {}",
                serde_json::json!({
                    "name": check.name, "command": check.command, "exit_code": 0, "timeout_ms": check.timeout_ms,
                    "transcript": source.transcript, "reused_from_attempt": source.attempt,
                    "reused_from_step": source.step, "current_counts": source.counts,
                    "check_report": source.check_report,
                    "previous_checkpoint_counts": service.previous_check_counts(run, check.id)?,
                })
            ));
            continue;
        }
        match launch(service, run, ctx, &check, (tree, base), None)? {
            Outcome::Passed(recorded) => evidence.push_str(&recorded),
            other => return Ok(other),
        }
    }
    evidence.push_str(&service.artifact_manifest(run.attempt, &ctx.paths.state)?);
    Ok(Outcome::Passed(evidence))
}

/// Repeat the entire ordered suite on the same source and plan, independent of the
/// passing receipts the project could reuse for ordinary single-run verification.
pub(super) fn repeat(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    checks: &[Check],
    (tree, base): (&str, &str),
) -> Result<Outcome> {
    let checks = checks
        .iter()
        .map(|check| effective_check(service, run, check))
        .collect::<Result<Vec<_>>>()?;
    let (after_step, recorded) = service.repeat_check_progress(run, &checks, (tree, base))?;
    let mut recorded = recorded.into_iter();
    let total = run.definition.check_runs;
    let mut evidence = format!(
        "\nRequired consecutive fresh full-suite runs: {total}. Verification series starts after step #{after_step}. See repeat_check_run and repeat_check_after_step in steps.jsonl."
    );
    for run_number in 1..=total {
        evidence.push_str(&format!("\nFresh full-suite run {run_number} of {total}"));
        for check in &checks {
            if ctx.interrupted(service, run)? {
                return Ok(Outcome::Paused);
            }
            let outcome = match recorded.next() {
                Some(record) => {
                    record.matches_position(check, run_number, base)?;
                    recorded_repeat(service, run, ctx, check, tree, &record)?
                }
                None => launch(
                    service,
                    run,
                    ctx,
                    check,
                    (tree, base),
                    Some(RepeatCheck {
                        after_step,
                        run_number,
                    }),
                )?,
            };
            match outcome {
                Outcome::Passed(report) => evidence.push_str(&report),
                other => return Ok(other),
            }
        }
    }
    evidence.push_str(&service.artifact_manifest(run.attempt, &ctx.paths.state)?);
    Ok(Outcome::Passed(evidence))
}

fn unstable_repeat_tree(
    ctx: &Context<'_>,
    check: &Check,
    tree: &str,
    observed: &str,
) -> Result<Outcome> {
    let paths = ctx.workspace.tree_difference(tree, observed)?;
    Ok(Outcome::VerificationFailed {
        check: check.name.clone(),
        report: format!(
            "Worktree changed during repeat verification with check {}. Expected tree {tree}; observed tree {observed}; differing paths: {paths}. Make verification read-only with respect to project source.",
            check.name
        ),
    })
}

fn effective_check(service: &Service, run: &Run, check: &Check) -> Result<Check> {
    let mut check = check.clone();
    if let Some(extended) = service.check_extension_for(run, check.id)? {
        check.timeout_ms = extended;
    } else if let Some((extended, source)) = service.verified_check_extension(&check)? {
        service.note(run, &format!("Check {} uses the {extended} ms timeout verified by project attempt #{source} (configured {} ms)", check.name, check.timeout_ms))?;
        check.timeout_ms = extended;
    }
    Ok(check)
}

fn launch(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    check: &Check,
    source: (&str, &str),
    repeat: Option<RepeatCheck>,
) -> Result<Outcome> {
    if service.reconsider_check_timeout(run, check, source.0)? {
        return Ok(Outcome::CheckTimedOut);
    }
    backoff::bounded(
        service,
        run,
        ctx,
        Notice {
            failed: "Check infrastructure failed",
            retained: "transcript retained",
        },
        |outcome| matches!(outcome, Outcome::Failed("environment", _)),
        |service, ctx| {
            if repeat.is_some() {
                let observed = ctx.workspace.fingerprint(&ctx.scratch_root())?;
                if observed != source.0 {
                    return unstable_repeat_tree(ctx, check, source.0, &observed);
                }
            }
            run_recorded(service, run, ctx, check, source, repeat)
        },
    )
}

fn recorded_repeat(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    check: &Check,
    tree: &str,
    record: &RecordedRepeatCheck,
) -> Result<Outcome> {
    if record.tree.as_deref() != Some(tree) {
        return Ok(Outcome::VerificationFailed {
            check: check.name.clone(),
            report: format!(
                "Check {} (step #{}) changed the worktree during repeat verification.",
                check.name, record.step
            ),
        });
    }
    let relative = check_transcript_path(run.attempt, record.step);
    let log = if let Some(path) = service
        .retained_check_transcript(run.attempt, &ctx.paths.state, &relative)?
        .filter(|path| path.is_file())
    {
        if record.pending.is_some() {
            service.settle_transcript(record.step)?;
        }
        CheckLog::Archived(path)
    } else if let Some(pending) = &record.pending {
        archive_recorded(
            service,
            run,
            ctx,
            record.step,
            Transcript {
                relative: &relative,
                name: &check.name,
                tree,
                output: pending.output,
                bytes: pending.bytes,
            },
        )?
    } else {
        CheckLog::Unarchived
    };
    report_recorded_result(
        service,
        run,
        ctx,
        check,
        (record.passed, record.report.clone()),
        &log,
        Some(&record.check_report),
    )
}

/// A check this attempt already ran on this source, whose transcript could not be archived
/// then: archive it from the retained output and use the recorded result without running the
/// check again.
fn recorded_result(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    check: &Check,
    (tree, base): (&str, &str),
) -> Result<Option<Outcome>> {
    let Some(pending) = service.pending_transcript(run, check, tree)? else {
        return Ok(None);
    };
    if pending
        .check_report
        .as_ref()
        .is_some_and(|report| !report.matches_review_base(base))
    {
        return Ok(None);
    }
    let transcript = Transcript {
        relative: &pending.relative,
        name: &check.name,
        tree,
        output: pending.output,
        bytes: pending.bytes,
    };
    let log = archive_recorded(service, run, ctx, pending.step, transcript)?;
    if matches!(log, CheckLog::Archived(_)) {
        service.note(
            run,
            &format!(
                "Check {}: transcript archived from the retained output; its recorded result stands and it is not run again",
                check.name
            ),
        )?;
    }
    report_recorded_result(
        service,
        run,
        ctx,
        check,
        (pending.passed, pending.report),
        &log,
        pending.check_report.as_ref(),
    )
    .map(Some)
}

fn report_recorded_result(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    check: &Check,
    (passed, message): (bool, String),
    log: &CheckLog,
    report: Option<&CheckReport>,
) -> Result<Outcome> {
    let outcome = if passed {
        Outcome::Passed(message)
    } else {
        Outcome::Failed("check", message)
    };
    report_with_log(service, run, ctx, check, outcome, log, report)
}

enum CheckLog {
    Archived(PathBuf),
    Pending { step: i64, output: (i64, i64) },
    Unarchived,
}

impl CheckLog {
    fn description(&self) -> String {
        match self {
            Self::Archived(path) => format!("Full log: {}", path.display()),
            Self::Pending {
                step,
                output: (start, end),
            } => format!(
                "Transcript publication pending for check step #{step}. Read retained output rows {start} (exclusive) through {end} in the evidence packet."
            ),
            Self::Unarchived => "Captured output remains in the attempt log.".into(),
        }
    }
}

/// Runs `check` once. A pass carries its evidence entry; a failure identifies the retained log.
fn run_recorded(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    check: &Check,
    source: (&str, &str),
    repeat: Option<RepeatCheck>,
) -> Result<Outcome> {
    let (outcome, log, report) = run_one(service, run, ctx, check, source, repeat)?;
    report_with_log(service, run, ctx, check, outcome, &log, report.as_ref())
}

fn report_with_log(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    check: &Check,
    outcome: Outcome,
    log: &CheckLog,
    report: Option<&CheckReport>,
) -> Result<Outcome> {
    Ok(match outcome {
        Outcome::Passed(_) => {
            let path = match log {
                CheckLog::Archived(path) => Some(path),
                CheckLog::Pending { .. } | CheckLog::Unarchived => None,
            };
            let mut evidence = serde_json::json!({
                "name": check.name, "command": check.command, "exit_code": 0, "timeout_ms": check.timeout_ms,
                "transcript": path, "current_counts": report.and_then(CheckReport::counts), "check_report": report,
                "previous_checkpoint_counts": service.previous_check_counts(run, check.id)?,
            });
            if let CheckLog::Pending { .. } = log {
                evidence["transcript_pending"] = log.description().into();
            }
            Outcome::Passed(format!("\nSupervisor check evidence: {evidence}"))
        }
        Outcome::Failed(category, message) => {
            let report = format!(
                "{message}\n{}{}",
                log.description(),
                service.artifact_manifest(run.attempt, &ctx.paths.state)?
            );
            if category == "check" {
                Outcome::VerificationFailed {
                    check: check.name.clone(),
                    report,
                }
            } else {
                Outcome::Failed(category, report)
            }
        }
        other => other,
    })
}

fn archive_recorded(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    step: i64,
    transcript: Transcript<'_>,
) -> Result<CheckLog> {
    let output = transcript.output;
    // An older pending row will be sized by the bounded recovery sweep.
    if transcript.bytes.is_none() {
        return Ok(CheckLog::Pending { step, output });
    }
    handle_recorded_archive(service, run, step, output, |service| {
        archive_transcript(service, run, ctx, transcript)
    })
}

fn handle_recorded_archive(
    service: &mut Service,
    run: &Run,
    step: i64,
    output: (i64, i64),
    archive: impl FnOnce(&mut Service) -> Result<PathBuf>,
) -> Result<CheckLog> {
    match archive(service) {
        Ok(path) => {
            service.settle_transcript(step)?;
            Ok(CheckLog::Archived(path))
        }
        Err(error) => {
            let reason = match &error {
                Error::Breach(breach) => format!("{}: {}", breach.limit, breach.reason),
                Error::Capacity(refusal) => refusal.reason.clone(),
                Error::Io(error) if error.kind() == io::ErrorKind::StorageFull => error.to_string(),
                _ => return Err(error),
            };
            service.transcript_deferred(step, &reason)?;
            let log = CheckLog::Pending { step, output };
            service.note(run, &format!("{} {reason}", log.description()))?;
            Ok(log)
        }
    }
}

fn run_one(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    check: &Check,
    (tree, base): (&str, &str),
    repeat: Option<RepeatCheck>,
) -> Result<(Outcome, CheckLog, Option<CheckReport>)> {
    let step = service.start_check_at(run, check, repeat)?;
    let cwd = ctx.workspace.root.join(&check.directory).canonicalize()?;
    require(
        cwd.starts_with(&ctx.workspace.root),
        "Check directory escapes project",
    )?;
    if let ControlFlow::Break(outcome) = producer_notice(
        service,
        run,
        ctx,
        &format!(
            "Check {}: {} (timeout {} ms)",
            check.name, check.command, check.timeout_ms
        ),
    )? {
        return Ok((outcome, CheckLog::Unarchived, None));
    }
    let mut invocation = ctx.invocation(
        PathBuf::from("/bin/sh"),
        vec!["-c".into(), check.command.clone()],
        cwd,
    );
    // A check that compares against what the change started from, such as approved screens,
    // needs it also once the work is committed.
    invocation.env.push((BASE_COMMIT.into(), base.to_owned()));
    invocation.env.push((CHECK_NAME.into(), check.name.clone()));
    let cursor = service.output_cursor(run)?;
    let finish = execute(
        service,
        run,
        &step,
        ctx,
        &invocation,
        Some(check.timeout_ms),
        None,
    );
    let relative = check_transcript_path(run.attempt, step.id);
    if matches!(finish, Ok(Finish::Stopped(Outcome::CheckTimedOut))) {
        let end = service.output_cursor(run)?;
        let report = format!(
            "Check {} timed out after {} ms.\nCommand: {}\nTranscript publication pending. See output captured for check step #{}.",
            check.name, check.timeout_ms, check.command, step.id,
        );
        service.record_check_timeout(run, &step, tree, &report, (cursor, end))?;
        return Ok((Outcome::CheckTimedOut, CheckLog::Unarchived, None));
    }
    let transcript_tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
    let output = (cursor, service.output_cursor(run)?);
    let transcript_of = |bytes| Transcript {
        relative: &relative,
        name: &check.name,
        tree: &transcript_tree,
        output,
        bytes,
    };
    let (outcome, exit, check_report, bytes) = match finish {
        Ok(Finish::Exited(code)) => {
            let captured = service.check_output(run, output)?;
            let mut check_report = CheckReport::parse(
                &check.name,
                check.report_required,
                &captured.stdout,
                &captured.stderr,
            );
            check_report.bind_review_base(base);
            let outcome = judge_output(&check.name, code, &check_report, || {
                service.output_tail(run, output, DIAGNOSTIC_TAIL_BYTES)
            })?;
            (
                outcome,
                Some(code),
                Some(check_report),
                Some(captured.bytes),
            )
        }
        // A check that could not be launched is a recorded failure without an exit status.
        Ok(Finish::Stopped(failed @ Outcome::Failed(..))) => (failed, None, None, None),
        other => {
            let log = match publish_transcript(
                service,
                ctx.paths,
                (run.attempt, &run.token),
                transcript_of(None),
                false,
                None,
            ) {
                Ok(path) => CheckLog::Archived(path),
                Err(error) => {
                    note!(
                        "Check {} stopped; transcript could not be archived ({error})",
                        check.name
                    );
                    CheckLog::Unarchived
                }
            };
            return match other? {
                Finish::Stopped(outcome) => Ok((outcome, log, None)),
                Finish::Exited(_) => unreachable!("handled above"),
            };
        }
    };
    let (passed, report) = match &outcome {
        Outcome::Passed(report) => (true, report),
        Outcome::Failed(_, report) => (false, report),
        _ => unreachable!("a finished check passes or fails"),
    };
    service.finish_check_with_output(
        &step,
        CheckResult {
            passed,
            report,
            exit,
            counts: None,
            check_report: check_report.as_ref(),
        },
        (&relative, &transcript_tree),
        (output, bytes),
        transcript_tree == tree,
    )?;
    let log = if exit.is_some() {
        archive_recorded(service, run, ctx, step.id, transcript_of(bytes))?
    } else {
        match archive_transcript(service, run, ctx, transcript_of(bytes)) {
            Ok(path) => CheckLog::Archived(path),
            Err(Error::Capacity(_)) => CheckLog::Unarchived,
            Err(error) => return Err(error),
        }
    };
    if let Some(counts) = check_report.as_ref().and_then(CheckReport::counts) {
        service.note(
            run,
            &format!(
                "Check {}: {} passed, {} failed, {} ignored",
                check.name, counts.passed, counts.failed, counts.ignored
            ),
        )?;
    }
    if repeat.is_some() && transcript_tree != tree && matches!(outcome, Outcome::Passed(_)) {
        return Ok((
            unstable_repeat_tree(ctx, check, tree, &transcript_tree)?,
            log,
            check_report,
        ));
    }
    Ok((outcome, log, check_report))
}

/// Exit status and the project report are independent requirements for a pass.
fn judge_output(
    name: &str,
    code: i32,
    report: &CheckReport,
    output_tail: impl FnOnce() -> Result<String>,
) -> Result<Outcome> {
    let counts = report.counts();
    let tally = counts.map_or(String::new(), |c| {
        format!(
            " · {} passed, {} failed, {} ignored",
            c.passed, c.failed, c.ignored
        )
    });
    let headline = if code != 0 {
        format!("Check {name} failed (exit {code}){tally}")
    } else if let Some(error) = report.errors.first() {
        format!("Check {name}: {error}")
    } else if report.blocks() {
        if counts.is_some_and(|counts| counts.failed > 0) {
            format!("Check {name} exited 0 but its tests failed{tally}")
        } else {
            format!("Check {name} reported unsuccessful suites")
        }
    } else {
        return Ok(Outcome::Passed("Check exited 0".into()));
    };

    let mut details = report.details_after(name, &headline).collect::<Vec<_>>();
    if code != 0
        && !report
            .suites
            .iter()
            .any(|suite| !suite.diagnostics.is_empty())
    {
        details.extend(check_output::tail(&output_tail()?));
    }
    let mut message = headline;
    if !details.is_empty() {
        message.push('\n');
        message.push_str(&details.join("\n"));
    }
    Ok(Outcome::Failed("check", message))
}

pub(super) struct Transcript<'a> {
    pub relative: &'a str,
    pub name: &'a str,
    pub tree: &'a str,
    pub output: (i64, i64),
    pub bytes: Option<i64>,
}

pub(super) fn archive_transcript(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    transcript: Transcript<'_>,
) -> Result<PathBuf> {
    publish_transcript(
        service,
        ctx.paths,
        (run.attempt, &run.token),
        transcript,
        true,
        None,
    )
}

/// Recovery never runs on the launch path. Small logs share a fixed page budget.
/// A larger eligible log gets its own pass, bounded by its enforced per-file limit.
const RECOVERY_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn archive_pending(
    service: &mut Service,
    paths: &crate::instance::Paths,
    stop: &AtomicBool,
) {
    if let Err(error) = recover_logs(service, paths, stop, RECOVERY_BYTES, || {
        stop.load(Ordering::Relaxed)
    }) {
        note!("Cannot recover pending check transcripts ({error})");
    }
}

fn recover_logs(
    service: &mut Service,
    paths: &crate::instance::Paths,
    stop: &AtomicBool,
    budget: u64,
    mut interrupted: impl FnMut() -> bool,
) -> Result<()> {
    let mut cursor = service.transcript_recovery_cursor()?;
    let mut logs = service.deferred_check_logs(cursor)?;
    if logs.is_empty() && cursor != 0 {
        logs = service.deferred_check_logs(0)?;
    }
    let mut spent = 0;
    for log in logs {
        if spent >= budget || interrupted() {
            break;
        }
        let mut bytes = log.bytes;
        if bytes.is_none() {
            let Some(page) =
                service.size_legacy_transcript(&log, budget - spent, &mut interrupted)?
            else {
                break;
            };
            spent += page.spent;
            bytes = page.bytes;
        }
        if interrupted() {
            break;
        }
        if let Some(size) = bytes {
            let size = size as u64;
            if size <= service.transcript_file_limit(log.attempt)? {
                if spent > 0 && size > budget - spent {
                    break;
                }
                let result = publish_transcript(
                    service,
                    paths,
                    (log.attempt, &log.token),
                    Transcript {
                        relative: &log.relative,
                        name: &log.name,
                        tree: &log.tree,
                        output: log.output,
                        bytes,
                    },
                    false,
                    Some(stop),
                );
                if interrupted() {
                    break;
                }
                match result {
                    Ok(_) => service.settle_transcript(log.step)?,
                    Err(error) => note!(
                        "Check step #{} transcript still pending ({error})",
                        log.step
                    ),
                }
                spent = spent.saturating_add(size);
            }
        }
        if !service.advance_transcript_recovery(cursor, log.step)? {
            break;
        }
        cursor = log.step;
    }
    Ok(())
}

struct TranscriptWriter<'a> {
    file: &'a mut std::fs::File,
    stop: &'a AtomicBool,
}

impl Write for TranscriptWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(io::Error::other("Transcript recovery interrupted"));
        }
        self.file.write(&bytes[..bytes.len().min(64 * 1024)])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn publish_transcript(
    service: &mut Service,
    paths: &crate::instance::Paths,
    owner: (i64, &str),
    transcript: Transcript<'_>,
    reclaim: bool,
    stop: Option<&AtomicBool>,
) -> Result<PathBuf> {
    publish_transcript_with(
        service,
        paths,
        owner,
        transcript,
        reclaim,
        stop,
        |service, publication| {
            if let Some(stop) = stop {
                return service.publish_artifact_until(publication, stop);
            }
            service.publish_artifact(
                publication.attempt,
                publication.token,
                publication.name,
                publication.source,
                publication.relative,
                publication.tree,
            )
        },
    )
}

fn publish_transcript_with(
    service: &mut Service,
    paths: &crate::instance::Paths,
    (attempt, token): (i64, &str),
    transcript: Transcript<'_>,
    reclaim: bool,
    stop: Option<&AtomicBool>,
    publish_artifact: impl Fn(&Service, Publication<'_>) -> Result<()>,
) -> Result<PathBuf> {
    if let Some(path) =
        service.retained_check_transcript(attempt, &paths.state, transcript.relative)?
    {
        return Ok(path);
    }
    // Preflight with the judged byte count before writing to scratch.
    let mut extensions = 0;
    if let Some(bytes) = transcript.bytes {
        while let Err(error) =
            service.require_artifact_file_budget(attempt, transcript.name, bytes as u64)
        {
            if !extend_archive_limit(service, attempt, reclaim, &mut extensions, &error)? {
                return Err(transcript_publication_error(error));
            }
        }
    }
    let scratch = stage_transcript(paths, |output| {
        if let Some(stop) = stop {
            service.write_output_range(
                attempt,
                transcript.output,
                &mut TranscriptWriter { file: output, stop },
            )
        } else {
            service.write_output_range(attempt, transcript.output, output)
        }
    })?;
    let temporary = scratch.path().join("check-transcript");
    let published = loop {
        let publish = |service: &mut Service| {
            publish_artifact(
                service,
                Publication {
                    attempt,
                    token,
                    name: transcript.name,
                    source: &temporary,
                    relative: transcript.relative,
                    tree: transcript.tree,
                },
            )
        };
        let published = if reclaim {
            service.retry_storage(publish)
        } else {
            publish(service)
        };
        match published {
            Err(error)
                if extend_archive_limit(service, attempt, reclaim, &mut extensions, &error)? => {}
            other => break other,
        }
    };
    published.map_err(transcript_publication_error)?;
    if let Err(error) = scratch.close() {
        note!("Cannot remove check transcript scratch after publication ({error})");
    }
    Ok(paths.state.join(transcript.relative))
}

fn stage_transcript(
    paths: &crate::instance::Paths,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<crate::scratch::Scratch> {
    let stage = || -> Result<_> {
        let scratch = crate::scratch::Scratch::new(&paths.cache.join("workers"))?;
        let mut file = std::fs::File::create_new(scratch.path().join("check-transcript"))?;
        write(&mut file)?;
        file.flush()?;
        file.sync_all()?;
        Ok(scratch)
    };
    stage().map_err(|error| with_storage_full_context(error, "Check transcript scratch staging"))
}

fn extend_archive_limit(
    service: &Service,
    attempt: i64,
    reclaim: bool,
    extensions: &mut usize,
    error: &Error,
) -> Result<bool> {
    if reclaim
        && *extensions < 3
        && let Error::Breach(breach) = error
        && service.extend_steadily(attempt, breach.limit, breach.measured)?
    {
        *extensions += 1;
        return Ok(true);
    }
    Ok(false)
}

fn transcript_publication_error(error: Error) -> Error {
    if matches!(&error, Error::Io(error) if error.kind() == io::ErrorKind::StorageFull) {
        return with_storage_full_context(error, "Check transcript retained archive publication");
    }
    let reason = format!(
        "Resource limit: check transcript evidence incomplete: {error}; captured output retained. Raise the limit or free capacity, then resume"
    );
    match error {
        Error::Breach(breach) => {
            Error::Breach(Box::new(crate::resource::Breach { reason, ..*breach }))
        }
        Error::Capacity(refusal) => Error::Capacity(Box::new(crate::resource::StorageRefusal {
            reason,
            ..*refusal
        })),
        _ => Error::Conflict(reason),
    }
}

fn with_storage_full_context(error: Error, operation: &str) -> Error {
    match error {
        Error::Io(error) if error.kind() == io::ErrorKind::StorageFull => io::Error::new(
            error.kind(),
            format!("{operation} ran out of space: {error}"),
        )
        .into(),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        application::{CheckCounts, Definition, Kind, ModelConfig, VersionedTask},
        evidence_path::EvidencePath,
        instance::Paths,
        scratch::Scratch,
        storage::{Database, OutputReference},
    };
    use std::{fs, os::unix::fs::MetadataExt, path::Path};

    const TREE: &str = "abcdef0123456789abcdef0123456789abcdef01";

    struct Fixture {
        _scratch: Scratch,
        paths: Paths,
        project: PathBuf,
        service: Service,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let scratch = Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
            let base = scratch.path();
            let paths = Paths {
                config: base.join("config"),
                state: base.join("state"),
                cache: base.join("cache"),
                data: base.join("data"),
                runtime: base.join("runtime"),
                executable: std::env::current_exe()?,
            };
            let project = base.join("project");
            fs::create_dir(&project)?;
            let mut service = Service::open(Database::open_in(&paths.state)?, &project, None)?;
            service.set_check("build", "true", 1000)?;
            Ok(Self {
                _scratch: scratch,
                paths,
                project,
                service,
            })
        }

        fn begin_run(&mut self) -> Result<Run> {
            let definition = Definition {
                title: "Retain the check".into(),
                goal: "Finish the check".into(),
                kind: Kind::Ai,
                category: None,
                lenses: None,
                criteria: vec!["Retain the verdict and proof".into()],
                models: std::array::from_fn(|_| {
                    Some(ModelConfig {
                        provider: "claude".into(),
                        model: "sonnet".into(),
                        effort: None,
                    })
                }),
                attempt_limit: Some(1),
                timeout_ms: None,
                stage_timeout_ms: None,
                check_runs: 1,
            };
            let service = &mut self.service;
            let id = service.create(&[definition], None, true)?[0];
            let version = service.current_task()?.unwrap().version;
            service.begin_run(
                VersionedTask { id, version },
                &format!("check-{id}"),
                "base",
                false,
            )
        }

        fn record(
            &mut self,
            code: i32,
            chunks: &[&str],
            known_size: bool,
        ) -> Result<(Run, i64, String)> {
            let run = self.begin_run()?;
            let service = &mut self.service;
            let check = service.checks()?.remove(0);
            let step = service.start_check(&run, &check)?;
            for chunk in chunks {
                service.output(&run, "stdout", chunk)?;
            }
            let text = chunks.concat();
            let check_report = CheckReport::parse("build", false, &text, "");
            let outcome = judge_output("build", code, &check_report, || Ok(text.clone()))?;
            let (passed, report) = match &outcome {
                Outcome::Passed(report) => (true, report),
                Outcome::Failed("check", report) => (false, report),
                _ => panic!("unexpected check verdict"),
            };
            let relative = check_transcript_path(run.attempt, step.id);
            service.finish_check_with_output(
                &step,
                CheckResult {
                    passed,
                    report,
                    exit: Some(code),
                    // Persisted counts must come from the structured report.
                    counts: counts(99, 99, 99),
                    check_report: Some(&check_report),
                },
                (&relative, TREE),
                (
                    (0, service.output_cursor(&run)?),
                    known_size.then_some(text.len() as i64),
                ),
                true,
            )?;
            Ok((run, step.id, relative))
        }
    }

    #[test]
    fn transcript_path_survives_recovery_and_matches_check_reuse() -> Result<()> {
        let mut f = Fixture::new()?;
        // Use distinct attempt and step IDs so swapping them breaks the test.
        let unchecked = f.begin_run()?;
        f.service
            .finish_run(&unchecked, "succeeded", None, "Done", None)?;
        let (original, step, relative) = f.record(0, &["check output\n"], true)?;
        assert_eq!(relative, "evidence/attempt-2/step-1.log");
        let parsed = EvidencePath::parse(&relative).expect("transcript path parses");
        assert_eq!(parsed.attempt, original.attempt);
        assert_eq!(parsed.step(), Some(step as u64));
        assert!(parsed.directory.is_none() && parsed.generated());
        assert!(!f.paths.state.join(&relative).exists());

        f.service
            .finish_run(&original, "succeeded", None, "Done", None)?;
        let retry = f.begin_run()?;
        drop(f.service);
        let mut service = Service::open(Database::open_in(&f.paths.state)?, &f.project, None)?;
        let stop = AtomicBool::new(false);
        recover_logs(&mut service, &f.paths, &stop, 64, || false)?;

        let check = service.checks()?.remove(0);
        let reused = service
            .reuse_check(&retry, &check, (TREE, None), &f.paths.state)?
            .expect("check reuse SQL finds the transcript at the generated path");
        assert_eq!((reused.attempt, reused.step), (original.attempt, step));
        assert_eq!(reused.transcript, f.paths.state.join(relative));
        assert_eq!(fs::read(reused.transcript)?, b"check output\n");
        Ok(())
    }

    #[test]
    fn both_output_readers_reject_a_retained_range_with_a_gap() -> Result<()> {
        let mut f = Fixture::new()?;
        let (run, _, _) = f.record(0, &["before\n"], true)?;
        let start = f.service.output_cursor(&run)?;
        f.service.output_rows(
            &run,
            &[
                ("stdout".into(), "unit\n".into()),
                ("stderr".into(), "échec\n".into()),
                ("system".into(), "system\n".into()),
            ],
        )?;
        let range = (start, f.service.output_cursor(&run)?);
        f.service.output(&run, "stdout", "after\n")?;

        let captured = f.service.check_output(&run, range)?;
        assert_eq!(captured.stdout, "unit\n");
        assert_eq!(captured.stderr, "échec\n");
        let expected = "unit\néchec\nsystem\n";
        assert_eq!(captured.bytes, expected.len() as i64);
        let mut transcript = Vec::new();
        f.service
            .write_output_range(run.attempt, range, &mut transcript)?;
        assert_eq!(transcript, expected.as_bytes());

        Database::open_in(&f.paths.state)?.connection().execute(
            "DELETE FROM attempt_output WHERE attempt_id=?1 AND sequence=?2",
            rusqlite::params![run.attempt, start + 2],
        )?;
        let incomplete = |error| {
            matches!(error, Error::Conflict(message) if
                message == "The captured check output range is no longer retained in full"
            )
        };
        assert!(f.service.check_output(&run, range).is_err_and(incomplete));
        assert!(
            f.service
                .write_output_range(run.attempt, range, &mut Vec::new())
                .is_err_and(incomplete)
        );
        let mut remaining = Vec::new();
        f.service.write_output_since(&run, start, &mut remaining)?;
        assert_eq!(remaining, b"unit\nsystem\nafter\n");
        Ok(())
    }

    #[test]
    fn interrupted_legacy_sizing_resumes_inside_a_row_and_shares_a_later_log() -> Result<()> {
        let mut f = Fixture::new()?;
        let shared = "the shared check";
        let (original, step, first) = f.record(0, &[shared], true)?;
        f.service
            .finish_run(&original, "succeeded", None, "Done", None)?;
        let stop = AtomicBool::new(false);
        recover_logs(&mut f.service, &f.paths, &stop, 64, || false)?;
        assert!(f.paths.state.join(&first).exists());
        assert_eq!(f.service.transcript_recovery_cursor()?, step);
        limit_transcripts(&mut f.service, 1024)?;

        let (old, oldest, oversized) = f.record(0, &[&"x".repeat(24), &"x".repeat(1200)], false)?;
        f.service
            .finish_run(&old, "succeeded", None, "Done", None)?;
        let (new, later, relative) = f.record(0, &[shared], true)?;
        f.service
            .finish_run(&new, "succeeded", None, "Done", None)?;
        let progress = || -> Result<(Option<i64>, i64, i64)> {
            Ok(Database::open_in(&f.paths.state)?.connection().query_row(
                "SELECT sizing_sequence,sizing_row_bytes,sizing_bytes FROM pending_transcripts WHERE step_id=?1",
                [oldest], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        };
        let mut polls = 0;
        recover_logs(&mut f.service, &f.paths, &stop, 64, || {
            polls += 1;
            if polls == 3 {
                stop.store(true, Ordering::Relaxed);
            }
            stop.load(Ordering::Relaxed)
        })?;
        assert_eq!(progress()?, (Some(2), 0, 24));
        assert_eq!(f.service.transcript_recovery_cursor()?, step);

        drop(f.service);
        let mut service = Service::open(Database::open_in(&f.paths.state)?, &f.project, None)?;
        stop.store(false, Ordering::Relaxed);
        recover_logs(&mut service, &f.paths, &stop, 64, || false)?;
        assert_eq!(progress()?, (Some(2), 64, 88));
        assert_eq!(service.transcript_recovery_cursor()?, oldest);
        assert!(!f.paths.state.join(&relative).exists());

        recover_logs(&mut service, &f.paths, &stop, 64, || false)?;
        assert_eq!(service.transcript_recovery_cursor()?, later);
        assert_eq!(
            fs::metadata(f.paths.state.join(first))?.ino(),
            fs::metadata(f.paths.state.join(relative))?.ino()
        );
        recover_logs(&mut service, &f.paths, &stop, 64, || false)?;
        assert_eq!(progress()?, (Some(2), 128, 152));
        for _ in 0..17 {
            recover_logs(&mut service, &f.paths, &stop, 64, || false)?;
        }
        assert_eq!(service.deferred_check_logs(0)?[0].bytes, Some(1224));
        assert!(!f.paths.state.join(oversized).exists());
        Ok(())
    }

    #[test]
    fn known_oversized_transcript_is_refused_before_scratch_is_created() -> Result<()> {
        let mut f = Fixture::new()?;
        limit_transcripts(&mut f.service, 16)?;
        let text = "x".repeat(64);
        let (run, _, relative) = f.record(0, &[&text], true)?;
        let error = publish_transcript(
            &mut f.service,
            &f.paths,
            (run.attempt, &run.token),
            Transcript {
                relative: &relative,
                name: "build",
                tree: TREE,
                output: (0, 1),
                bytes: Some(64),
            },
            true,
            None,
        )
        .unwrap_err();
        assert!(matches!(error, Error::Breach(breach) if
            breach.limit == crate::resource::Limit::ArtifactFileBytes && breach.measured == 64
        ));
        assert!(!f.paths.cache.join("workers").exists());
        Ok(())
    }

    fn limit_transcripts(service: &mut Service, limit: u64) -> Result<()> {
        use crate::application::resource_limits::{LimitChange, LimitScope};
        service.set_resource_limit(
            LimitScope::Project,
            crate::resource::Limit::ArtifactFileBytes,
            LimitChange {
                value: Some(Some(limit)),
                ceiling: Some(Some(limit)),
            },
            None,
        )?;
        Ok(())
    }

    #[test]
    fn scratch_enospc_keeps_passing_and_failing_verdicts_and_exact_judge_output() -> Result<()> {
        check_storage_full(0, false)?;
        check_storage_full(7, false)
    }

    #[test]
    fn archive_sync_enospc_keeps_verdicts_and_cleans_the_reservation() -> Result<()> {
        check_storage_full(0, true)?;
        check_storage_full(7, true)
    }

    fn check_storage_full(code: i32, archive_full: bool) -> Result<()> {
        let mut f = Fixture::new()?;
        let text = if code == 0 {
            concat!(
                r#"KTASK_CHECK_RESULT {"name":"suite","status":"passed","passed":1,"failed":0,"skipped":0}"#,
                "\n"
            )
        } else {
            concat!(
                r#"KTASK_CHECK_RESULT {"name":"suite","status":"failed","passed":0,"failed":1,"skipped":0}"#,
                "\n"
            )
        };
        let (run, step, relative) = f.record(code, &[text], true)?;
        let output = (0, 1);
        let log = handle_recorded_archive(&mut f.service, &run, step, output, |service| {
            if archive_full {
                return publish_transcript_with(
                    service,
                    &f.paths,
                    (run.attempt, &run.token),
                    Transcript {
                        relative: &relative,
                        name: "build",
                        tree: TREE,
                        output,
                        bytes: Some(text.len() as i64),
                    },
                    true,
                    None,
                    |service, publication| {
                        assert_eq!(fs::read(publication.source)?, text.as_bytes());
                        service.publish_artifact_with_sync(publication, |file| {
                            assert_eq!(file.metadata()?.len(), text.len() as u64);
                            Err(io::Error::from_raw_os_error(nix::libc::ENOSPC))
                        })
                    },
                );
            }
            stage_transcript(&f.paths, |file| {
                file.write_all(b"partial scratch copy")?;
                let full = io::Error::from_raw_os_error(nix::libc::ENOSPC);
                let error = if code == 0 {
                    full
                } else {
                    // Temporary directory creation can wrap the errno with path context.
                    io::Error::new(full.kind(), format!("{full} at transcript scratch"))
                };
                Err(error.into())
            })?;
            unreachable!()
        })?;
        assert!(matches!(log, CheckLog::Pending { .. }));
        assert_no_transcript_scratch(&f.paths.cache)?;

        let check = f.service.checks()?.remove(0);
        let result = f.service.pending_transcript(&run, &check, TREE)?.unwrap();
        assert_eq!(result.bytes, Some(text.len() as i64));
        assert_eq!(result.passed, code == 0);
        assert_eq!(
            result.check_report.as_ref().and_then(CheckReport::counts),
            counts(i64::from(code == 0), i64::from(code != 0), 0)
        );
        let packet = f.paths.state.join("packet");
        f.service
            .review_bundle(run.attempt, &f.paths.state, &packet, TREE, "", false)?;
        let operation = if archive_full {
            "retained archive publication"
        } else {
            "scratch staging"
        };
        let index = fs::read_to_string(packet.join("steps.jsonl"))?;
        assert!(
            index.contains(&format!("{operation} ran out of space")),
            "{index}"
        );
        let reference: OutputReference = serde_json::from_slice(&fs::read(
            packet.join(format!("check-output-{step}.ktask-output")),
        )?)
        .map_err(io::Error::other)?;
        assert_eq!(reference.read(0, 4096)?, text.as_bytes());
        assert!(!f.paths.state.join(&relative).exists());
        assert!(!f.paths.state.join(format!("{relative}.pending")).exists());
        let db = Database::open_in(&f.paths.state)?;
        let stored_counts = || {
            db.connection().query_row(
                "SELECT passed_count,failed_count,ignored_count FROM attempt_steps WHERE id=?1",
                [step],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
        };
        assert_eq!(
            stored_counts()?,
            (i64::from(code == 0), i64::from(code != 0), 0)
        );
        let reservations = || {
            db.connection()
                .query_row("SELECT count(*) FROM artifact_reservations", [], |row| {
                    row.get::<_, i64>(0)
                })
        };
        assert_eq!(reservations()?, 0);

        f.service.finish_run(
            &run,
            if code == 0 { "succeeded" } else { "failed" },
            (code != 0).then_some("check"),
            "Recorded verdict",
            None,
        )?;
        recover_logs(
            &mut f.service,
            &f.paths,
            &AtomicBool::new(false),
            128,
            || false,
        )?;
        assert_eq!(fs::read(f.paths.state.join(relative))?, text.as_bytes());
        recover_logs(
            &mut f.service,
            &f.paths,
            &AtomicBool::new(false),
            128,
            || false,
        )?;
        assert_eq!(reservations()?, 0);
        assert_eq!(
            stored_counts()?,
            (i64::from(code == 0), i64::from(code != 0), 0)
        );
        let archived: i64 = db.connection().query_row(
            "SELECT count(*) FROM artifacts WHERE attempt_id=?1",
            [run.attempt],
            |row| row.get(0),
        )?;
        assert_eq!(archived, 1);
        assert_eq!(reference.read(0, 4096)?, text.as_bytes());
        let checks: i64 = db.connection().query_row(
            "SELECT count(*) FROM attempt_steps WHERE role='check' AND exit_code=?1",
            [code],
            |row| row.get(0),
        )?;
        assert_eq!(checks, 1);
        assert_no_transcript_scratch(&f.paths.cache)?;
        Ok(())
    }

    fn assert_no_transcript_scratch(cache: &Path) -> Result<()> {
        for entry in fs::read_dir(cache.join("workers"))? {
            assert!(!entry?.file_type()?.is_dir());
        }
        Ok(())
    }

    fn counts(passed: i64, failed: i64, ignored: i64) -> Option<CheckCounts> {
        Some(CheckCounts {
            passed,
            failed,
            ignored,
        })
    }

    #[test]
    fn any_reported_failure_fails_the_check() -> Result<()> {
        let passed = r#"KTASK_CHECK_RESULT {"name":"first","status":"passed","passed":7,"failed":0,"skipped":1}"#;
        let failed = r#"KTASK_CHECK_RESULT {"name":"second","status":"failed"}"#;
        for (code, text) in [
            (0, format!("{passed}\n{failed}")),
            (2, passed.to_owned()),
            (2, String::new()),
        ] {
            let report = CheckReport::parse("build", false, &text, "");
            assert!(matches!(
                judge_output("build", code, &report, || Ok(text.clone()))?,
                Outcome::Failed("check", _)
            ));
        }
        for text in [passed, "test result: FAILED. 0 passed; 1 failed; 0 ignored"] {
            let report = CheckReport::parse("build", false, text, "");
            assert!(matches!(
                judge_output("build", 0, &report, || Ok(text.to_owned()))?,
                Outcome::Passed(_)
            ));
        }
        Ok(())
    }
}
