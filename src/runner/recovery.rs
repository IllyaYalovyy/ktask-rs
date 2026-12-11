//! Consult the configured remediator while the attempt still owns its work.
use super::{Context, Outcome, attempt, backoff, cycle, dependency, diagnosis, ops, turn};
use crate::{
    application::{
        Service,
        escalation::Escalation,
        execution::{ObserverHandoff, Run, SUPERVISOR_DIAGNOSIS_SCOPE},
        ops::digest,
        progress::REPAIR_ROUNDS,
        prompt::TemplateHash,
        session::{recovery_blocker, recovery_repair_key},
        stop::unresolvable,
    },
    storage::{Error, Result},
};

/// The fixed wording of the recovery question, before and after the run's own limits.
const QUESTION: &str = "Can the supervisor reasonably resolve this issue and resume? Choose repair with a concrete workspace repair plan, extend to retry if the external condition can have cleared, or escalate only if no feasible authorized recovery remains. Explain why. Preserve work, repository identity, configured branch, hooks and verification.";
const BOUNDS: &str = "The worker cannot change delivery policy or publish. Never repeat an ineffective plan without new evidence.";

/// A delivery failure retains its attempt and checkpoint. Ask the remediation
/// model before yielding to the owner, then reconcile Git again after a repair.
pub(super) fn run(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    opening: cycle::Opening,
    pinned: Result<()>,
) -> Result<Outcome> {
    let mut initial_delivery = Some(pinned);
    let mut previous = String::new();
    let mut failures = 0_u32;
    loop {
        if let Some(prompt) = service.pending_supervisor_repair(run)? {
            if previous.is_empty() {
                previous.clone_from(&prompt);
            }
            match repair(service, run, ctx, &prompt)? {
                Outcome::Passed(report) => previous.push_str(&format!("\nWorker: {report}")),
                Outcome::Failed(_, message) | Outcome::WorkerQuestion(message) => {
                    previous.push_str(&format!("\nWorker could not finish: {message}"));
                    service.finish_supervisor_repair(run)?;
                }
                other => return Ok(other),
            }
            failures = failures.saturating_add(1);
            initial_delivery = None;
        }
        let pinned = initial_delivery
            .take()
            .unwrap_or_else(|| attempt::pin_delivery(service, ctx.workspace, run));
        let outcome = match attempt::drive(service, run, ctx, opening, pinned) {
            Ok(Outcome::Replanned(judgment)) if service.automatic_replans(run.task)? >= 10 => {
                Outcome::FinalFailure(
                    "protocol",
                    format!(
                        "Automatic recovery exhausted after 10 remediator replans: {}",
                        super::judge::describe(&judgment)
                    ),
                )
            }
            Ok(outcome) => outcome,
            Err(error) if super::resource_limit(&error).is_some() => return Err(error),
            Err(error) => Outcome::Failed("environment", error.to_string()),
        };
        let reason = match &outcome {
            Outcome::DeliveryPreparationFailure(reason)
            | Outcome::DeliveryFailure(reason)
            | Outcome::WorkerQuestion(reason) => reason.clone(),
            Outcome::Failed("transport", _) if service.rate_waits(run)? > 0 => return Ok(outcome),
            Outcome::Failed(category, message) if would_stop(service, run, category, message)? => {
                message.clone()
            }
            _ => return Ok(outcome),
        };
        if matches!(outcome, Outcome::Failed(..))
            && (service.pending_check_timeout(run)?.is_some()
                || service.pending_breach(run)?.is_some())
        {
            return Ok(outcome);
        }
        if ctx.interrupted(service, run)? {
            return Ok(Outcome::Paused);
        }
        if let Some(limit) = ctx.deadline_outcome(run) {
            return Ok(limit);
        }
        service.note(run, &format!("Supervisor needs remediation: {reason}"))?;
        let packet = crate::scratch::Scratch::new(&ctx.paths.state.join("review-packets"))?;
        let tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
        let evidence = service.review_bundle(
            run.attempt,
            &ctx.paths.state,
            packet.path(),
            &tree,
            &reason,
            false,
        )?;
        let attempts_used = service
            .task(run.task)?
            .ok_or_else(|| Error::Conflict("Current task disappeared".into()))?
            .attempts_used;
        let progress = cycle::progress_or_opening(service, run, ctx, opening)?;
        let repair_available = progress.round < REPAIR_ROUNDS
            && run
                .definition
                .attempt_limit
                .is_none_or(|limit| attempts_used < limit);
        let mut instructions = format!(
            "Task: {}. Goal: {}.\n{evidence}\nExecution would stop: {reason}\nPrevious recovery: {previous}\n{QUESTION} Workspace repair available within the attempt budget: {repair_available}. {BOUNDS}",
            run.definition.title, run.definition.goal
        );
        let template = TemplateHash::of(&format!("{QUESTION}\n{BOUNDS}"));
        let network_can_recover = matches!(
            outcome,
            Outcome::Failed("transport", _)
                | Outcome::DeliveryPreparationFailure(_)
                | Outcome::DeliveryFailure(_)
        ) && super::observer::recovery_network_error(&reason);
        let before_workflow = matches!(outcome, Outcome::DeliveryPreparationFailure(_));
        let blocker = recovery_blocker(&reason);
        let retry_key = (!network_can_recover)
            .then(|| recovery_key(&tree, &reason, "retry without changing evidence"));
        let mut settled = ops_retries(
            service,
            run,
            ctx,
            (&outcome, &reason, retry_key.as_deref()),
            &mut instructions,
        )?;
        let result = backoff::bounded(
            service,
            run,
            ctx,
            backoff::Notice {
                failed: "Supervisor diagnosis unavailable",
                retained: "checkpoint retained",
            },
            turn::operational_failure,
            |service, ctx| {
                if let Some(decision) = settled.take() {
                    return Ok(decision);
                }
                let decision = match diagnosis::judge_once(
                    service,
                    run,
                    ctx,
                    (
                        instructions.clone(),
                        diagnosis::schema(repair_available, true),
                        template.clone(),
                    ),
                    (SUPERVISOR_DIAGNOSIS_SCOPE, "Diagnosing supervisor stop"),
                ) {
                    Ok(decision) => decision,
                    Err(error) if super::resource_limit(&error).is_some() => return Err(error),
                    Err(error) => Outcome::Failed("environment", error.to_string()),
                };
                if let Outcome::Diagnosis(diagnosis::Judgment::Repair { plan, .. }) = &decision {
                    if !repair_available {
                        return Ok(Outcome::Failed(
                            "protocol",
                            "Repair exceeds the configured attempt budget or remaining repair rounds".into(),
                        ));
                    }
                    let key = recovery_repair_key(&tree, &blocker, plan);
                    if service.recovery_repair_was_authorized(run.task, run.revision, &key)?
                        || service.tried_recovery(
                            run.task,
                            run.revision,
                            &recovery_key(&tree, &reason, plan),
                        )?
                        || service.recorded_repair_plan(run.task, run.revision, plan, false)?
                    {
                        let why = "This plan already failed on the same evidence. A different plan or an escalation is required.";
                        instructions.push_str(&format!("\nRejected plan: {plan}\n{why}"));
                        return Ok(Outcome::Failed("protocol", why.into()));
                    }
                }
                if matches!(
                    decision,
                    Outcome::Diagnosis(diagnosis::Judgment::Extend { .. })
                ) && let Some(key) = &retry_key
                    && service.tried_recovery(run.task, run.revision, key)?
                {
                    let why = "This operation already failed after retrying on the same evidence. Choose a concrete repair or explain the external blocker.";
                    instructions.push_str(&format!("\n{why}"));
                    return Ok(Outcome::Failed("protocol", why.into()));
                }
                Ok(decision)
            },
        )?;
        match result {
            Outcome::Diagnosis(diagnosis::Judgment::Escalate { reason: why }) => {
                // An explicit escalation settles exhausted provider failures. A diagnosis
                // that could not run can still hand the blocker to the observer below.
                let reconsider = repair_available
                    && !matches!(outcome, Outcome::Failed("protocol" | "transport", _));
                service.note(run, &format!("Remediator cannot resolve this issue: {why}"))?;
                let stop = match outcome {
                    Outcome::Failed(category, _) => {
                        Outcome::Failed(category, format!("{reason}\nRemediator: {why}"))
                    }
                    Outcome::WorkerQuestion(question) => {
                        return Ok(Outcome::Question(Box::new(Escalation::new(
                            "remediator",
                            turn::role_model(run, "remediation"),
                            &why,
                            &question,
                        ))));
                    }
                    _ => Outcome::DeliveryBlocked(format!("{reason}\nRemediator: {why}")),
                };
                return Ok(Outcome::ObserverStop {
                    stop: Box::new(stop),
                    handoff: observer_handoff(
                        service,
                        run,
                        network_can_recover,
                        reconsider,
                        before_workflow,
                    )?,
                    blocker,
                });
            }
            Outcome::Diagnosis(diagnosis::Judgment::Repair { plan, reason: why }) => {
                previous = format!("Repair: {why}\n{plan}");
                service.note(run, &previous)?;
                let prompt = format!(
                    "Resolve this execution blocker: {reason}\n{previous}\nPreserve the destination, hooks and all existing work. The supervisor owns Git delivery and rechecks the tree."
                );
                service.start_supervisor_repair(
                    run,
                    progress,
                    &why,
                    &recovery_repair_key(&tree, &blocker, &plan),
                    &prompt,
                )?;
                continue;
            }
            Outcome::Diagnosis(diagnosis::Judgment::Extend { reason: why }) => {
                previous = format!("Retry: {why}");
                service.note(run, &previous)?;
                if let Some(key) = &retry_key {
                    service.record_tried_recovery(run, key)?;
                }
                if let Some(outcome) =
                    backoff::operational_backoff(service, run, ctx, failures.min(6))?
                {
                    return Ok(outcome);
                }
            }
            Outcome::Failed(category, message) => {
                let report =
                    format!("{reason}\nSupervisor diagnosis unavailable ({category}): {message}");
                let stop = match outcome {
                    Outcome::Failed(original_category, _) => {
                        Outcome::Failed(original_category, report)
                    }
                    _ => Outcome::DeliveryBlocked(report),
                };
                return Ok(Outcome::ObserverStop {
                    stop: Box::new(stop),
                    handoff: observer_handoff(
                        service,
                        run,
                        network_can_recover,
                        repair_available,
                        before_workflow,
                    )?,
                    blocker,
                });
            }
            other => return Ok(other),
        }
        failures = failures.saturating_add(1);
    }
}

