//! Findings are normal work within one durable attempt, not failed attempts.
use super::{
    Context, Outcome, agent, brief, check_timeout, checks, dependency, diagnosis, evidence,
    judge::remediate,
    ops, record_pause, resource_breach,
    turn::{ai, ai_with_notes},
    workspace::ReviewScope,
};
use crate::{
    application::{
        Service,
        check_timeout::TimeoutDecision,
        delivery::Stage,
        execution::{Check, Run},
        progress::{Decision, PLAN_ROUNDS, Phase, Progress, REPAIR_ROUNDS},
        repair_round,
        stop::CHECKS_STILL_FAIL,
        workflow::Stage as WorkflowStage,
    },
    storage::{Error, Result},
};

/// How a new attempt begins. Resume never opens a new attempt; it continues the saved one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Opening {
    /// Run from Pending: nothing carries over. The project checks run first when enabled.
    Fresh { verify: bool },
    /// Retry after a failure: the kept work is checked first, then reviewed as usual.
    Retry,
    /// The supervisor's own repair after a failure or replan: the remediator goes first.
    Repair,
}

pub(super) fn run(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    checks: &[Check],
    opening: Opening,
) -> Result<Outcome> {
    let mut progress = progress_or_opening(service, run, ctx, opening)?;
    service.save_progress(run, &progress)?;
    loop {
        // A storage limit that stopped its producer is recorded, then diagnosed at the top
        // of the next round before any more work.
        match phases(service, run, ctx, checks, &mut progress) {
            Err(Error::Breach(breach)) => service.record_breach(run, &breach)?,
            result => return result,
        }
    }
}

pub(super) fn progress_or_opening(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    opening: Opening,
) -> Result<Progress> {
    match service.progress(run)? {
        Some(saved) => Ok(saved),
        None => opening_progress(service, run, ctx, opening),
    }
}

