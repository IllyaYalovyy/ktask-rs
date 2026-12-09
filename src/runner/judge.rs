//! The remediator: a turn of the remediation model that takes over when the normal loop did
//! not finish a task. It works in the project with write access and settles the task: it
//! accepts the work, fixes it, sends it back to the worker with a plan, rewrites the task,
//! inserts prerequisite work, or hands the owner one question.
use super::{
    Context, Outcome, Workspace, agent,
    backoff::{self, Notice},
    provider::{self, Access, Provider},
    remediation,
    turn::{
        callback_capability, operational_failure, provider_invocation, provider_turn, role_model,
    },
    worker_io::producer_notice,
};
use crate::{
    application::{
        Actor, ActorKind, Definition, Service, VersionedTask,
        delivery::Stage,
        escalation::Escalation,
        execution::{Run, Step},
        preferences::PlannerApproval,
        progress::REMEDIATOR_TURNS,
        prompt::{self, TemplateHash},
        stop::REMEDIATION_EXHAUSTED,
    },
    instance::Paths,
    storage::{Error, Result},
};
use std::ops::ControlFlow;

/// The attempt a remediator called now takes over: this one, or the task's last failed
/// attempt when this one has run nothing else yet.
pub(super) fn taken_over(service: &mut Service, run: &Run) -> Result<i64> {
    if service.attempt_worked(run)? {
        return Ok(run.attempt);
    }
    Ok(service
        .task(run.task)?
        .and_then(|t| {
            t.attempts
                .iter()
                .rev()
                .find(|a| a.state == "failed")
                .map(|a| a.id)
        })
        .unwrap_or(run.attempt))
}

/// One remediator turn, retried automatically after an operational provider failure.
pub(super) fn remediate(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
) -> Result<Outcome> {
    let used = service.remediator_turns(run)?;
    if used >= REMEDIATOR_TURNS {
        let category = if service.consecutive_check_failures(run)? > 0 {
            "check"
        } else {
            "review"
        };
        return Ok(Outcome::FinalFailure(
            category,
            format!(
                "{REMEDIATION_EXHAUSTED} after {REMEDIATOR_TURNS} remediator turns. Work and evidence are retained.\n{}",
                service
                    .progress(run)?
                    .map(|p| p.context)
                    .unwrap_or_default()
            ),
        ));
    }
    let failed = taken_over(service, run)?;
    backoff::bounded(
        service,
        run,
        ctx,
        Notice {
            failed: "Remediator failed",
            retained: "same attempt, evidence retained",
        },
        operational_failure,
        |service, ctx| remediate_once(service, run, ctx, failed, used + 1),
    )
}

fn remediate_once(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    failed: i64,
    turn: i64,
) -> Result<Outcome> {
    let (evidence, notes) = evidence(service, run, ctx, failed, turn)?;
    let packet = crate::scratch::Scratch::new(&ctx.paths.state.join("review-packets"))?;
    let before = ctx.workspace.fingerprint(&ctx.scratch_root())?;
    let evidence = service.review_bundle(
        failed,
        &ctx.paths.state,
        packet.path(),
        &before,
        &evidence,
        false,
    )?;
    let evidence = format!(
        "{evidence}{notes}\nRead/search with '{}' evidence FILE --offset 0 --limit 4096 [--search TEXT]; follow next_offset.\n",
        ctx.paths.executable.display()
    );
    let (step, stream, outcome) = remediation_turn(
        service,
        run,
        ctx,
        ("remediator", "Remediation"),
        (
            agent::judge_prompt(run, &evidence, &ctx.paths.executable, &ctx.workspace.root)?,
            agent::judge_schema(),
            TemplateHash::of_turn(prompt::Turn::Judge, &run.effective_category()),
        ),
        Access::Write,
        false,
    )?;
    if let Some(outcome) = outcome {
        return Ok(outcome);
    }
    if !stream.completed || stream.failed {
        let message = "Remediator ended without a complete turn".to_owned();
        service.finish_step(&step, false, &message)?;
        return Ok(Outcome::Failed("protocol", message));
    }
    let reply = match agent::parse_remediation(stream.last_message.as_deref().unwrap_or("")) {
        Ok(reply) => reply,
        Err(e) => {
            service.finish_step(&step, false, &e.to_string())?;
            return Ok(Outcome::Failed("protocol", e.to_string()));
        }
    };
    let judgment = reply.judgment;
    // An acceptance covers the tree the remediator read. If its turn changed the tree, the
    // change is a fix and the supervisor checks it like one.
    let judgment = match judgment {
        agent::Judgment::Accept { reason }
            if ctx.workspace.fingerprint(&ctx.scratch_root())? != before =>
        {
            agent::Judgment::Fixed {
                summary: "The worktree changed during the remediator's turn".into(),
                reason,
            }
        }
        other => other,
    };
    let mut summary = describe(&judgment);
    for finding in &reply.deferred {
        let filed = super::turn::file(service, run, "remediator", Some(finding), &finding.title)?;
        summary.push_str(&format!("\nDeferred: {} ({filed})", finding.title.trim()));
    }
    Ok(match judgment {
        // Asking the owner is the turn's decision: it completed, and is kept apart from the
        // turns the remediator's budget counts.
        agent::Judgment::Ask { question, reason } => {
            service.finish_remediator_question(&step, &summary, &question)?;
            Outcome::Question(Box::new(Escalation::new(
                "remediator",
                role_model(run, "remediation"),
                &reason,
                &question,
            )))
        }
        agent::Judgment::Revise { .. } | agent::Judgment::Insert { .. } => {
            service.finish_step(&step, true, &summary)?;
            Outcome::Replanned(judgment)
        }
        agent::Judgment::Repair { ref plan, .. } => {
            service.finish_step(&step, true, &format!("{summary}\nRepair plan:\n{plan}"))?;
            Outcome::Remediated(judgment)
        }
        agent::Judgment::Accept { .. } | agent::Judgment::Fixed { .. } => {
            service.finish_step(&step, true, &summary)?;
            Outcome::Remediated(judgment)
        }
    })
}