/// A diagnosis can end in one retry the supervisor applies by itself, so ops reads it first.
/// It settles that once per revision, and never repeats a retry already tried unchanged.
fn ops_retries(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    (outcome, reason, retry_key): (&Outcome, &str, Option<&str>),
    instructions: &mut String,
) -> Result<Option<Outcome>> {
    let scope = format!("retry:recovery:{}:", run.revision);
    let tried = match retry_key {
        Some(key) => service.tried_recovery(run.task, run.revision, key)?,
        None => false,
    };
    if matches!(outcome, Outcome::WorkerQuestion(_))
        || tried
        || service.ops_has_settled(run.task, &scope)?
    {
        return Ok(None);
    }
    let case = ops::Case {
        subject: format!("{scope}{}", digest(reason)),
        settlement: ops::Settlement::Retry,
        evidence: instructions,
    };
    Ok(match ops::first(service, run, ctx, &case)? {
        ops::Ruling::Settled(evidence) => Some(Outcome::Diagnosis(diagnosis::Judgment::Extend {
            reason: format!("Ops: {evidence}"),
        })),
        ops::Ruling::PassOn(reading) => {
            instructions.push_str(&ops::reading(reading.as_deref()));
            None
        }
    })
}

fn observer_handoff(
    service: &Service,
    run: &Run,
    network: bool,
    reconsider: bool,
    before_workflow: bool,
) -> Result<ObserverHandoff> {
    Ok(if network {
        ObserverHandoff::RetryTransport
    } else if !reconsider
        || service.pending_supervisor_repair(run)?.is_some()
        || service.pending_check_timeout(run)?.is_some()
        || service.pending_breach(run)?.is_some()
    {
        ObserverHandoff::Retained
    } else if before_workflow {
        ObserverHandoff::ReconsiderBeforeWorkflow
    } else {
        ObserverHandoff::Reconsider
    })
}

