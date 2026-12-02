//! An execution worker may stop itself to report missing setup. A durable wait needs
//! independent evidence tying that setup to the task.
use super::{
    Context, Outcome,
    backoff::{self, Notice},
    judge::read_only_turn,
    turn::operational_failure,
};
use crate::{
    application::{
        Service,
        execution::{Check, Run},
    },
    storage::Result,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn resolve(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    (phase, workflow): (&str, &str),
    checks: &[Check],
) -> Result<Option<Outcome>> {
    while let Some(dependency) = service.unconfirmed_worker_dependency(run)? {
        if let Some(reason) = dependency.requirement.unsupported_probe() {
            service.decide_worker_dependency(run, dependency.id, false, &reason, Some(&reason))?;
            continue;
        }
        let packet = crate::scratch::Scratch::new(&ctx.paths.state.join("review-packets"))?;
        let tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
        let request = &dependency.requirement;
        let history = service.worker_dependency_history(run, request)?;
        let context = format!(
            "Worker request (a claim to verify): {}\nSupervisor environment observation: {}\nConfigured checks: {}\nEarlier independent decisions for this exact tool in the project (historical evidence only; assess this task separately): {}\nWorkflow phase: {}\n{}\nRecorded owner answers:\n{}",
            serde_json::to_string(request).expect("requirement serialization"),
            dependency.observed.as_deref().unwrap_or("none"),
            serde_json::to_string(if run.runs_checks() { checks } else { &[] })
                .expect("check serialization"),
            serde_json::to_string(&history).expect("dependency history serialization"),
            phase,
            workflow,
            service.answers(run)?,
        );
        let evidence = service.review_bundle(
            run.attempt,
            &ctx.paths.state,
            packet.path(),
            &tree,
            &context,
            false,
        )?;
        let prompt = format!(
            "Independently verify a worker dependency request. You are read-only. Inspect current project files, the original task, and supervisor check evidence. Do not execute project commands or run tests. Confirm only if this exact tool, component or capability is necessary for a mandatory criterion, owner declaration, enabled check, or the authorized repair of a required delivery operation, and the evidence supports that it is missing or inaccessible. If a version was requested, verify that version is necessary. The worker's account of a missing tool alone does not establish necessity. A tool used only by an optional route, a speculative feature or unrelated project is not required. Where the supported workflow can continue without this dependency, dismiss it and give the worker a concrete path forward. Cite authoritative evidence in your reason. Do not turn missing evidence into an owner question.\n\nTask #{}: {}\nGoal: {}\nCriteria: {}\n\n{context}\n{evidence}\nUse '{}' evidence FILE --offset 0 --limit 4096 [--search TEXT] to page or search recorded evidence.\n",
            run.task,
            run.definition.title,
            run.definition.goal,
            serde_json::to_string(&run.definition.criteria).expect("criteria serialization"),
            ctx.paths.executable.display(),
        );
        let schema = json!({
            "type":"object", "additionalProperties":false, "required":["required","reason"],
            "properties":{"required":{"type":"boolean"},"reason":{"type":"string"}}
        });
        let outcome = backoff::bounded(
            service,
            run,
            ctx,
            Notice {
                failed: "Dependency diagnosis failed",
                retained: "worker request and evidence retained",
            },
            operational_failure,
            |service, ctx| judge(service, run, ctx, &prompt, &schema),
        )?;
        let (required, reason, observation) = match outcome {
            Outcome::Passed(reason) => {
                let observation = service.probe_worker_dependency(&dependency, ctx.paths)?;
                if ctx.interrupted(service, run)? {
                    return Ok(Some(Outcome::Paused));
                }
                if let Some(outcome) = ctx.deadline_outcome(run) {
                    return Ok(Some(outcome));
                }
                let reason = if observation.starts_with("OK:") {
                    format!(
                        "{reason} Verified in the worker environment. Continue with the available prerequisite."
                    )
                } else {
                    reason
                };
                (true, reason, Some(observation))
            }
            Outcome::Changes { report, .. } => (false, report, None),
            Outcome::Failed(category @ ("protocol" | "transport" | "environment"), message) => {
                return Ok(Some(Outcome::DiagnosisUnavailable(
                    "Dependency",
                    category,
                    message,
                )));
            }
            other => return Ok(Some(other)),
        };
        let reason = match &request.version {
            Some(version) => format!(
                "{} {}: Requested version {version}. {reason}",
                request.kind, request.item
            ),
            None => format!("{} {}: {reason}", request.kind, request.item),
        };
        service.decide_worker_dependency(
            run,
            dependency.id,
            required,
            &reason,
            observation.as_deref(),
        )?;
        service.note(
            run,
            &format!(
                "Dependency {}: {reason}",
                if required { "confirmed" } else { "dismissed" }
            ),
        )?;
    }
    Ok(service
        .unmet_worker_dependency(run.attempt)?
        .map(Outcome::Dependency))
}

fn judge(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    prompt: &str,
    schema: &Value,
) -> Result<Outcome> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Decision {
        required: bool,
        reason: String,
    }
    let (step, stream, outcome) = read_only_turn(
        service,
        run,
        ctx,
        ("read-only-dependency", "Verifying worker dependency"),
        (prompt.to_owned(), schema.clone()),
    )?;
    if let Some(outcome) = outcome {
        return Ok(outcome);
    }
    if stream.completed
        && !stream.failed
        && let Ok(decision) =
            serde_json::from_str::<Decision>(stream.last_message.as_deref().unwrap_or_default())
        && !decision.reason.trim().is_empty()
    {
        let reason: String = decision.reason.trim().chars().take(2048).collect();
        service.finish_step(&step, true, &reason)?;
        return Ok(if decision.required {
            Outcome::Passed(reason)
        } else {
            Outcome::Changes { report: reason }
        });
    }
    let message = "Dependency diagnosis did not return a complete decision";
    service.finish_step(&step, false, message)?;
    Ok(Outcome::Failed("protocol", message.into()))
}