fn phases(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    checks: &[Check],
    progress: &mut Progress,
) -> Result<Outcome> {
    loop {
        if ctx.interrupted(service, run)? {
            return Ok(Outcome::Paused);
        }
        // Reviewers are given complete evidence, or the fact that it is truncated.
        evidence::finish(service, ctx.workspace, &ctx.scratch_root())?;
        refresh_verified_proof(service, run, ctx, progress)?;
        redo_outdated_verdict(service, run, ctx, progress)?;
        if let Some(breach) = service.pending_breach(run)? {
            match resource_breach::resolve(service, run, ctx, progress, &breach) {
                Ok(Some(outcome)) => return Ok(outcome),
                Ok(None) => continue,
                Err(Error::Capacity(refusal)) => return Ok(Outcome::StorageBlocked(refusal)),
                Err(error) => {
                    record_pause(
                        service,
                        run,
                        ctx,
                        (breach.limit, breach.configured, breach.measured),
                        matches!(error, Error::Breach(_)),
                    )?;
                    return Ok(Outcome::DeliveryBlocked(format!(
                        "{}\nResource limit diagnosis could not continue: {error}; the breach is retained. Resume to retry diagnosis",
                        breach.report
                    )));
                }
            }
        }
        if matches!(
            progress.phase,
            Phase::Baseline | Phase::Check | Phase::VerifyFix
        ) && let Some(timeout) = service.pending_check_timeout(run)?
        {
            match check_timeout::resolve(service, run, ctx, progress, &timeout) {
                Ok(Some(outcome)) => return Ok(outcome),
                Ok(None) => continue,
                Err(Error::Capacity(refusal)) => return Ok(Outcome::StorageBlocked(refusal)),
                Err(error) => {
                    // The timed-out check's transcript did not fit its limit.
                    if let Error::Breach(breach) = &error {
                        record_pause(
                            service,
                            run,
                            ctx,
                            (breach.limit, breach.configured, breach.measured),
                            true,
                        )?;
                    }
                    return Ok(Outcome::DeliveryBlocked(format!(
                        "Check timeout diagnosis could not continue: {error}; timed-out check retained. Resume to retry diagnosis"
                    )));
                }
            }
        }
        if let Some(outcome) = dependency::resolve(
            service,
            run,
            ctx,
            (&progress.label(), &progress.context),
            checks,
        )? {
            return Ok(outcome);
        }
        let attempts_used = service
            .task(run.task)?
            .ok_or_else(|| Error::Conflict("Current task disappeared during execution".into()))?
            .attempts_used;
        let outcome = match progress.phase {
            Phase::Fix if run.definition.attempt_limit.is_some_and(|limit| attempts_used >= limit) => Outcome::FinalFailure("protocol", "Coding attempt limit exhausted; work and evidence retained. c Models raises the limit; r Retry restarts it.".into()),
            Phase::Baseline if progress.why != STARTING_CHECKS_FAIL => {
                let tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
                let base = review_range(service, run, ctx, &tree)?;
                checks::run(service, run, ctx, checks, (&tree, base.base()), checks::Purpose::Baseline)?
            }
            Phase::Baseline | Phase::Implement | Phase::Fix => ai(
                service,
                run,
                ctx,
                if progress.phase == Phase::Implement {
                    "execution"
                } else {
                    "repair"
                },
                &format!("{}{}", progress.context,
                    service.artifact_manifest(run.attempt, &ctx.paths.state)?),
            )?,
            Phase::Integrate => super::delivery::continue_integration(service, run, ctx)?,
            Phase::Judge | Phase::FinalJudge => {
                if ops_retries(service, run, ctx, progress)? {
                    continue;
                }
                remediate(service, run, ctx)?
            }
            Phase::Check | Phase::VerifyFix => verify_work(service, run, ctx, checks, progress)?,
            Phase::Review if run.lenses.is_empty() => {
                ai(service, run, ctx, "review", &progress.evidence)?
            }
            Phase::Review => super::lens::review(
                service,
                run,
                ctx,
                &progress.evidence,
                &progress.verified_tree,
                progress.round,
            )?,
            Phase::Validate | Phase::Decide => {
                let notes = final_judge_notes(service, run, progress)?;
                ai_with_notes(service, run, ctx, "validation", &progress.evidence, &notes)?
            }
            Phase::Complete => {
                let minor = progress.evidence.matches("\nMinor: ").count();
                let gates = if run.runs_checks() {
                    "Checks, independent review"
                } else {
                    "Independent review"
                };
                // A remediator's acceptance or fix is the verdict; otherwise the gates are.
                let verdict = if progress.why.is_empty() {
                    format!(
                        "{gates} and validation passed after {} repair rounds",
                        progress.round
                    )
                } else {
                    progress.why.clone()
                };
                return Ok(Outcome::Passed(format!(
                    "{verdict}{}",
                    match minor {
                        0 => String::new(),
                        n => format!("; {n} minor finding(s) recorded with the reviews"),
                    }
                )));
            }
            // A replanned attempt has ended; its successor opens with the remediator.
            Phase::Replanned => return Err(Error::Conflict("Unknown workflow phase".into())),
        };
        if matches!(
            outcome,
            Outcome::CheckTimedOut | Outcome::Dependency | Outcome::Rebriefed
        ) {
            continue;
        }
        if progress.phase == Phase::Baseline {
            if let Some(outcome) = starting_state(service, run, progress, outcome)? {
                return Ok(outcome);
            }
            service.save_progress(run, progress)?;
            continue;
        }
        match outcome {
            Outcome::Passed(report) => match progress.phase {
                Phase::Implement | Phase::Fix => {
                    progress.evidence = format!(
                        "{}\nCurrent attempt executor assessment (not independent evidence):\n{report}",
                        progress.context
                    );
                    progress.verified_tree.clear();
                    progress.phase = if service
                        .attempt_delivery(run)
                        .is_ok_and(|d| d.stage == Stage::Integrating)
                    {
                        Phase::Integrate
                    } else {
                        Phase::Check
                    };
                }
                Phase::Integrate => {
                    progress.phase = Phase::Check;
                    progress.verified_tree.clear();
                }
                Phase::Check => {
                    progress.evidence.push_str(&report);
                    progress.why.clear();
                    progress.phase = Phase::Review;
                }
                Phase::Review => {
                    progress.evidence.push_str(&format!("\nreview: {report}"));
                    progress.phase = Phase::Validate;
                }
                Phase::VerifyFix => {
                    progress.evidence.push_str(&report);
                    // The live explanation kept the trigger. The verified decision is now
                    // the outcome, including when verification resumed in a new process.
                    if !progress.why.starts_with(ACCEPTED_BY_REMEDIATOR) {
                        progress.why = service
                            .remediator_report(run)?
                            .as_deref()
                            .and_then(|report| report.lines().next())
                            .unwrap_or("Fixed by the remediator")
                            .to_owned();
                    }
                    settle_by_remediator(service, run, progress)?;
                }
                Phase::Validate | Phase::Decide => {
                    progress
                        .evidence
                        .push_str(&format!("\nvalidation: {report}"));
                    // Only a remediator's verdict on never-reviewed work is still standing
                    // here; the review it then received belongs in the result.
                    if !progress.why.is_empty() {
                        progress.why.push_str(THEN_PASSED);
                    }
                    progress.phase = Phase::Complete;
                }
                Phase::Baseline
                | Phase::Judge
                | Phase::FinalJudge
                | Phase::Replanned
                | Phase::Complete => {
                    unreachable!("phase checked above")
                }
            },
            Outcome::Remediated(judgment) => remediated(service, run, ctx, progress, judgment)?,
            // Reviewers advise: their findings go to the final judge, never straight to a fix.
            Outcome::Changes { report, .. } if progress.phase == Phase::Review => {
                progress.evidence.push_str(&format!(
                    "\nReviewers' findings (advice; the final judge decides which block):\n{report}"
                ));
                progress.phase = Phase::Validate;
            }
            // The worker says the failure it was given is not this task's: the remediator
            // decides at once, before the worker edits code the task has no business in.
            Outcome::NotCaused(claim) => {
                let report = format!(
                    "Worker's claim (verify it): {claim}\nWhat the worker was asked to fix:\n{}",
                    progress.context
                );
                escalate(service, run, progress, NOT_CAUSED, &report)?;
            }
            // A failing check needs no judgment: its summary goes straight to the worker for
            // as long as the task has repair rounds; then the remediator takes over.
            Outcome::VerificationFailed { check, report } => {
                if progress.phase == Phase::VerifyFix {
                    let why = if progress.why.starts_with(ACCEPTED_BY_REMEDIATOR) {
                        "The accepted work did not pass the repeat checks"
                    } else {
                        "The remediator's fix did not pass the checks"
                    };
                    escalate(service, run, progress, why, &report)?;
                } else if progress.round >= REPAIR_ROUNDS {
                    escalate(
                        service,
                        run,
                        progress,
                        &format!("{CHECKS_STILL_FAIL} after {REPAIR_ROUNDS} repair rounds"),
                        &report,
                    )?;
                } else {
                    start_check_repair(service, run, progress, &check, &report, None)?;
                    continue;
                }
            }
            // The final judge kept blockers: the worker fixes them, round after round.
            Outcome::Changes { report, .. } => {
                if progress.round >= REPAIR_ROUNDS {
                    escalate(
                        service,
                        run,
                        progress,
                        &format!("Blockers remain after {REPAIR_ROUNDS} repair rounds"),
                        &report,
                    )?;
                } else if matches!(progress.phase, Phase::Validate | Phase::Decide) {
                    prepare_blocker_repair(progress, &report);
                    let explanation = serde_json::from_str::<serde_json::Value>(&report)
                        .ok()
                        .and_then(|result| {
                            repair_round::summary(result["assessment"]["repair_summary"].as_str()?)
                        });
                    // A redirect is an ordinary repair round with a different plan: the
                    // remediator is not involved and the task is not remediated.
                    let summary = match redirect(&report) {
                        Some((_, plan)) => {
                            repair_round::redirect_summary(explanation.as_deref(), &plan)
                        }
                        None => explanation,
                    };
                    service.save_repair_round(
                        run,
                        progress,
                        &repair_round::Start {
                            stage: WorkflowStage::Validate,
                            check: None,
                            summary: summary.as_deref(),
                            timeout_reason: None,
                        },
                        None,
                    )?;
                    continue;
                } else {
                    // A conflict during rebase continuation is a delivery repair.
                    request_fixes(service, run, progress, &report)?;
                }
            }
            other => return Ok(other),
        }
        service.save_progress(run, progress)?;
    }
}