fn repair(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    prompt: &str,
) -> Result<Outcome> {
    let checks = service.checks()?;
    loop {
        if ctx.interrupted(service, run)? {
            return Ok(Outcome::Paused);
        }
        if let Some(limit) = ctx.deadline_outcome(run) {
            return Ok(limit);
        }
        if let Some(outcome) =
            dependency::resolve(service, run, ctx, ("Supervisor repair", prompt), &checks)?
        {
            return Ok(outcome);
        }
        match turn::supervisor_repair(service, run, ctx, prompt)? {
            Outcome::Dependency => continue,
            outcome => return Ok(outcome),
        }
    }
}

/// Evaluate the same stop policy used after finishing, while the live attempt
/// can still run its remediator. Already adjudicated timeouts retain their verdict.
fn would_stop(service: &mut Service, run: &Run, category: &str, message: &str) -> Result<bool> {
    let mut task = service
        .task(run.task)?
        .ok_or_else(|| Error::Conflict("Current task disappeared".into()))?;
    let attempt = task
        .attempts
        .last_mut()
        .filter(|a| a.id == run.attempt)
        .ok_or_else(|| Error::Conflict("Current attempt disappeared".into()))?;
    attempt.state = "failed".into();
    attempt.failure_category = Some(category.into());
    attempt.outcome = Some(message.into());
    if attempt.spends_coding_attempt() {
        task.attempts_used += 1;
    }
    Ok(unresolvable(&task).is_some())
}

pub(super) fn recovery_key(tree: &str, reason: &str, plan: &str) -> String {
    use sha2::{Digest, Sha256};
    let evidence = serde_json::json!([tree, reason.trim(), plan.trim()]);
    format!("{:x}", Sha256::digest(evidence.to_string()))
}
