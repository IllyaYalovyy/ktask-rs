//! The remediation model settles prerequisites before the owner is asked about one.
use super::{Context, Outcome, judge::dependency_turn, ops, process, sandbox, turn::role_model};
use crate::application::prompt::TemplateHash;
use crate::{
    application::{
        Service,
        dependency::{Action, Dependency, Resolution, SETUP_AVAILABLE},
        escalation::Escalation,
        execution::{Check, Run, Step},
        ops::digest,
    },
    storage::{Error, Result},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Decision {
    Met {
        reason: String,
    },
    Relax {
        reason: String,
    },
    DropVersion {
        reason: String,
    },
    Install {
        reason: String,
        command: String,
        verify: String,
    },
    Ask {
        reason: String,
        step: String,
        versions: String,
    },
}

pub(super) fn resolve(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    (phase, workflow): (&str, &str),
    checks: &[Check],
) -> Result<Option<Outcome>> {
    let mut pending = service.unresolved_dependencies(run.task, Some(run.attempt))?;
    if ctx.workspace.setup_problem.is_some() {
        pending.retain(Dependency::is_project_setup);
    }
    if pending.is_empty() {
        return Ok(None);
    }
    // Setup and provider retries must not exhaust the working time. The remediator and
    // setup commands keep their stage limits.
    let active = ctx.active_ms();
    let timing = ctx.started.take().is_some();
    ctx.prior_ms = active;
    let mut diagnosis = run.clone();
    diagnosis.definition.timeout_ms = None;
    let result = resolve_pending(service, &diagnosis, ctx, (phase, workflow), checks, pending);
    if timing {
        ctx.started = Some(Instant::now());
    }
    result
}

fn resolve_pending(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    (phase, workflow): (&str, &str),
    checks: &[Check],
    pending: Vec<Dependency>,
) -> Result<Option<Outcome>> {
    for dependency in pending {
        if ctx.interrupted(service, run)? {
            return Ok(Some(Outcome::Paused));
        }
        let mut observation = if dependency.is_project_setup() {
            dependency.requirement.reproduction.clone()
        } else {
            service.probe_dependency(&dependency, ctx.paths)?
        };
        let baseline = service
            .attempt_base(run.task)?
            .unwrap_or_else(|| "HEAD".into());
        let directions = crate::application::explanation::dependency_setup(
            &ctx.workspace.root,
            &baseline,
            &dependency,
        );
        let history = service.worker_dependency_history(run, &dependency.requirement)?;
        let mut context = format!(
            "Requirement and declarer: {}\nReproduction: {}\nCurrent probe output: {}\nCommitted project setup directions: {}\nAgent network enabled: {}\nEnabled checks: {}\nEarlier independent decisions for this exact tool (historical evidence only): {}\nWorkflow: {phase}\n{workflow}",
            serde_json::to_string(&dependency).expect("requirement serialization"),
            dependency.requirement.reproduction,
            observation,
            directions.as_deref().unwrap_or("none recorded"),
            service.agent_network()?,
            serde_json::to_string(if run.runs_checks() { checks } else { &[] })
                .expect("check serialization"),
            serde_json::to_string(&history).expect("dependency history serialization"),
        );
        // Ops can only agree that the prerequisite the probe found is enough; every other
        // answer needs the remediator.
        let found = if dependency.is_project_setup() {
            observation == SETUP_AVAILABLE
        } else {
            observation.starts_with("OK:") || observation.starts_with("FOUND:")
        };
        if found {
            let case = ops::Case {
                // New probe output is a new case.
                subject: format!("met:{}:{}", dependency.id, digest(&observation)),
                settlement: ops::Settlement::Met,
                evidence: &context,
            };
            match ops::first(service, run, ctx, &case)? {
                ops::Ruling::Settled(evidence) => {
                    let decision = Decision::Met {
                        reason: format!("Ops: {evidence}"),
                    };
                    let decided = apply(service, run, ctx, &dependency, &observation, decision)?;
                    service.decide_dependency(
                        run,
                        &dependency,
                        Resolution {
                            action: decided.action,
                            message: &decided.message,
                            observation: &observation,
                            // Ops' own record and Activity name it; it posts no reply.
                            model: None,
                        },
                    )?;
                    if decided.needs_owner() {
                        return Ok(Some(ask(run, &dependency, decided)));
                    }
                    service.note(run, &decided.message)?;
                    continue;
                }
                ops::Ruling::PassOn(reading) => {
                    context.push_str(&ops::reading(reading.as_deref()));
                }
            }
        }
        let packet = crate::scratch::Scratch::new(&ctx.paths.state.join("review-packets"))?;
        let tree = if ctx.workspace.setup_problem.is_some() {
            String::new()
        } else {
            ctx.workspace.fingerprint(&ctx.scratch_root())?
        };
        if let Some(before) = &dependency.install_tree
            && let Some(message) = install_changes(ctx, before, &tree)
        {
            context.push_str(&format!("\nPrevious installation: {message}"));
        }
        let evidence = service.review_bundle(
            run.attempt,
            &ctx.paths.state,
            packet.path(),
            &tree,
            &context,
            false,
        )?;
        let mut discussion = String::new();
        for topic in service.discussion(run.task)? {
            topic.write_transcript(&mut discussion, str::to_owned, "");
        }
        let prompt = format!(
            "{INSTRUCTIONS}\n{}\n\nTask #{}: {}\nGoal: {}\nCriteria: {}\n\n{context}\n\nTask discussion (including owner updates):\n{discussion}\n{evidence}\nRead recorded evidence with '{}' evidence FILE --offset 0 --limit 4096 [--search TEXT].",
            crate::application::prompt::VERSION_REQUIREMENT,
            run.task,
            run.definition.title,
            run.definition.goal,
            serde_json::to_string(&run.definition.criteria).expect("criteria serialization"),
            ctx.paths.executable.display(),
        );
        let template = TemplateHash::of(&format!(
            "{INSTRUCTIONS}\n{}",
            crate::application::prompt::VERSION_REQUIREMENT
        ));
        let turn = dependency_turn(service, run, ctx, (prompt, schema(), template));
        let mut model = None;
        let mut result_step = None;
        let decided = match turn {
            Ok((step, stream, outcome)) => match outcome {
                Some(Outcome::Failed(category, message)) => {
                    Err(unavailable(&dependency, category, &message))
                }
                Some(other) => return Ok(Some(other)),
                None => {
                    result_step = Some(step);
                    match parse(
                        stream.last_message.as_deref(),
                        stream.completed && !stream.failed,
                    ) {
                        Ok(decision) => {
                            model = role_model(run, "remediation");
                            if matches!(decision, Decision::DropVersion { .. })
                                && dependency.requirement.version.is_some()
                                && !dependency.version_dropped
                            {
                                observation = service.probe_dependency_with_version(
                                    &dependency,
                                    ctx.paths,
                                    false,
                                )?;
                            }
                            Ok(apply(
                                service,
                                run,
                                ctx,
                                &dependency,
                                &observation,
                                decision,
                            )?)
                        }
                        Err(message) => Err(unavailable(&dependency, "protocol", &message)),
                    }
                }
            },
            Err(error @ (Error::Capacity(_) | Error::Breach(_))) => return Err(error),
            Err(error) => Err(unavailable(&dependency, "environment", &error.to_string())),
        };
        if ctx.interrupted(service, run)? {
            return Ok(Some(Outcome::Paused));
        }
        let decided = match decided {
            Ok(decided) => decided,
            Err(unavailable) => {
                if let Some(step) = result_step {
                    service.finish_step(&step, false, &unavailable.1)?;
                }
                // A broken project setup stops every task: its owner action is the question.
                // Any other missing decision is the provider's failure, not the owner's.
                return Ok(Some(if dependency.is_project_setup() {
                    ask(run, &dependency, failure(&dependency, &unavailable.1))
                } else {
                    Outcome::DiagnosisUnavailable("Dependency", unavailable.0, unavailable.1)
                }));
            }
        };
        service.decide_dependency(
            run,
            &dependency,
            Resolution {
                action: decided.action,
                message: &decided.message,
                observation: &observation,
                model,
            },
        )?;
        if let Some(step) = result_step {
            finish(service, step, &decided)?;
        }
        if decided.needs_owner() {
            return Ok(Some(ask(run, &dependency, decided)));
        }
        service.note(run, &decided.message)?;
    }
    Ok(None)
}

/// What the remediator's decision came to, and the step it asks of the owner.
struct Decided {
    action: Action,
    message: String,
    step: Option<String>,
}

impl Decided {
    fn new(action: Action, message: String) -> Self {
        Self {
            action,
            message,
            step: None,
        }
    }

    fn needs_owner(&self) -> bool {
        matches!(self.action, Action::Wait | Action::Failed)
    }
}

/// A turn that gave no decision: its failure category and message.
fn unavailable(
    dependency: &Dependency,
    category: &'static str,
    message: &str,
) -> (&'static str, String) {
    (category, format!("{}: {message}", display_item(dependency)))
}

/// The one question a prerequisite no agent can provide puts to the owner.
fn ask(run: &Run, dependency: &Dependency, decided: Decided) -> Outcome {
    let question = decided.step.unwrap_or_else(|| {
        if dependency.is_project_setup() {
            let problem = dependency.requirement.reproduction.lines().next();
            format!(
                "Can you fix this project setup problem: {}?",
                problem.unwrap_or_default().trim_end_matches('.')
            )
        } else {
            format!(
                "Can you make {} available, or should the task go ahead without it?",
                display_item(dependency)
            )
        }
    });
    let mut escalation = Escalation::new(
        "remediator",
        role_model(run, "remediation"),
        &decided.message,
        &question,
    );
    escalation.setup_problem = dependency
        .is_project_setup()
        .then(|| dependency.requirement.reproduction.clone());
    Outcome::Question(Box::new(escalation))
}

const INSTRUCTIONS: &str = "Resolve this execution blocker as the task's remediator. Use the fresh machine probe, task, reproduction, declarer, project files, and owner discussion. Read the discussion on every turn, even on a resumed session. A minimum is met by that version or any newer one. Exact and maximum are explicit bounds. The probe reports a known mismatch separately from an unknown version. A mechanical probe is evidence, and a missing probe does not establish that the requirement is unmet. Decide exactly one action:
- met: explain what you observed and why it meets the requirement.
- relax: explain why the whole prerequisite can be dropped and how to continue. This applies to requirements from any declarer.
- drop_version: the project still needs the tool and the installed tool is usable. Explain why the version can be dropped, including legacy requirements marked 'no reason given'. The supervisor checks tool availability without the bound and retains your decision.
- install: provide one noninteractive, repeatable shell command to install the dependency and one verification command. Use only Git-ignored locations inside the project for installation and verification output. The supervisor runs both commands on your behalf, without privileges, and checks that they leave the Git tree unchanged. The verification must exercise the installed tool or capability in the way the task can use it. Supply project-relative invocation details in the reason. Review any setup script before selecting it. Do not choose this action when it needs writes outside the project or privileges.
- ask: only when no other action can settle it, and the code, History, knowledge, docs and the discussion do not answer it. The task returns to draft with your question while later tasks go on. Give the owner exactly one command or manual step as one sentence, why the task needs it, what you observed, and which versions are acceptable. Respect the recorded bound. Use Any version or Not versioned when the requirement has no bound. Keep the reason, step and version text short enough to read in four terminal lines.
For supervisor-reported project setup, the current observation says whether the underlying admission check now passes. An unresolved mandatory gate, such as a missing configured check or provider, needs an owner action.
Evidence and discussion are context for this decision. Do not change the task, its source, or the host from this turn.";

fn schema() -> Value {
    let variant = |action: &str, fields: &[&str]| {
        let mut properties = serde_json::Map::from_iter([(
            "action".into(),
            json!({"type":"string","enum":[action]}),
        )]);
        for field in fields {
            properties.insert((*field).into(), json!({"type": "string"}));
        }
        json!({"type":"object", "additionalProperties":false,
            "required": properties.keys().collect::<Vec<_>>(), "properties": properties})
    };
    json!({"type":"object", "additionalProperties":false, "required":["decision"], "properties":{
        "decision":{"anyOf":[
            variant("met", &["reason"]), variant("relax", &["reason"]), variant("drop_version", &["reason"]),
            variant("install", &["reason","command","verify"]), variant("ask", &["reason","step","versions"])
        ]}
    }})
}

fn parse(message: Option<&str>, completed: bool) -> std::result::Result<Decision, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        decision: Decision,
    }
    let reply = completed
        .then(|| serde_json::from_str::<Reply>(message.unwrap_or_default()).ok())
        .flatten();
    let Some(Reply { decision }) = reply else {
        return Err("the provider returned no complete decision".into());
    };
    let valid = |text: &str, limit: usize| {
        !text.trim().is_empty() && text.chars().count() <= limit && !text.contains('\0')
    };
    let complete = match &decision {
        Decision::Met { reason }
        | Decision::Relax { reason }
        | Decision::DropVersion { reason } => valid(reason, 1600),
        Decision::Install {
            reason,
            command,
            verify,
        } => valid(reason, 1600) && valid(command, 4000) && valid(verify, 4000),
        Decision::Ask {
            reason,
            step,
            versions,
        } => valid(reason, 1600) && valid(step, 1600) && valid(versions, 200),
    };
    if !complete {
        return Err("the provider returned an incomplete or oversized decision".into());
    }
    Ok(decision)
}

