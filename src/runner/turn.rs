//! AI turns of the attempt's workers and reviewers: one provider process per turn, its
//! structured assessment recorded as the step's result.
use super::{
    Context, Outcome, agent,
    backoff::{self, Notice},
    brief, callback,
    lens::LensTurn,
    process::Invocation,
    provider::{self, Access, Provider},
    sandbox,
    worker_io::{Finish, execute, producer_notice},
};
use crate::{
    application::{
        Filing, FollowUp, ModelConfig, ROLES, Service,
        direction::Call,
        escalation::Escalation,
        execution::{AssessmentNote, Run, Step},
        knowledge::Audience,
        repair_round,
    },
    instance::Paths,
    storage::Result,
};
use std::{
    ops::ControlFlow,
    path::{Path, PathBuf},
};

/// The worker for one provider turn in `project`. A read-only turn runs in the sandbox, so
/// whatever its provider allows, it cannot change the project or ktask's own records.
pub(crate) fn provider_invocation(
    provider: Provider,
    mut launch: provider::Launch,
    access: Access,
    project: &Path,
    paths: &Paths,
    scratch_root: PathBuf,
    worker_lock: PathBuf,
) -> Result<Invocation> {
    if access == Access::ReadOnly {
        launch.allow_evidence(provider, &paths.executable)?;
    }
    Ok(Invocation {
        env: launch.env,
        prompt: launch.prompt,
        schema: launch.schema_file,
        sandbox: match access {
            Access::ReadOnly => Some(sandbox::Sandbox::for_project(project, paths)?),
            Access::Write => None,
        },
        ..Invocation::new(
            provider.executable()?,
            launch.args,
            project.to_owned(),
            scratch_root,
            worker_lock,
        )
    })
}

/// The model configured for `role`, one of [`ROLES`].
pub(super) fn role_model<'r>(run: &'r Run, role: &str) -> Option<&'r ModelConfig> {
    ROLES
        .iter()
        .position(|candidate| *candidate == role)
        .and_then(|index| run.definition.models[index].as_ref())
}

/// A turn of `role`, retried automatically after an operational provider failure.
pub(super) fn ai(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    role: &'static str,
    evidence: &str,
) -> Result<Outcome> {
    ai_with_notes(service, run, ctx, role, evidence, "")
}

/// A turn of `role` whose prompt also carries `notes`, which it must not have to look up.
pub(super) fn ai_with_notes(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    role: &'static str,
    evidence: &str,
    notes: &str,
) -> Result<Outcome> {
    retry_turn(
        service,
        run,
        ctx,
        Ask {
            role,
            evidence,
            notes,
            nudge: None,
            lens: None,
            supervisor_repair: None,
            preparation_nudge: None,
            rebriefed: false,
        },
    )
}

pub(super) fn supervisor_repair(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    prompt: &str,
) -> Result<Outcome> {
    retry_turn(
        service,
        run,
        ctx,
        Ask {
            role: "repair",
            evidence: prompt,
            notes: "",
            nudge: None,
            lens: None,
            supervisor_repair: Some(prompt),
            preparation_nudge: None,
            rebriefed: false,
        },
    )
}

/// A review turn through one lens, retried like any other after an operational failure.
pub(super) fn ai_lens(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    evidence: &str,
    lens: &LensTurn<'_>,
) -> Result<Outcome> {
    retry_turn(
        service,
        run,
        ctx,
        Ask {
            role: "review",
            evidence,
            notes: "",
            nudge: None,
            lens: Some(lens),
            supervisor_repair: None,
            preparation_nudge: None,
            rebriefed: false,
        },
    )
}

fn retry_turn(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    ask: Ask<'_>,
) -> Result<Outcome> {
    backoff::bounded(
        service,
        run,
        ctx,
        Notice {
            failed: "Provider turn failed",
            retained: "same attempt, work retained",
        },
        operational_failure,
        |service, ctx| ai_turn(service, run, ctx, ask),
    )
}

/// A failure of the provider or its environment, not of the work: retrying may help.
pub(super) fn operational_failure(outcome: &Outcome) -> bool {
    matches!(
        outcome,
        Outcome::Failed("transport" | "protocol" | "environment", _)
    )
}