/// Moves on from the starting checks, or from the worker's one turn on their failure. A
/// failing start is the project's problem, not this task's, and spends no repair round: the
/// worker disables a flaky test and the work begins, and the remediator settles anything
/// else. An outcome handed back ends the run.
fn starting_state(
    service: &Service,
    run: &Run,
    progress: &mut Progress,
    outcome: Outcome,
) -> Result<Option<Outcome>> {
    let worker_turn = progress.why == STARTING_CHECKS_FAIL;
    match outcome {
        Outcome::Passed(_) => {
            if worker_turn {
                progress.context = "The starting checks failed before any work, and your last turn settled that: a test you disabled stays part of this change. Implement the task now.".into();
                progress.evidence.clear();
                progress.why.clear();
                service.note(run, "Starting checks settled by the worker · work begins")?;
            } else {
                service.note(
                    run,
                    "Starting state verified: every check passes before work begins",
                )?;
            }
            progress.phase = Phase::Implement;
        }
        Outcome::VerificationFailed { report, .. } => {
            progress.context = format!(
                "{STARTING_CHECKS_FAIL}, so this task did not cause the failure and it spends no repair round. Do not start the task in this turn. When every failure is a flaky test, disable each as the flaky-test rule says and return complete. Otherwise change nothing and return not_caused: the remediator settles the starting state.\nFailing checks:\n{report}"
            );
            progress.why = STARTING_CHECKS_FAIL.into();
            service.note(
                run,
                &format!("{STARTING_CHECKS_FAIL} · the worker looks for a flaky test"),
            )?;
            progress.evidence = report;
        }
        Outcome::NotCaused(claim) | Outcome::Changes { report: claim } => {
            let report = format!(
                "{}\nThe worker found no flaky test to disable (verify it): {}",
                progress.evidence,
                readable(&claim)
            );
            escalate(service, run, progress, STARTING_CHECKS_FAIL, &report)?;
        }
        other => return Ok(Some(other)),
    }
    Ok(None)
}