fn apply(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    dependency: &Dependency,
    observation: &str,
    decision: Decision,
) -> Result<Decided> {
    if dependency.is_project_setup()
        && observation != SETUP_AVAILABLE
        && !matches!(decision, Decision::Ask { .. })
    {
        return Ok(failure(
            dependency,
            &format!("the admission check still reports {observation}"),
        ));
    }
    if let Some(before) = &dependency.install_tree {
        let tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
        if let Some(message) = install_changes(ctx, before, &tree) {
            return Ok(Decided::new(Action::Failed, message));
        }
        service.clear_dependency_install(run, dependency.id, before)?;
    }
    let item = display_item(dependency);
    Ok(match decision {
        Decision::Met { .. } if observation.starts_with("VERSION MISMATCH:") => {
            failure(dependency, observation)
        }
        Decision::Met { reason } => {
            Decided::new(Action::Continue, format!("{item} is available. {reason}"))
        }
        Decision::Relax { reason } => Decided::new(
            Action::Dismiss,
            format!("{item} requirement relaxed. {reason}"),
        ),
        Decision::DropVersion { reason }
            if dependency.requirement.version.is_some()
                && !dependency.version_dropped
                && (observation.starts_with("OK:") || observation.starts_with("FOUND:")) =>
        {
            Decided::new(
                Action::DropVersion,
                format!("{item} version dropped. {reason}"),
            )
        }
        Decision::DropVersion { .. } => failure(
            dependency,
            "Dropping a version requires a version bound and a usable tool",
        ),
        Decision::Ask {
            reason,
            step,
            versions,
        } => {
            let versions = dependency.acceptable_versions().unwrap_or(versions);
            Decided {
                action: Action::Wait,
                message: format!("{item}. {reason} Acceptable versions: {versions}"),
                step: Some(step),
            }
        }
        Decision::Install {
            reason,
            command,
            verify,
        } => {
            // A temporary Git index hashes the exact content a checkpoint would
            // stage, including edits to paths that were already dirty.
            let before = ctx.workspace.fingerprint(&ctx.scratch_root())?;
            service.begin_dependency_install(run, dependency.id, &before)?;
            // The verification also makes restarting an interrupted installation safe.
            let verified = run_setup(service, run, ctx, &verify).or_else(|error| {
                if matches!(error, Error::Capacity(_) | Error::Breach(_))
                    || ctx.interrupted(service, run)?
                {
                    return Err(error);
                }
                run_setup(service, run, ctx, &command)?;
                run_setup(service, run, ctx, &verify)
            });
            if let Err(error @ (Error::Capacity(_) | Error::Breach(_))) = verified {
                return Err(error);
            }
            let after = ctx.workspace.fingerprint(&ctx.scratch_root())?;
            if let Some(message) = install_changes(ctx, &before, &after) {
                return Ok(Decided::new(Action::Failed, message));
            }
            service.clear_dependency_install(run, dependency.id, &before)?;
            match verified {
                Ok(output) => Decided::new(
                    Action::Continue,
                    format!(
                        "Installed and verified {item} in the project. {reason}\nVerification: {output}"
                    ),
                ),
                Err(error) => failure(
                    dependency,
                    &format!(
                        "project-local installation or verification failed ({error}). Before setup: {observation}"
                    ),
                ),
            }
        }
    })
}