/// One provider turn. A first `blocked` answer is nudged once in the same session, because
/// permission and sandbox limits are not questions for the owner; only a repeated, genuine
/// product question reaches the owner, and reviewers that still refuse to decide stop the task.
fn ai_turn(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    ask: Ask<'_>,
) -> Result<Outcome> {
    let Ask {
        role,
        nudge,
        lens,
        rebriefed,
        ..
    } = ask;
    let configured = agent::model_role(role);
    let model = role_model(run, configured).expect("preflight models");
    let turn = Turn {
        role: configured,
        model,
        provider: Provider::of(model)?,
    };
    let scope = turn.provider.auth_scope()?;
    // A lens review starts its own session; its nudge and a changed brief continue it.
    let template = agent::template(run, role, nudge.is_some(), lens.map(|l| l.lens));
    brief::catch_up(service, run, ctx);
    let step = match lens.filter(|_| nudge.is_none() && !rebriefed) {
        Some(_) => service.start_independent_step(run, configured, model, &scope, &template)?,
        None => {
            service.start_ai_step(run, configured, model, &scope, nudge.is_some(), &template)?
        }
    };
    let notice = producer_notice(
        service,
        run,
        ctx,
        &format!(
            "{}: {}/{} · {}",
            lens.map_or_else(
                || role.to_owned(),
                |l| format!("{role} ({} lens)", l.lens.name)
            ),
            model.provider,
            model.model,
            if nudge.is_some() {
                "nudge: decide without asking"
            } else if step.provider_session.is_some() {
                "resume session"
            } else {
                "new session"
            }
        ),
    )?;
    let outcome = match notice {
        ControlFlow::Continue(()) => answered_turn(service, run, ctx, &ask, &turn, &step),
        ControlFlow::Break(outcome) => Ok(outcome),
    };
    if lens.is_some() {
        // However it ended, no later turn resumes a lens review's session.
        let closed = service.close_session(&step);
        outcome.and_then(|outcome| closed.map(|()| outcome))
    } else {
        outcome
    }
}

/// What a turn is asked: the role it plays, the evidence it reads, the question it was
/// nudged with and the lens it reviews through.
#[derive(Clone, Copy)]
struct Ask<'a> {
    role: &'static str,
    evidence: &'a str,
    /// What the turn must read in its prompt itself, not in the evidence packet.
    notes: &'a str,
    nudge: Option<&'a str>,
    lens: Option<&'a LensTurn<'a>>,
    supervisor_repair: Option<&'a str>,
    preparation_nudge: Option<&'a str>,
    /// The brief changed during the turn before this one, which it continues.
    rebriefed: bool,
}