fn requires_repeat_checks(service: &Service, run: &Run) -> Result<bool> {
    Ok(run.definition.check_runs > 1 && !service.at_starting_state(run)?)
}

fn verify_work(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    checks: &[Check],
    progress: &mut Progress,
) -> Result<Outcome> {
    let workers = ctx.scratch_root();
    let before = ctx.workspace.fingerprint(&workers)?;
    if !run.runs_checks() {
        let scope = review_scope(service, run, ctx, &before)?;
        progress.verified_tree = before;
        return Ok(Outcome::Passed(scope));
    }

    let base = review_range(service, run, ctx, &before)?;
    let source = (before.as_str(), base.base());
    let verification = if requires_repeat_checks(service, run)? {
        checks::repeat(service, run, ctx, checks, source)?
    } else {
        checks::run(
            service,
            run,
            ctx,
            checks,
            source,
            checks::Purpose::Verification,
        )?
    };
    let evidence = match verification {
        Outcome::Passed(evidence) => evidence,
        other => return Ok(other),
    };
    let after = ctx.workspace.fingerprint(&workers)?;
    if before != after {
        return checks::worktree_changed(
            ctx.workspace,
            "source stability",
            &before,
            &after,
            "during supervisor checks",
        );
    }
    let scope = review_scope(service, run, ctx, &after)?;
    progress.verified_tree = after;
    Ok(Outcome::Passed(format!("{evidence}{scope}")))
}