fn install_changes(ctx: &Context<'_>, before: &str, after: &str) -> Option<String> {
    (before != after).then(|| {
        let paths = ctx
            .workspace
            .tree_difference(before, after)
            .unwrap_or_else(|error| format!("Git could not list the paths ({error})"));
        format!(
            "Install changed files Git would commit: {paths}. An install belongs in a Git-ignored location."
        )
    })
}

fn run_setup(service: &Service, run: &Run, ctx: &Context<'_>, command: &str) -> Result<String> {
    let root = &ctx.workspace.root;
    let mut invocation = ctx.invocation(
        PathBuf::from("/bin/sh"),
        vec!["-c".into(), command.into()],
        root.clone(),
    );
    invocation.sandbox = Some(sandbox::Sandbox::for_dependency_install(
        root,
        ctx.paths,
        service.agent_network()?,
    )?);
    invocation.scratch_limits = Some(service.scratch_limits(run.attempt)?);
    let timeout = Duration::from_millis(run.definition.stage_timeout_ms.unwrap_or(300_000) as u64);
    let (code, stdout, stderr) =
        process::capture_readonly_while(&ctx.paths.executable, &invocation, timeout, || {
            Ok(!ctx.interrupted(service, run)? && ctx.deadline_outcome(run).is_none())
        })?;
    let output: String = format!(
        "{} {}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    )
    .trim()
    .chars()
    .take(280)
    .collect();
    if code != 0 {
        return Err(Error::Conflict(format!(
            "setup command exited {code}: {output}"
        )));
    }
    Ok(if output.is_empty() {
        "command exited 0".into()
    } else {
        output
    })
}

fn display_item(dependency: &Dependency) -> &str {
    let requirement = &dependency.requirement;
    if requirement.kind == "executable" {
        Path::new(&requirement.item)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&requirement.item)
    } else {
        &requirement.item
    }
}

fn failure(dependency: &Dependency, message: &str) -> Decided {
    let detail = message
        .lines()
        .next()
        .unwrap_or_default()
        .trim_start_matches("command conflict: ");
    let setup_failed = dependency.is_project_setup();
    let blocker = if setup_failed {
        let problem = dependency
            .requirement
            .reproduction
            .trim_start_matches("command conflict: ");
        problem
            .split_once(". ")
            .map_or(problem, |(first, _)| first)
            .trim_end_matches('.')
            .chars()
            .take(100)
            .collect::<String>()
    } else {
        format!("{} still needs a decision", display_item(dependency))
    };
    let prefix = if setup_failed && detail == blocker {
        String::new()
    } else {
        format!("{blocker}. ")
    };
    let detail: String = detail.chars().take(160).collect();
    Decided::new(
        Action::Failed,
        format!("{prefix}Remediator failed: {detail}"),
    )
}

fn finish(service: &mut Service, step: Step, decided: &Decided) -> Result<()> {
    service.finish_step(
        &step,
        !matches!(decided.action, Action::Failed),
        &decided.message,
    )
}