/// The provider process and the recorded verdict of a turn whose step has started.
fn answered_turn(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    ask: &Ask<'_>,
    turn: &Turn<'_>,
    step: &Step,
) -> Result<Outcome> {
    let Ask {
        role,
        evidence,
        notes,
        nudge,
        lens,
        ..
    } = *ask;
    let configured = turn.role;
    let notes = format!(
        "{notes}{}{}",
        dropped_digest(service, run, role)?,
        queue_notes(service, run, role)?
    );
    let packet = crate::scratch::Scratch::new(&ctx.paths.state.join("review-packets"))?;
    let tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
    let preparation_origin = if ask.supervisor_repair.is_some() {
        super::delivery::preparation_repair_origin(service, run, ctx, &tree, ask.preparation_nudge)?
    } else {
        None
    };
    let check_review = matches!(role, "review" | "validation") && run.runs_checks();
    let packet_context = service.review_bundle(
        run.attempt,
        &ctx.paths.state,
        packet.path(),
        &tree,
        evidence,
        check_review,
    )?;
    let packet_context = format!(
        "{packet_context}{notes}\nRead/search evidence: '{}' evidence FILE --offset 0 --limit 4096 [--search TEXT]. Use next_offset until eof. This command works in the read-only sandbox.\n",
        ctx.paths.executable.display()
    );
    let prompt = match (nudge, lens) {
        (Some(question), _) if check_review => {
            format!("{}\n{packet_context}", agent::nudge(role, question))
        }
        (Some(question), _) => agent::nudge(role, question),
        (None, Some(lens)) => agent::lens_prompt(run, lens.lens, &packet_context)?,
        (None, None) => agent::prompt(
            run,
            role,
            &packet_context,
            &ctx.paths.executable,
            &ctx.workspace.root,
            service.scratch_limits(run.attempt)?,
        )?,
    };
    let settled = if matches!(role, "execution" | "repair") {
        service.settled_worker_dependencies(run)?
    } else {
        String::new()
    };
    let prompt = if settled.is_empty() {
        prompt
    } else {
        format!(
            "{prompt}\nIndependent dependency findings for this task. Continue within the full original scope using the supported path and verified prerequisites. Do not resubmit unchanged requests as blockers or owner questions.\n{settled}"
        )
    };
    let mut stream = provider::Stream::new(turn.provider);
    let mut prompt = prompt;
    if role == "repair" && service.check_repair_in_progress(step)? {
        prompt.push('\n');
        prompt.push_str(crate::application::prompt::CHECK_REPAIR_SUMMARY);
    }
    let audience = Audience::parse(configured).expect("configured task role");
    if let Some(notice) = super::knowledge::task_guidance(service, run, audience, &mut prompt)?
        && let ControlFlow::Break(outcome) = producer_notice(service, run, ctx, &notice)?
    {
        return Ok(outcome);
    }
    prompt.push_str(&service.brief_prompt(run.task, step.brief)?);
    if ask.rebriefed {
        prompt.push_str(brief::CONTINUE);
    }
    if configured == "execution" {
        prompt.push_str(&service.discussion_transcript(run.task)?);
    }
    let invocation = turn.invocation(service, run, ctx, step, prompt)?;
    let stopped = provider_turn(
        service,
        run,
        step,
        ctx,
        &invocation,
        &mut stream,
        configured,
    )?;
    let rebriefed = match stopped {
        Some(Outcome::Rebriefed) => true,
        Some(outcome) => return Ok(outcome),
        None => false,
    };
    let preparation_tree = match preparation_origin {
        Some(origin) => super::delivery::preparation_repair_result(service, run, ctx, &origin)?,
        None => None,
    };
    if rebriefed || brief::overtaken(service, run, ctx, step)? {
        // A worker or lens goes on in its session at once; a reviewer or the final judge is
        // asked again by the workflow, which first settles what the new brief reopens.
        if matches!(role, "review" | "validation") && lens.is_none() {
            return Ok(Outcome::Rebriefed);
        }
        return ai_turn(
            service,
            run,
            ctx,
            Ask {
                nudge: None,
                preparation_nudge: preparation_tree.as_deref(),
                rebriefed: true,
                ..*ask
            },
        );
    }
    let assessment = match agent::assessment(&stream, run.definition.criteria.len()) {
        Ok(a) => a,
        Err(e) => {
            service.finish_step(step, false, &e.to_string())?;
            return Ok(Outcome::Failed("protocol", e.to_string()));
        }
    };
    // Every final-judge verdict says whether the work is getting closer to done.
    if role == "validation" && assessment.outcome != "blocked" && assessment.direction.is_none() {
        let message = "The final judge gave no direction call".to_owned();
        service.finish_step(step, false, &message)?;
        return Ok(Outcome::Failed("protocol", message));
    }
    if assessment.outcome == "blocked" {
        service.finish_assessment(step, false, &assessment.summary, None)?;
        let question = assessment.question.expect("validated");
        if nudge.is_none() {
            return ai_turn(
                service,
                run,
                ctx,
                Ask {
                    nudge: Some(&question),
                    preparation_nudge: preparation_tree.as_deref(),
                    ..*ask
                },
            );
        }
        if matches!(role, "review" | "validation") {
            return Ok(Outcome::Failed(
                "protocol",
                format!("{role} asked instead of deciding from the evidence: {question}"),
            ));
        }
        return Ok(Outcome::WorkerQuestion(question));
    }
    let Some(lens) = lens else {
        let receipt = preparation_tree
            .as_deref()
            .filter(|_| assessment.outcome == "complete");
        return record_assessment(service, run, step, ask, assessment, receipt);
    };
    let review = lens.review(step, &assessment);
    let outcome = record_assessment(service, run, step, ask, assessment, None)?;
    service.record_lens_review(run, lens.tree, &review)?;
    Ok(outcome)
}