/// Before using verified evidence, send changed work through verification again.
fn refresh_verified_proof(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    progress: &mut Progress,
) -> Result<()> {
    if !matches!(
        progress.phase,
        Phase::Review | Phase::Validate | Phase::Decide | Phase::Complete
    ) {
        return Ok(());
    }
    let observed = ctx.workspace.fingerprint(&ctx.scratch_root())?;
    if observed == progress.verified_tree {
        return Ok(());
    }

    let paths = if progress.verified_tree.is_empty() {
        "unavailable (no verified tree recorded)".into()
    } else {
        ctx.workspace
            .tree_difference(&progress.verified_tree, &observed)?
    };
    let change = format!(
        "Worktree changed since verification · expected tree {}; observed tree {observed}; differing paths: {paths} · rerunning checks, review and validation; repair count retained",
        progress.verified_tree
    );
    let previous = progress.phase;
    progress.phase = Phase::Check;
    progress.evidence = format!("{}\n{change}", progress.context);
    progress.verified_tree.clear();
    service.note(run, &change)?;
    service.recheck_workflow(run, progress, previous, &change)
}

const THEN_PASSED: &str = " · independent review and validation then passed";

/// A verdict given against an older brief does not carry the work: it is given again.
fn redo_outdated_verdict(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    progress: &mut Progress,
) -> Result<()> {
    brief::catch_up(service, run, ctx);
    let Some(phase) = service.verdict_to_redo(run.attempt, progress, !run.lenses.is_empty())?
    else {
        return Ok(());
    };
    let verdict = if phase == Phase::Review {
        "review"
    } else {
        "validation"
    };
    let change = format!(
        "The task brief changed after the {verdict} verdict · {verdict} runs again against the new brief"
    );
    progress.phase = phase;
    progress.evidence.push_str(&format!("\n{change}"));
    if let Some(why) = progress.why.strip_suffix(THEN_PASSED) {
        progress.why = why.to_owned();
    }
    service.note(run, &change)?;
    service.save_progress(run, progress)
}

/// What the reviewers examine: the attempt's change from its baseline to the verified tree.
fn review_scope(service: &Service, run: &Run, ctx: &Context<'_>, tree: &str) -> Result<String> {
    Ok(review_range(service, run, ctx, tree)?.describe())
}

/// The commits and files between the review base and `tree`. Checks are told the same base.
fn review_range(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    tree: &str,
) -> Result<ReviewScope> {
    let original_base = service
        .attempt_base(run.task)?
        .ok_or_else(|| Error::Conflict("Attempt has no recorded baseline".into()))?;
    let delivery = service.attempt_delivery(run).ok();
    let base = delivery
        .as_ref()
        .and_then(|d| {
            (d.stage != Stage::Work)
                .then_some(d.fetched_base.as_deref())
                .flatten()
        })
        .unwrap_or(&original_base);
    ctx.workspace.review_scope(base, tree)
}

/// What only the final judge reads in its prompt besides the evidence: the round, the
/// supervisor's advisories and the earlier direction calls.
fn final_judge_notes(service: &Service, run: &Run, progress: &Progress) -> Result<String> {
    let mut notes = format!(
        "This is repair round {} of {REPAIR_ROUNDS}.",
        progress.round
    );
    if run.runs_checks() {
        for advisory in service.check_regressions(run)? {
            notes.push_str(&format!(
                "\nSupervisor advisory (a signal to investigate, not a verdict): {advisory}"
            ));
        }
    }
    notes.push_str(&service.direction_digest(run)?);
    Ok(notes)
}