/// What a remediation turn is asked: its prompt, the response schema and the template the
/// prompt was built from.
pub(super) type Request = (String, serde_json::Value, TemplateHash);

/// Run a read-only remediation turn using the configured provider.
pub(super) fn read_only_turn(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    scope: (&str, &str),
    request: Request,
) -> Result<(Step, provider::Stream, Option<Outcome>)> {
    remediation_turn(service, run, ctx, scope, request, Access::ReadOnly, false)
}

/// Dependency decisions carry their own fresh evidence and discussion. A broken
/// provider session must not make a later decision fail on the same session.
pub(super) fn dependency_turn(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    request: Request,
) -> Result<(Step, provider::Stream, Option<Outcome>)> {
    remediation_turn(
        service,
        run,
        ctx,
        ("dependency-remediator", "Resolving dependency"),
        request,
        Access::ReadOnly,
        true,
    )
}

/// One turn of the remediation model in its own session `scope`. Only the remediator writes.
/// A brief changed during the turn resumes that session until a reply read the latest one.
fn remediation_turn(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    (scope, label): (&str, &str),
    (asked, schema, template): Request,
    access: Access,
    mut independent: bool,
) -> Result<(Step, provider::Stream, Option<Outcome>)> {
    let model = role_model(run, "remediation")
        .ok_or_else(|| Error::Conflict("Configure the remediation provider and model".into()))?;
    let provider = Provider::of(model)?;
    let network = access == Access::Write && service.agent_network()?;
    if access == Access::Write {
        provider.writable_network(network)?;
    }
    let scope = format!("{}#{scope}", provider.auth_scope()?);
    let notice = format!(
        "{label}: {}/{}{}",
        model.provider,
        model.model,
        if access == Access::ReadOnly {
            " · read-only"
        } else {
            ""
        }
    );
    let mut rebriefed = false;
    loop {
        super::brief::catch_up(service, run, ctx);
        let step = if independent {
            service.start_independent_step(run, "remediation", model, &scope, &template)?
        } else {
            service.start_ai_step(run, "remediation", model, &scope, false, &template)?
        };
        let mut stream = provider::Stream::new(provider);
        if let ControlFlow::Break(outcome) = producer_notice(service, run, ctx, &notice)? {
            return Ok((step, stream, Some(outcome)));
        }
        let mut prompt = asked.clone();
        if let Some(notice) = super::knowledge::task_guidance(
            service,
            run,
            crate::application::knowledge::Audience::Remediation,
            &mut prompt,
        )? && let ControlFlow::Break(outcome) = producer_notice(service, run, ctx, &notice)?
        {
            return Ok((step, stream, Some(outcome)));
        }
        prompt.push_str(&service.brief_prompt(run.task, step.brief)?);
        if rebriefed {
            prompt.push_str(super::brief::CONTINUE);
        }
        let launch = provider.launch(
            model,
            step.provider_session.as_deref(),
            access,
            network,
            &schema,
            prompt,
        );
        let mut invocation = provider_invocation(
            provider,
            launch,
            access,
            &ctx.workspace.root,
            ctx.paths,
            ctx.scratch_root(),
            ctx.workspace.worker_lock.clone(),
        )?;
        invocation.callback = (access == Access::Write).then(|| callback_capability(run, ctx));
        let outcome = provider_turn(
            service,
            run,
            &step,
            ctx,
            &invocation,
            &mut stream,
            "remediation",
        )?;
        rebriefed = match outcome {
            Some(Outcome::Rebriefed) => true,
            Some(_) => false,
            None => super::brief::overtaken(service, run, ctx, &step)?,
        };
        if !rebriefed {
            return Ok((step, stream, outcome));
        }
        independent = false;
    }
}