/// Who answers a turn: the configured role and its model.
struct Turn<'r> {
    role: &'static str,
    model: &'r ModelConfig,
    provider: Provider,
}

impl Turn<'_> {
    /// The provider process for this turn: only execution writes, with the callback
    /// capability.
    fn invocation(
        &self,
        service: &Service,
        run: &Run,
        ctx: &Context<'_>,
        step: &Step,
        prompt: String,
    ) -> Result<Invocation> {
        let access = Access::for_role(self.role);
        let network = access == Access::Write && service.agent_network()?;
        if access == Access::Write {
            self.provider.writable_network(network)?;
        }
        let launch = self.provider.launch(
            self.model,
            step.provider_session.as_deref(),
            access,
            network,
            &agent::schema(),
            prompt,
        );
        let mut invocation = provider_invocation(
            self.provider,
            launch,
            access,
            &ctx.workspace.root,
            ctx.paths,
            ctx.scratch_root(),
            ctx.workspace.worker_lock.clone(),
        )?;
        invocation.callback = (access == Access::Write).then(|| callback_capability(run, ctx));
        Ok(invocation)
    }
}

/// What lets a writing turn of `run` reach the supervisor's callbacks.
pub(super) fn callback_capability(run: &Run, ctx: &Context<'_>) -> callback::Capability {
    callback::Capability {
        project: ctx.workspace.root.clone(),
        state: ctx.paths.state.clone(),
        task: run.task,
        attempt: run.attempt,
        token: run.token.clone(),
    }
}

/// Files one finding as its own draft for the owner and says where it went. A finding
/// its author could not state as a task stays in this task's record and is not filed.
pub(super) fn file(
    service: &mut Service,
    run: &Run,
    by: &str,
    finding: Option<&FollowUp>,
    named: &str,
) -> Result<String> {
    let filed = match finding.map(|finding| service.file_finding(run, by, finding)) {
        None => "not filed: no task was written for it".to_owned(),
        Some(filing) => match filing? {
            Filing::Filed(id) => format!("filed as draft #{id} at the end of the queue"),
            Filing::Queued(id) => format!("already queued as #{id}"),
            Filing::Unstated => {
                "not filed: no one-line problem with its place, impact and options".to_owned()
            }
        },
    };
    let named = named.trim().lines().next().unwrap_or_default();
    service.note(run, &format!("Finding {filed}: {named}"))?;
    Ok(filed)
}

/// The queue, for the turns that file a follow-up or check one: the repairing worker, the
/// reviewers and the final judge. Empty for any other role.
fn queue_notes(service: &Service, run: &Run, role: &str) -> Result<String> {
    if !matches!(role, "repair" | "review" | "validation") {
        return Ok(String::new());
    }
    service.queue_digest(run.task)
}

/// What the final judge already threw away in this task, for the reviewers and the judge
/// of every later round, attempt and restart. Empty for any other role.
fn dropped_digest(service: &Service, run: &Run, role: &str) -> Result<String> {
    if !matches!(role, "review" | "validation") {
        return Ok(String::new());
    }
    let dropped = service.dropped_findings(run.task)?;
    Ok(if dropped.is_empty() {
        String::new()
    } else {
        format!(
            "\nFindings the final judge already dropped for this task (a finding raised again without new evidence is dropped again and costs no round):\n- {}",
            dropped.join("\n- ")
        )
    })
}

/// A finding the final judge raises again unchanged after dropping it has no new evidence.
fn drop_reraised(service: &Service, run: &Run, assessment: &mut agent::Assessment) -> Result<()> {
    let dropped = service.dropped_findings(run.task)?;
    for finding in &mut assessment.findings {
        let line = finding
            .description
            .lines()
            .next()
            .unwrap_or_default()
            .trim();
        if finding.severity != agent::Severity::Dropped && dropped.iter().any(|d| d == line) {
            finding.severity = agent::Severity::Dropped;
            finding.task = None;
            service.note(
                run,
                &format!("Finding raised again without new evidence, dropped: {line}"),
            )?;
        }
    }
    Ok(())
}