/// Applies what the remediator decided for the work of this attempt.
fn remediated(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    progress: &mut Progress,
    judgment: agent::Judgment,
) -> Result<()> {
    let headline = |text: &str| {
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned()
    };
    match judgment {
        agent::Judgment::Accept { reason } => {
            progress
                .evidence
                .push_str(&format!("\nremediator: accepted the work: {reason}"));
            progress.why = format!("{ACCEPTED_BY_REMEDIATOR} {}", headline(&reason));
            service.note(run, &progress.why)?;
            if requires_repeat_checks(service, run)? {
                progress.phase = Phase::VerifyFix;
                progress.verified_tree.clear();
                return Ok(());
            }
            progress.verified_tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
            settle_by_remediator(service, run, progress)
        }
        agent::Judgment::Fixed { summary, reason } => {
            progress.context = format!("Remediator fix: {summary}\n{reason}");
            progress.evidence.clone_from(&progress.context);
            progress.verified_tree.clear();
            let decision = format!("Fixed by the remediator: {}", headline(&summary));
            // A resolved conflict continues the rebase and is then verified like any change.
            progress.phase = if service
                .attempt_delivery(run)
                .is_ok_and(|d| d.stage == Stage::Integrating)
            {
                Phase::Integrate
            } else {
                Phase::VerifyFix
            };
            service.note(run, &format!("{decision} · checking the fix"))
        }
        agent::Judgment::Repair { plan, reason } => {
            // The plan gets a few rounds, never a whole new budget.
            progress.round = progress.round.min(REPAIR_ROUNDS - PLAN_ROUNDS);
            let called_with = std::mem::take(&mut progress.context);
            progress.context = format!(
                "The remediator sent the task back to the worker. Preserve useful work and the full goal.\nRepair plan from the remediator:\n{plan}"
            );
            // The worker has seen nothing of a failing start yet: it gets the evidence too.
            if service.at_starting_state(run)? {
                progress.context.push_str(&format!(
                    "\n{}\n{called_with}",
                    crate::application::progress::BASELINE_FAILURE_NOTE
                ));
            }
            progress.phase = Phase::Fix;
            service.note(
                run,
                &format!("Remediator: back to the worker · {}", headline(&reason)),
            )
        }
        agent::Judgment::Revise { .. }
        | agent::Judgment::Insert { .. }
        | agent::Judgment::Ask { .. } => Err(Error::Conflict(
            "A replan or an owner question ends the remediator's turn".into(),
        )),
    }
}

/// The remediator accepted the work or its fix passed the checks. That completes work the
/// final judge has already ruled on. Work it settled before any review, because the checks
/// kept failing, has had no independent review yet and gets one now. A failing starting
/// state it settled lets the task's own work begin.
fn settle_by_remediator(service: &Service, run: &Run, progress: &mut Progress) -> Result<()> {
    // Nothing of the task exists yet: the remediator settled the starting state only.
    if service.at_starting_state(run)? {
        progress.context = format!(
            "The starting checks failed before any work, and the remediator settled that. {}",
            progress.why
        );
        progress.why.clear();
        progress.phase = Phase::Implement;
        return service.note(
            run,
            "Starting state settled by the remediator · work begins",
        );
    }
    if service.attempt_was_judged(run)? {
        progress.phase = Phase::Complete;
        return Ok(());
    }
    progress.phase = Phase::Review;
    service.note(
        run,
        "The remediator settled work that was never reviewed · independent review follows",
    )
}

const STARTING_CHECKS_FAIL: &str = "The starting checks fail before any work began";
const NOT_CAUSED: &str = "The worker reports that the failure is not caused by this task";
const ACCEPTED_BY_REMEDIATOR: &str = "Accepted by the remediator:";

/// The normal loop did not finish the task: the remediator takes over in this attempt.
fn escalate(
    service: &Service,
    run: &Run,
    progress: &mut Progress,
    why: &str,
    report: &str,
) -> Result<()> {
    let evidence = readable(report);
    progress.context = format!(
        "The normal loop stopped: {why}. Work and evidence are retained.\nLatest evidence (verify it against the current worktree):\n{evidence}"
    );
    progress.phase = Phase::Judge;
    let trigger = finding_headline(report);
    progress.why = if trigger.is_empty() || trigger == why {
        why.to_owned()
    } else {
        format!("{trigger} · {why}")
    };
    service.note(run, &format!("{why} · the remediator takes over"))
}

/// Ops reads an escalation first when a step failed without a verdict on the work. True when
/// it settled it: the step is repeated, once per revision, and no remediator turn is spent.
fn ops_retries(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    progress: &mut Progress,
) -> Result<bool> {
    let taken_over = super::judge::taken_over(service, run)?;
    let scope = format!("retry:{}:", run.revision);
    let Some(step) = service.unjudged_failure(taken_over)? else {
        return Ok(false);
    };
    if service.ops_has_settled(run.task, &scope)? {
        return Ok(false);
    }
    let case = ops::Case {
        subject: format!("{scope}{step}"),
        settlement: ops::Settlement::Retry,
        evidence: &progress.context,
    };
    match ops::first(service, run, ctx, &case)? {
        ops::Ruling::Settled(evidence) => {
            progress.phase = if service.at_starting_state(run)? {
                Phase::Baseline
            } else if ctx.workspace.clean()? {
                Phase::Implement
            } else {
                Phase::Check
            };
            progress.context =
                format!("A step failed outside this task's work and is being repeated: {evidence}");
            progress.evidence.clone_from(&progress.context);
            progress.verified_tree.clear();
            progress.why.clear();
            service.save_progress(run, progress)?;
            Ok(true)
        }
        ops::Ruling::PassOn(reading) => {
            let note = ops::reading(reading.as_deref());
            if !progress.context.contains(&note) {
                progress.context.push_str(&note);
                service.save_progress(run, progress)?;
            }
            Ok(false)
        }
    }
}