/// What the remediator reads about attempt `failed`: the recorded evidence, and the notes
/// its prompt carries itself: why it was called and which of its turns this is.
fn evidence(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    failed: i64,
    turn: i64,
) -> Result<(String, String)> {
    let mut evidence = format!(
        "{}\n{}",
        service.attempt_evidence(failed, &ctx.paths.state)?,
        service.failure_decisions(run.task)?,
    );
    let mut notes = String::new();
    if let Some(progress) = service.progress(run)? {
        evidence.push_str(&format!(
            "\nCurrent workflow state: {}\n{}\n",
            progress.label(),
            progress.context
        ));
        notes.push_str(&format!(
            "Workflow state when you were called: {}. The latest evidence is in workflow.txt under 'Current workflow state'.\n",
            progress.label().replace('\n', ". ")
        ));
    }
    notes.push_str(&format!(
        "This is remediator turn {turn} of {REMEDIATOR_TURNS} for this task.{}",
        if turn == REMEDIATOR_TURNS {
            " It is the last: if you can neither accept nor fix the work now, ask the owner one clear question; the task returns to draft with it and later tasks go on."
        } else {
            ""
        }
    ));
    // The final judge's calls on the way here, so a redirect already tried is not repeated.
    notes.push_str(&service.direction_digest(run)?);
    // What is already queued, so a deferred problem is never filed twice.
    notes.push_str(&service.queue_digest(run.task)?);
    Ok((evidence, notes))
}

pub(super) fn describe(judgment: &agent::Judgment) -> String {
    match judgment {
        agent::Judgment::Accept { reason } => format!("Accepted by the remediator: {reason}"),
        agent::Judgment::Fixed { summary, reason } => {
            format!("Fixed by the remediator: {summary}\n{reason}")
        }
        agent::Judgment::Repair { reason, .. } => format!("Repair: {reason}"),
        agent::Judgment::Revise { reason, .. } => {
            format!("Task revised by the remediator: {reason}")
        }
        agent::Judgment::Insert { tasks, reason } => format!(
            "{} prerequisite task(s) inserted by the remediator: {reason}",
            tasks.len()
        ),
        agent::Judgment::Ask { reason, .. } => format!("Owner decision needed: {reason}"),
    }
}

/// Applied once the judged attempt has ended, so ordinary revision and insertion rules hold.
pub(super) fn apply_judgment(
    service: &mut Service,
    run: &Run,
    paths: &Paths,
    workspace: &Workspace,
    judgment: agent::Judgment,
) -> Result<()> {
    let task = service
        .task(run.task)?
        .ok_or_else(|| Error::Conflict("Current task disappeared".into()))?;
    let target = VersionedTask {
        id: task.id,
        version: task.version,
    };
    let ready = service
        .preferences(&paths.config)
        .is_ok_and(|p| p.planner_approval != PlannerApproval::ReviewRequired);
    let judge = Actor {
        kind: ActorKind::Ai,
        name: "remediator".into(),
    };
    match judgment {
        agent::Judgment::Revise {
            title,
            goal,
            criteria,
            models,
            reason,
        } => {
            let mut definition = run.definition.clone();
            if let Some(limit) = definition.attempt_limit {
                let used = task.attempts_used;
                if limit <= used {
                    definition.attempt_limit = Some(used.saturating_add(1));
                }
            }
            definition.title = title;
            definition.goal = goal;
            definition.criteria = criteria;
            remediation::apply_role_models(&mut definition, &models)?;
            service.validate_definition_models(&definition)?;
            service.revise_as(target, &definition, ready, &judge, Some(&reason))?;
        }
        agent::Judgment::Insert { tasks, reason } => {
            let defaults = service.defaults()?;
            let repairs: Vec<_> = tasks
                .iter()
                .map(|t| Definition {
                    title: t.title.clone(),
                    goal: t.goal.clone(),
                    kind: run.definition.kind,
                    category: run.definition.category.clone(),
                    lenses: run.definition.lenses.clone(),
                    criteria: t.criteria.clone(),
                    models: defaults.clone(),
                    attempt_limit: Some(3),
                    timeout_ms: run.definition.timeout_ms,
                    stage_timeout_ms: run.definition.stage_timeout_ms,
                    check_runs: 1,
                })
                .collect();
            if service.attempt_delivery(run)?.stage == Stage::Work {
                remediation::preserve(service, workspace, target)?;
            }
            service.apply_remediation(target, &repairs, &reason, ready)?;
        }
        agent::Judgment::Accept { .. }
        | agent::Judgment::Fixed { .. }
        | agent::Judgment::Repair { .. }
        | agent::Judgment::Ask { .. } => {}
    }
    Ok(())
}