/// Records a decided assessment: criteria, findings and whether the work needs another round.
fn record_assessment(
    service: &mut Service,
    run: &Run,
    step: &Step,
    ask: &Ask<'_>,
    mut assessment: agent::Assessment,
    preparation_tree: Option<&str>,
) -> Result<Outcome> {
    let role = ask.role;
    if role == "validation" {
        drop_reraised(service, run, &mut assessment)?;
    }
    let lens = ask.lens.map(|turn| turn.lens);
    // The final judge's call; a call that is not improving blocks like a critical finding.
    let direction = match (role, &assessment.direction) {
        ("validation", Some(direction)) => Some(direction.stored()?),
        _ => None,
    };
    let redirected = direction
        .as_ref()
        .is_some_and(|d| d.call != Call::Improving);
    let critical = assessment.criteria.iter().any(|c| !c.passed)
        || assessment
            .findings
            .iter()
            .any(|f| f.severity == agent::Severity::Critical)
        || assessment.outcome == "failed"
        || redirected;
    // Minor, deferred and dropped findings are recorded with the accepted result; only
    // critical ones cost a round. A worker's self-assessment never does: the supervisor's checks and the
    // independent judges are the gate, and the worker leaves the full check to the supervisor.
    let needs_work = critical && !matches!(role, "execution" | "repair");
    for criterion in &assessment.criteria {
        service.criterion(
            run,
            step,
            criterion.ordinal,
            criterion.passed,
            &criterion.evidence,
        )?;
    }
    let mut summary = match lens {
        Some(lens) => format!("{} lens: {}", lens.name, assessment.summary),
        None => assessment.summary.clone(),
    };
    let accepted = role == "validation" && !needs_work;
    if let Some(direction) = &direction {
        summary.push_str(&direction.report_section());
    }
    for finding in &assessment.findings {
        let severity = match finding.severity {
            agent::Severity::Critical => "Critical",
            agent::Severity::Minor => "Minor",
            agent::Severity::Deferred => "Deferred",
            agent::Severity::Dropped => "Dropped",
        };
        summary.push_str(&format!("\n{severity}: {}", finding.description));
        // Only the final judge files, and each finding is a draft of its own for the owner:
        // an out-of-scope finding of any round, a minor one of the verdict that accepts.
        let files = match finding.severity {
            agent::Severity::Critical => false,
            agent::Severity::Minor => accepted,
            agent::Severity::Deferred => role == "validation",
            agent::Severity::Dropped => false,
        };
        if files {
            let named = finding
                .task
                .as_ref()
                .map_or(finding.description.as_str(), |task| task.title.as_str());
            let filed = file(service, run, "final judge", finding.task.as_ref(), named)?;
            summary.push_str(&format!(" ({filed})"));
        }
    }
    // A worker can refer an unrelated repair failure.
    let not_caused = assessment.outcome == agent::NOT_CAUSED
        && role == "repair"
        && ask.supervisor_repair.is_none();
    let claim = assessment.summary.clone();
    if matches!(role, "review" | "validation")
        && let Some(text) = assessment.repair_summary.as_deref()
    {
        assessment.repair_summary = service.verdict_framing(run, step)?.summary(text);
    }
    let repair_summary = if needs_work && role == "review" && lens.is_none() {
        repair_round::CheckFraming::default().select_summary(
            assessment.repair_summary.as_deref(),
            assessment
                .findings
                .iter()
                .filter(|finding| finding.severity == agent::Severity::Critical)
                .map(|finding| finding.description.as_str()),
        )
    } else {
        assessment.filtered_repair_summary()
    };
    if let Some(prompt) = ask.supervisor_repair {
        service.finish_supervisor_repair_assessment(step, prompt, &summary, preparation_tree)?;
    } else {
        let round = service.progress(run)?.map_or(0, |progress| progress.round);
        let note = match (role, &direction) {
            ("repair", _) if !not_caused => Some(AssessmentNote::Repair {
                claim: &claim,
                summary: assessment.repair_summary.as_deref(),
            }),
            ("review", _) if needs_work => repair_summary.as_deref().map(AssessmentNote::Review),
            (_, Some(direction)) => Some(AssessmentNote::Direction { round, direction }),
            _ => None,
        };
        service.finish_assessment(step, needs_work, &summary, note)?;
    }
    // What was thrown away is recorded in the step's summary and shown to later reviewers;
    // the report that goes on to the worker and the judge carries only what stands.
    assessment
        .findings
        .retain(|finding| finding.severity != agent::Severity::Dropped);
    let report = serde_json::json!({
        "task_id": run.task, "attempt_id": run.attempt,
        "step_id": step.id, "role": role, "assessment": assessment,
    })
    .to_string();
    if let Some(direction) = direction
        && let Some(question) = direction.question
    {
        return Ok(Outcome::Question(Box::new(Escalation::new(
            "final judge",
            role_model(run, "validation"),
            &direction.evidence,
            &question,
        ))));
    }
    Ok(if not_caused {
        Outcome::NotCaused(claim)
    } else if needs_work {
        Outcome::Changes { report }
    } else {
        Outcome::Passed(report)
    })
}