/// The final judge kept blockers: the worker fixes them in the next round.
pub(super) fn request_fixes(
    service: &Service,
    run: &Run,
    progress: &mut Progress,
    report: &str,
) -> Result<()> {
    prepare_blocker_repair(progress, report);
    progress.why = finding_headline(report);
    service.note(
        run,
        &format!(
            "Changes requested · worker fixing, round {}/{REPAIR_ROUNDS} · {}",
            progress.round, progress.why,
        ),
    )
}

fn prepare_blocker_repair(progress: &mut Progress, report: &str) {
    progress.round += 1;
    progress.context = match redirect(report) {
        Some((evidence, plan)) => format!(
            "Normal review/fix cycle, repair round {}/{REPAIR_ROUNDS}. The final judge found the direction is not improving and redirects the work. Follow its plan: drop what it names, take the different approach, use the existing component it names and prove the result as it says. You may delete or replace your earlier code. Preserve useful work and the full goal.\nRedirect plan:\n{plan}\nDirection evidence:\n{evidence}\nBlockers (scope only; not proof of current success):\n{report}",
            progress.round,
        ),
        None => format!(
            "Normal review/fix cycle, repair round {}/{REPAIR_ROUNDS}. Fix the blockers below and nothing else; preserve useful work and the full goal.\nBlockers (scope only; not proof of current success):\n{report}",
            progress.round,
        ),
    };
    progress.phase = Phase::Fix;
    progress.why.clear();
}

/// The evidence and plan of a redirect in the final judge's report, when it made one.
fn redirect(report: &str) -> Option<(String, String)> {
    let value = serde_json::from_str::<serde_json::Value>(report).ok()?;
    let direction = &value["assessment"]["direction"];
    (direction["call"] == "not_improving").then_some(())?;
    Some((
        direction["evidence"].as_str()?.trim().to_owned(),
        direction["plan"].as_str()?.trim().to_owned(),
    ))
}

/// Lead with a blocker the final judge kept, falling back to its summary.
fn finding_headline(report: &str) -> String {
    let assessment = serde_json::from_str::<serde_json::Value>(report).ok();
    let first = assessment.as_ref().and_then(|value| {
        let assessment = &value["assessment"];
        assessment["findings"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|finding| finding["severity"] == "critical")
            .and_then(|finding| finding["description"].as_str())
            .or_else(|| assessment["summary"].as_str())
    });
    first
        .unwrap_or(report)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn start_check_repair(
    service: &mut Service,
    run: &Run,
    progress: &mut Progress,
    check: &str,
    report: &str,
    timeout: Option<&TimeoutDecision<'_>>,
) -> Result<()> {
    let stage = if progress.phase == Phase::Baseline {
        diagnosis::apply_repair(service, run, progress, report)?;
        WorkflowStage::Baseline
    } else {
        prepare_check_repair(progress, report);
        WorkflowStage::Verify
    };
    service.save_repair_round(
        run,
        progress,
        &repair_round::Start {
            stage,
            check: Some(check),
            summary: None,
            timeout_reason: timeout.map(|decision| decision.reason),
        },
        timeout.map(|decision| decision as &dyn Decision),
    )
}

pub(super) fn fix_checks(
    service: &Service,
    run: &Run,
    progress: &mut Progress,
    report: &str,
) -> Result<()> {
    prepare_check_repair(progress, report);
    let headline = report.lines().next().unwrap_or(report);
    progress.why = match report.split_once('\n') {
        Some((first, rest)) => format!("{first} · {}", rest.lines().next().unwrap_or_default()),
        None => headline.to_owned(),
    };
    service.note(
        run,
        &format!(
            "{headline} · worker fixing, round {}/{REPAIR_ROUNDS}",
            progress.round
        ),
    )
}

fn prepare_check_repair(progress: &mut Progress, report: &str) {
    progress.round += 1;
    progress.context = format!(
        "Supervisor checks failed, repair round {}/{REPAIR_ROUNDS}. Make every check pass by fixing the cause; never weaken or delete a test, and disable one only as the flaky-test rule allows. Preserve useful work and the full goal.\nPrior failure context (scope only; not proof of current success):\n{report}",
        progress.round,
    );
    progress.phase = Phase::Fix;
    progress.why.clear();
}

/// A recorded assessment as text: its summary, findings and failed criteria.
fn readable(report: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(report) else {
        return report.to_owned();
    };
    let assessment = &value["assessment"];
    let mut text = assessment["summary"].as_str().unwrap_or(report).to_owned();
    for finding in assessment["findings"].as_array().into_iter().flatten() {
        text.push_str(&format!(
            "\n- {}",
            finding["description"]
                .as_str()
                .unwrap_or("Recorded finding")
        ));
    }
    for criterion in assessment["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["passed"] == false)
    {
        text.push_str(&format!(
            "\nCriterion {}: {}",
            criterion["ordinal"],
            criterion["evidence"]
                .as_str()
                .unwrap_or("Missing required proof")
        ));
    }
    text
}

fn opening_progress(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    opening: Opening,
) -> Result<Progress> {
    let fresh = |phase| Progress {
        round: 0,
        phase,
        context: String::new(),
        evidence: String::new(),
        verified_tree: String::new(),
        why: String::new(),
    };
    let task = service
        .task(run.task)?
        .ok_or_else(|| Error::Conflict("Current task disappeared".into()))?;
    let prior = task
        .attempts
        .iter()
        .rev()
        .skip(1)
        .find_map(|a| a.outcome.clone())
        .unwrap_or_default();
    let last_failed_before_implementation = task
        .attempts
        .iter()
        .rev()
        .nth(1)
        .is_some_and(|a| a.failure_category.as_deref() == Some("check_timeout"))
        && service
            .prior_progress(run)?
            .is_some_and(|p| p.phase == Phase::Baseline);
    let mut progress = match opening {
        Opening::Fresh { verify } => fresh(if verify {
            Phase::Baseline
        } else {
            Phase::Implement
        }),
        Opening::Retry if last_failed_before_implementation && run.runs_checks() => {
            fresh(Phase::Baseline)
        }
        Opening::Retry if ctx.workspace.clean()? => fresh(Phase::Implement),
        Opening::Retry => {
            let mut progress = fresh(Phase::Check);
            progress.context = format!(
                "Retry of the failed attempt, continuing from its kept work. It ended: {prior}"
            );
            if let Some(previous) = service.prior_progress(run)? {
                progress.context.push_str(&format!(
                    "\nIts findings and authorized scope:\n{}",
                    previous.context
                ));
            }
            progress.evidence = progress.context.clone();
            progress
        }
        Opening::Repair => {
            let previous = service.prior_progress(run)?;
            let mut progress = fresh(Phase::Judge);
            progress.round = previous.as_ref().map_or(0, |p| p.round);
            progress.why = prior.lines().next().unwrap_or_default().to_owned();
            progress.context = format!(
                "Prior failure context (scope only; not proof of current success): {prior}"
            );
            if let Some(previous) = previous {
                progress.context.push_str(&format!(
                    "\nRetained current findings and authorized scope:\n{}",
                    previous.context
                ));
                progress.evidence = format!(
                    "{}\nRechecking retained work after supervisor handoff; previous passes need a matching verified tree and check definition before reuse.",
                    progress.context
                );
            }
            progress
        }
    };
    // Later rounds and judges see the previous attempt's archived evidence files.
    if let Some(prior) = task.attempts.iter().rev().find(|a| a.id != run.attempt) {
        progress
            .context
            .push_str(&service.artifact_manifest(prior.id, &ctx.paths.state)?);
    }
    Ok(progress)
}