/// One provider process for an AI step, under the stage limit. None means the provider
/// exited cleanly and `stream` holds its reply; otherwise the outcome says why not, and a
/// failed step is already recorded. Pause and limit waits leave the step to the attempt.
pub(super) fn provider_turn(
    service: &mut Service,
    run: &Run,
    step: &Step,
    ctx: &mut Context<'_>,
    spec: &Invocation,
    stream: &mut provider::Stream,
    role: &str,
) -> Result<Option<Outcome>> {
    let timeout = run.definition.stage_timeout_ms;
    let finish = execute(
        service,
        run,
        step,
        ctx,
        spec,
        timeout,
        Some((&mut *stream, role)),
    )?;
    if spec.callback.is_some()
        && let Some(reason) = service.pending_dependency(run.attempt)?
    {
        service.interrupt_step(step, &reason)?;
        return Ok(Some(Outcome::Dependency));
    }
    let outcome = match finish {
        Finish::Exited(_) if stream.rate_limited => Outcome::RateLimit(stream.reset_at_ms),
        Finish::Exited(code) if (code != 0 || stream.failed) && stream.login_failed() => {
            let question = login_question(stream, role);
            service.finish_step(step, false, &question.concern)?;
            return Ok(Some(Outcome::Question(Box::new(question))));
        }
        Finish::Exited(0) if stream.configuration_error.is_none() => return Ok(None),
        Finish::Exited(code) => exit_failure(run, stream, role, code),
        Finish::Stopped(outcome) => outcome,
    };
    match &outcome {
        Outcome::Failed(_, message) => service.finish_step(step, false, message)?,
        Outcome::Rebriefed => service.interrupt_step(step, brief::REBRIEFED)?,
        _ => {}
    }
    Ok(Some(outcome))
}

/// An expired or rejected login stops every task that uses the provider: no other turn can
/// fix it, so ktask asks the owner to sign in again as a project setup question.
fn login_question(stream: &provider::Stream, role: &str) -> Escalation {
    let provider = stream.provider;
    let error = stream
        .error_summary()
        .unwrap_or_else(|| "the provider rejected its login".into());
    let mut question = Escalation::new(
        "ktask",
        None,
        format!(
            "{} rejected the {role} turn's login: {error}\nEvery task that uses {} fails the same way, so the queue waits for this reply instead of spending attempts or remediator turns.",
            provider.label(),
            provider.label(),
        ),
        format!(
            "Can you sign in to {} again (run {}) and reply here?",
            provider.label(),
            provider.login_command()
        ),
    );
    question.setup_problem = Some(provider.login_problem());
    question
}

/// Why a provider that exited with `code` produced no usable turn.
fn exit_failure(run: &Run, stream: &provider::Stream, role: &str, code: i32) -> Outcome {
    let provider = stream.provider.label();
    match &stream.configuration_error {
        Some((setting, detail)) => Outcome::Failed(
            "configuration",
            format!(
                "{role} {setting} rejected by {provider} for {} (exit {code}): {detail}. Fix the {setting} setting before retrying",
                role_model(run, role)
                    .map(|model| format!("{}/{}", model.provider, model.model))
                    .unwrap_or_else(|| "configured model".into()),
            ),
        ),
        None => Outcome::Failed(
            "transport",
            match stream.error_summary() {
                Some(error) => format!("{provider} exited {code}: {error}"),
                None => {
                    format!("{provider} exited {code} without an error message; see stored output")
                }
            },
        ),
    }
}
