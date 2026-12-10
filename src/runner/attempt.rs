//! One attempt of the current task: begun on a verified workspace, driven through its
//! workflow and Git delivery, and settled into what the queue does next.
use super::{
    Context, Outcome, Workspace, backoff, control, cycle, delivery, holds_own_work, judge,
    maintenance, record_pause, resource_limit, worker_io::producer_notice, workspace,
};
use crate::{
    application::{
        Definition, Service, Task,
        delivery::Stage,
        escalation::Escalation,
        execution::{ObserverHandoff, ObserverStop, Run},
        now_ms, require,
        stop::unresolvable,
    },
    instance::Paths,
    storage::{Error, Result},
};
use std::{
    ops::ControlFlow,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// What every attempt of one supervisor run shares.
pub(super) struct Launch<'a> {
    pub(super) paths: &'a Paths,
    pub(super) workspace: &'a Workspace,
    pub(super) stop: &'a Arc<AtomicBool>,
    pub(super) fixture_active_clock: bool,
}

/// What the queue does once an attempt has settled.
pub(super) enum Then {
    /// Go on with the current task, whichever it now is.
    Continue,
    /// Go on, opening the next attempt with the supervisor's own repair.
    Repair,
    /// End the run with this message.
    Return(String),
}

/// A begun attempt, owned by this supervisor.
pub(super) struct Begun {
    run: Run,
    opening: cycle::Opening,
    maintain_cache: bool,
    /// The control cursor the attempt resumes from.
    cursor: i64,
    has_git: bool,
    resumed: bool,
}

/// Starts the task's next attempt, or resumes its live one, from `opening`.
pub(super) fn begin(
    service: &mut Service,
    workspace: &Workspace,
    task: &Task,
    opening: cycle::Opening,
    clean: bool,
) -> Result<Begun> {
    let base = if workspace.setup_problem.is_none() {
        let base = workspace.head()?;
        require_own_work(service, workspace, task, opening, &base, clean)?;
        Some(base)
    } else {
        None
    };
    let maintain_cache = matches!(opening, cycle::Opening::Fresh { .. })
        && task.attempts.is_empty()
        && !service.inherits_delivery_handoff(task.id)?;
    let token = format!("{}:{}:{}", service.project_id, std::process::id(), now_ms());
    let resumed = matches!(task.status.as_str(), "paused" | "waiting");
    let cursor = if resumed {
        service.pause_cursor(task.attempts.last().expect("live attempt").id)?
    } else {
        0
    };
    let run = service.begin_loaded_run(
        task,
        &token,
        base.as_deref(),
        opening != cycle::Opening::Repair,
    )?;
    Ok(Begun {
        run,
        opening,
        maintain_cache: maintain_cache && base.is_some(),
        cursor,
        has_git: base.is_some(),
        resumed,
    })
}

/// A fresh Run of a Pending task owns no uncommitted work: Stop stashed it. Only a Retry,
/// Resume or repair may carry the task's own edits into the attempt.
fn require_own_work(
    service: &Service,
    workspace: &Workspace,
    task: &Task,
    opening: cycle::Opening,
    base: &str,
    clean: bool,
) -> Result<()> {
    let own_work = !matches!(opening, cycle::Opening::Fresh { .. })
        || holds_own_work(task)
        || service.inherits_delivery_handoff(task.id)?;
    require(
        clean
            || own_work
                && (service.pending_delivery_handoff(task.id)?
                    || workspace::retains_work_from(
                        &workspace.root,
                        service.attempt_base(task.id)?.as_deref(),
                        base,
                    )?
                    || service
                        .current_delivery_stage(task.id)?
                        .is_some_and(|s| s != Stage::Work)),
        "Workspace has uncommitted work from outside this task; commit or preserve it before switching tasks",
    )
}

/// Pins where the attempt delivers: a handed-over delivery, else the current settings.
pub(super) fn pin_delivery(service: &mut Service, workspace: &Workspace, run: &Run) -> Result<()> {
    if service.attempt_delivery(run).is_ok() {
        return Ok(());
    }
    let config = service.delivery_config()?;
    let destination = if config.mode == "local" {
        String::new()
    } else {
        crate::application::require(
            !config.remote.is_empty() && !config.base_branch.is_empty(),
            "Delivery destination is unresolved. Set it with ktask delivery --remote REMOTE --base BRANCH",
        )?;
        workspace::git(
            &workspace.root,
            &["remote", "get-url", "--push", &config.remote],
        )?
    };
    let branch = if config.mode == "pr" {
        Some(service.delivery_branch(&config)?)
    } else {
        None
    };
    recover_checkpoint_handoff(service, workspace, run.task)?;
    if service.claim_delivery_handoff(run, &config, branch.as_deref(), &destination)? {
        return Ok(());
    }
    service.ensure_attempt_delivery(run, &config, branch.as_deref(), &destination)?;
    Ok(())
}

/// Stop/Run and Restart both pass through this handoff. A checkpoint intent is not a
/// commit: only a clean, matching task commit with the verified tree can be inherited.
fn recover_checkpoint_handoff(
    service: &mut Service,
    workspace: &Workspace,
    task: i64,
) -> Result<()> {
    let Some(intent) = service.checkpoint_handoff(task)? else {
        return Ok(());
    };
    let actual = workspace.head()?;
    let expected = &intent.expected_head;
    let inherited = service.inherited_checkpoint(intent.attempt, expected)?;
    let committed = if actual == *expected {
        inherited
            || workspace::git(&workspace.root, &["log", "-1", "--format=%s"])?
                == format!("ktask: task #{}, attempt #{}", intent.task, intent.attempt)
    } else {
        let subject = workspace::git(&workspace.root, &["log", "-1", "--format=%s"])?;
        if subject == format!("ktask: task #{}, attempt #{}", intent.task, intent.attempt) {
            let tree = workspace::git(&workspace.root, &["rev-parse", "HEAD^{tree}"])?;
            let parent = workspace::git(&workspace.root, &["rev-parse", "HEAD^"])?;
            let previous_parent =
                workspace::git(&workspace.root, &["rev-parse", &format!("{expected}^")]).ok();
            require(
                tree == intent.verified_tree
                    && (parent == *expected || previous_parent.as_deref() == Some(&parent))
                    && workspace.clean()?,
                &format!(
                    "Checkpoint recovery conflict: expected HEAD {expected}; current HEAD {actual}. The apparent checkpoint does not match its recorded proof; inspect it before `ktask restart {task}`"
                ),
            )?;
            true
        } else {
            require(
                !inherited,
                &format!(
                    "Checkpoint recovery conflict: expected inherited checkpoint HEAD {expected}; current HEAD {actual}. The checkpoint remains tracked; inspect newer commits before `ktask restart {task}`"
                ),
            )?;
            let ancestor = workspace::git(&workspace.root, &["merge-base", expected, &actual]).map_err(|_| Error::Conflict(format!(
                "Checkpoint recovery conflict: expected HEAD {expected}; current HEAD {actual}. Restore the intended branch, then run `ktask restart {task}`"
            )))?;
            require(
                ancestor == *expected,
                &format!(
                    "Checkpoint recovery conflict: expected HEAD {expected}; current HEAD {actual}. Restore the intended branch, then run `ktask restart {task}`"
                ),
            )?;
            let subjects = workspace::git(
                &workspace.root,
                &["log", &format!("{expected}..{actual}"), "--format=%s"],
            )?;
            require(
                !subjects.lines().any(|line| {
                    line == format!("ktask: task #{}, attempt #{}", intent.task, intent.attempt)
                }),
                &format!(
                    "Checkpoint recovery conflict: expected HEAD {expected}; current HEAD {actual}. An unpublished checkpoint is below newer commits; inspect the history before `ktask restart {task}`"
                ),
            )?;
            false
        }
    };
    service.resolve_checkpoint_handoff(&intent, task, &actual, committed)
}

/// Drives the begun attempt to its outcome and settles it.
pub(super) fn run(service: &mut Service, launch: &Launch<'_>, begun: Begun) -> Result<Then> {
    let Begun {
        run,
        opening,
        maintain_cache,
        cursor,
        has_git,
        resumed,
    } = begun;
    // A live attempt blocks configuration changes before settings are read or Git mutates.
    let delivery = if has_git {
        pin_delivery(service, launch.workspace, &run)
    } else {
        Ok(())
    };
    if !resumed {
        for warning in service.limit_warnings()? {
            service.note(
                &run,
                &format!("Limit warning: {warning}; raise it in Configuration → Resource limits or with ktask limits"),
            )?;
        }
    }
    let mut context = Context {
        paths: launch.paths,
        workspace: launch.workspace,
        stop: Arc::clone(launch.stop),
        cursor,
        started: None,
        prior_ms: run.active_ms,
        earlier_task_ms: service.earlier_task_active_ms(&run)?,
        fixture_active_clock: launch.fixture_active_clock.then(|| {
            launch
                .paths
                .state
                .join("run")
                .join(format!("attempt-{}-clock-ms", run.attempt))
        }),
    };
    // Launch receipts are already durable. Maintenance has the workspace to itself
    // and spends none of the task's active time, including when it pauses the attempt.
    let result = if launch.workspace.setup_problem.is_some() {
        match resolve_dependencies(service, &run, &mut context) {
            Ok(Some(outcome)) => Ok(outcome),
            Ok(None) => Err(Error::Conflict(
                "Git setup changed during launch; Resume checks it again".into(),
            )),
            Err(error) => Err(error),
        }
    } else {
        match maintenance::run(service, &run, &context, maintain_cache && delivery.is_ok()) {
            Ok(Some(outcome)) => Ok(outcome),
            Ok(None) => {
                context.started = Some(Instant::now());
                match service.install_observer_plan(&run, |service| {
                    cycle::progress_or_opening(service, &run, &context, opening)
                }) {
                    Ok(()) => service
                        .refresh_dependency_evidence(&run, launch.paths)
                        .and_then(|()| {
                            super::recovery::run(service, &run, &mut context, opening, delivery)
                        }),
                    Err(_) if context.interrupted(service, &run)? => Ok(Outcome::Paused),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    };
    // A breach outside the workflow, such as no room for the opening notice, pauses too.
    if let Err(Error::Breach(breach)) = &result {
        record_pause(
            service,
            &run,
            &context,
            (breach.limit, breach.configured, breach.measured),
            true,
        )?;
    }
    // A transport error during a provider wait belongs to the same outage.
    let had_rate_wait = matches!(
        &result,
        Ok(Outcome::Failed("transport", _) | Outcome::DiagnosisUnavailable(_, "transport", _))
    ) && service.rate_waits(&run)? > 0;
    let outcome = settle_result(result, had_rate_wait);
    let outcome = if matches!(outcome, Outcome::Passed(_)) && context.interrupted(service, &run)? {
        Outcome::Paused
    } else {
        outcome
    };
    if matches!(outcome, Outcome::Passed(_)) {
        return Ok(Then::Continue);
    }
    // Include orchestration and operational backoff, even when no worker launched.
    // Freeze the clock before handing ownership to a pause, wait, or later attempt.
    context.persist_active_time(service, &run)?;
    settle(service, launch, &run, &context, outcome)
}

fn settle_result(result: Result<Outcome>, had_rate_wait: bool) -> Outcome {
    match result {
        Ok(Outcome::Failed("transport", _) | Outcome::DiagnosisUnavailable(_, "transport", _))
            if had_rate_wait =>
        {
            Outcome::RateLimit(None)
        }
        Ok(outcome) => outcome,
        Err(Error::Capacity(refusal)) => Outcome::StorageBlocked(refusal),
        Err(error) => match resource_limit(&error) {
            Some(reason) => Outcome::DeliveryBlocked(reason.into()),
            None => Outcome::Failed("environment", error.to_string()),
        },
    }
}

/// The attempt's work: its workflow until verified, then checkpoint and delivery, repeated
/// while delivery sends the work back for new proof.
pub(super) fn drive(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    opening: cycle::Opening,
    delivery: Result<()>,
) -> Result<Outcome> {
    if let ControlFlow::Break(outcome) =
        producer_notice(service, run, ctx, opening_notice(opening, run))?
    {
        return Ok(outcome);
    }
    if let Some(outcome) = resolve_dependencies(service, run, ctx)? {
        return Ok(outcome);
    }
    if let Err(error) = delivery {
        return Ok(Outcome::DeliveryPreparationFailure(error.to_string()));
    }
    let mut delivery_retries = 0_u32;
    loop {
        match delivery::prepare(service, run, ctx) {
            Ok(false) => return Ok(Outcome::Paused),
            Ok(true) => {}
            Err(error) => {
                if let Some(outcome) =
                    delivery::retry(service, run, ctx, &error, &mut delivery_retries)?
                {
                    return Ok(match outcome {
                        Outcome::DeliveryFailure(reason) => {
                            Outcome::DeliveryPreparationFailure(reason)
                        }
                        other => other,
                    });
                }
                continue;
            }
        }
        if let Err(error) = delivery::reconcile_resume(service, run, ctx) {
            return Ok(Outcome::DeliveryPreparationFailure(error.to_string()));
        }
        let summary = match verify(service, run, ctx, opening)? {
            Outcome::Passed(summary) => summary,
            other => return Ok(other),
        };
        if ctx.interrupted(service, run)? {
            return Ok(Outcome::Paused);
        }
        let head = match checkpoint(service, run, ctx)? {
            Checkpointed::Verified(head) => head,
            Checkpointed::Reverify => continue,
            Checkpointed::Blocked(outcome) => return Ok(outcome),
        };
        if outdated_before_delivery(service, run, ctx)? {
            delivery::reset_verification(
                service,
                run,
                &head,
                "The task brief changed after the verdict · checks, review and validation run again",
            )?;
            continue;
        }
        if let Some(outcome) = deliver(service, run, ctx, &summary, &head, &mut delivery_retries)? {
            return Ok(outcome);
        }
    }
}

/// Whether a message arrived, while the work was committed, that a verdict has not read.
fn outdated_before_delivery(service: &mut Service, run: &Run, ctx: &Context<'_>) -> Result<bool> {
    super::brief::catch_up(service, run, ctx);
    let Some(progress) = service.progress(run)? else {
        return Ok(false);
    };
    Ok(service
        .verdict_to_redo(run.attempt, &progress, !run.lenses.is_empty())?
        .is_some())
}

/// What keeps any attempt of this definition from running in this project.
fn check_setup(
    service: &mut Service,
    workspace: &Workspace,
    definition: &Definition,
    runs_checks: bool,
) -> Result<()> {
    match workspace.setup_problem {
        Some(problem) => Err(Error::Conflict(problem.into())),
        None => workspace::git_identity(&workspace.root).map(|_| ()),
    }?;
    require(
        !runs_checks || !service.checks()?.is_empty(),
        "No enabled check. Configure one with ktask check-set NAME --command COMMAND",
    )?;
    super::queue::preflight(service, definition)
}

/// A setup problem as its prerequisite and its question to the owner record it.
fn setup_problem(error: &Error) -> String {
    error.to_string().chars().take(400).collect()
}

/// The task already asking the owner about the setup problem the next attempt would meet:
/// a failing admission check, or the expired login of a provider one of its roles uses.
pub(super) fn setup_already_asked(
    service: &mut Service,
    workspace: &Workspace,
    task: &Task,
) -> Result<Option<i64>> {
    let revision = task.definition();
    if service.asked_about_setup(None)?.is_none() {
        // The attempt's dependency admission runs preflight before any producer.
        // Before recording it, only a matching open setup question can stop it.
        return Ok(None);
    }
    let definition = service.inheriting_oversight(&revision.definition)?;
    if let Err(error) = check_setup(service, workspace, &definition, revision.runs_checks())
        && let Some(asking) = service.asked_about_setup(Some(&setup_problem(&error)))?
    {
        return Ok(Some(asking));
    }
    for model in definition.models.iter().flatten() {
        if let Ok(provider) = super::provider::Provider::of(model)
            && let Some(asking) = service.asked_about_setup(Some(&provider.login_problem()))?
        {
            return Ok(Some(asking));
        }
    }
    Ok(None)
}

fn resolve_dependencies(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
) -> Result<Option<Outcome>> {
    let setup = check_setup(service, ctx.workspace, &run.definition, run.runs_checks());
    let checks = service.checks()?;
    let problem = setup.as_ref().err().map(setup_problem);
    service.dependency_setup(
        run,
        crate::application::dependency::PROJECT_SETUP,
        problem.as_deref(),
    )?;
    let outcome = super::dependency::resolve(
        service,
        run,
        ctx,
        ("Project setup and prerequisite admission", ""),
        &checks,
    )?;
    if outcome.is_none() {
        setup?;
    }
    Ok(outcome)
}

fn opening_notice(opening: cycle::Opening, run: &Run) -> &'static str {
    match opening {
        cycle::Opening::Repair => "Repair started with the configured remediation model",
        cycle::Opening::Retry if !run.runs_checks() => {
            "Retry started from the kept work; review and validation follow"
        }
        cycle::Opening::Retry => "Retry started from the kept work; checks run first",
        cycle::Opening::Fresh { .. } if !run.runs_checks() => {
            "Execution started; no project checks for this category, results require review and validation"
        }
        cycle::Opening::Fresh { .. } => {
            "Execution started; results require checks, review and validation"
        }
    }
}

/// The workflow until checks, review and validation pass. Once delivery has begun, an
/// operational failure blocks delivery instead of failing the attempt.
fn verify(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    opening: cycle::Opening,
) -> Result<Outcome> {
    let result = service.checks().and_then(|checks| {
        require(
            !checks.is_empty() || !run.runs_checks(),
            "Configure at least one enabled project check",
        )?;
        cycle::run(service, run, ctx, &checks, opening)
    });
    match result {
        Ok(Outcome::Failed("transport" | "environment" | "protocol", message))
            if service.attempt_delivery(run)?.stage != Stage::Work =>
        {
            Ok(Outcome::DeliveryFailure(message))
        }
        // A storage refusal keeps its data: it pauses with its budget at any stage.
        Err(error)
            if !matches!(error, Error::Capacity(_))
                && service.attempt_delivery(run)?.stage != Stage::Work =>
        {
            Ok(Outcome::DeliveryFailure(error.to_string()))
        }
        other => other,
    }
}

/// Where committing the verified tree leaves the attempt.
enum Checkpointed {
    /// HEAD holds exactly the verified tree: deliver it.
    Verified(String),
    /// Commit hooks changed the content: the workflow verifies the kept commit first.
    Reverify,
    /// Git refused, or the hooks committed content no check can prove.
    Blocked(Outcome),
}

/// Commits the verified tree and records the commit, whatever its hooks made of it.
fn checkpoint(service: &mut Service, run: &Run, ctx: &Context<'_>) -> Result<Checkpointed> {
    let verified = service
        .progress(run)?
        .ok_or_else(|| Error::Conflict("Missing verified workflow state".into()))?
        .verified_tree;
    let delivery = service.attempt_delivery(run)?;
    let expected_head = delivery.checkpoint_head.clone().unwrap_or(
        service
            .attempt_base(run.task)?
            .ok_or_else(|| Error::Conflict("Attempt baseline missing".into()))?,
    );
    service.begin_checkpoint(run, &expected_head)?;
    match ctx.workspace.checkpoint(
        run.task,
        run.attempt,
        &expected_head,
        &verified,
        matches!(
            delivery.stage,
            Stage::Checkpointed
                | Stage::Integrating
                | Stage::Verified
                | Stage::Pushed
                | Stage::PrReady
        ),
    ) {
        Ok(workspace::Checkpoint::Verified(head)) => {
            service.delivery_stage(run, Stage::Checkpointed, Some(&head), None)?;
            Ok(Checkpointed::Verified(head))
        }
        Ok(workspace::Checkpoint::Changed { head, paths }) => {
            delivery::reset_verification(
                service,
                run,
                &head,
                &format!(
                    "Commit hooks changed checkpoint {head}; differing paths: {paths} · rerunning checks, review and validation before delivery; repair count retained"
                ),
            )?;
            Ok(Checkpointed::Reverify)
        }
        Ok(workspace::Checkpoint::Diverged { head, reason }) => {
            service.delivery_stage(run, Stage::Checkpointed, Some(&head), None)?;
            Ok(Checkpointed::Blocked(Outcome::DeliveryFailure(reason)))
        }
        Err(error) => Ok(Checkpointed::Blocked(Outcome::DeliveryFailure(
            error.to_string(),
        ))),
    }
}

/// Publishes the checkpoint. Some outcome ends the attempt; None sends the work back
/// through the workflow, or retries delivery after its backoff.
fn deliver(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    summary: &str,
    head: &str,
    retries: &mut u32,
) -> Result<Option<Outcome>> {
    match delivery::publish(service, run, ctx, summary, head) {
        Ok(delivery::DeliveryOutcome::Done(report)) => {
            ctx.persist_active_time(service, run)?;
            service.finish_run(
                run,
                "succeeded",
                None,
                &report,
                Some(&ctx.workspace.head()?),
            )?;
            Ok(Some(Outcome::Passed(report)))
        }
        Ok(delivery::DeliveryOutcome::Retry) => {
            *retries = 0;
            Ok(None)
        }
        Ok(delivery::DeliveryOutcome::Paused) => Ok(Some(Outcome::Paused)),
        Ok(delivery::DeliveryOutcome::Exhausted(reason)) => {
            Ok(Some(Outcome::DeliveryFailure(reason)))
        }
        Err(error) => delivery::retry(service, run, ctx, &error, retries),
    }
}

/// Hands an attempt that did not pass to what follows it: a limit wait, the owner, a
/// replan or the supervisor's own repair.
fn settle(
    service: &mut Service,
    launch: &Launch<'_>,
    run: &Run,
    ctx: &Context<'_>,
    outcome: Outcome,
) -> Result<Then> {
    let (outcome, handoff, blocker) = match outcome {
        Outcome::ObserverStop {
            stop,
            handoff,
            blocker,
        } => (*stop, handoff, Some(blocker)),
        Outcome::FinalFailure(category, message) => (
            Outcome::Failed(category, message),
            ObserverHandoff::Final,
            None,
        ),
        Outcome::Failed("transport", ref message)
        | Outcome::DiagnosisUnavailable(_, "transport", ref message)
            if super::observer::recovery_network_error(message) =>
        {
            (outcome, ObserverHandoff::RetryTransport, None)
        }
        _ => (outcome, ObserverHandoff::Retained, None),
    };
    let disposition = ObserverStop {
        handoff,
        blocker: blocker.as_deref(),
    };
    match outcome {
        // Never fail a task for provider limits: wait for the provider's own reset
        // time when it names one, else back off, then resume the same attempt.
        Outcome::RateLimit(reset_at) => wait_out_limit(service, run, ctx, reset_at),
        Outcome::Paused => {
            release(
                service,
                run,
                "paused",
                "Paused; useful work and session retained",
            )?;
            Ok(Then::Return("Paused".into()))
        }
        Outcome::DeliveryBlocked(reason) => pause_blocked(service, run, &reason, disposition),
        Outcome::DiagnosisUnavailable(what, category, message) => pause_blocked(
            service,
            run,
            &format!(
                "{what} diagnosis unavailable ({category}): {message}. Restore the remediation provider, then Resume"
            ),
            disposition,
        ),
        Outcome::StorageBlocked(refusal) => {
            release(service, run, "paused", &refusal.reason)?;
            service.record_storage_pause(run.attempt, &refusal)?;
            Ok(Then::Return(format!("Paused: {}", refusal.reason)))
        }
        Outcome::Question(question) => escalate(service, run, ctx, &question),
        Outcome::WorkerQuestion(question) => {
            let question = Escalation::new(
                "worker",
                super::turn::role_model(run, "execution"),
                "The worker cannot finish this task without your decision.",
                question,
            );
            escalate(service, run, ctx, &question)
        }
        Outcome::Replanned(judgment) => replan(service, launch, run, judgment),
        Outcome::Failed(category, message) => {
            fail(service, launch, run, category, &message, disposition)
        }
        Outcome::Passed(_)
        | Outcome::Remediated(_)
        | Outcome::FinalFailure(..)
        | Outcome::ObserverStop { .. }
        | Outcome::DeliveryPreparationFailure(_)
        | Outcome::DeliveryFailure(_)
        | Outcome::Changes { .. }
        | Outcome::VerificationFailed { .. }
        | Outcome::NotCaused(_)
        | Outcome::CheckTimedOut
        | Outcome::Dependency
        | Outcome::Rebriefed
        | Outcome::Diagnosis(_) => unreachable!(),
    }
}

/// The task returns to draft with its question and its work stashed, and the queue goes on.
fn escalate(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    question: &Escalation,
) -> Result<Then> {
    // A Stop or Mark done the owner asked for meanwhile decides what happens instead.
    if service
        .pending_control()?
        .is_some_and(|control| control.attempt == run.attempt && !control.completed)
    {
        release(
            service,
            run,
            "paused",
            "Paused; useful work and session retained",
        )?;
        return Ok(Then::Return("Paused".into()));
    }
    let stash = match control::stash_attempt(service, &ctx.workspace.root, run.task) {
        Ok(stash) => stash,
        Err(error) => {
            let reason = format!(
                "The work could not be saved before asking the owner: {error}. Then Resume"
            );
            return pause_blocked(service, run, &reason, ObserverStop::RETAINED);
        }
    };
    service.escalate(run, question, stash.as_deref())?;
    Ok(Then::Continue)
}

fn pause_blocked(
    service: &mut Service,
    run: &Run,
    reason: &str,
    disposition: ObserverStop<'_>,
) -> Result<Then> {
    service.finish_run_with_handoff(run, "paused", None, reason, None, disposition)?;
    service.release_supervisor(run)?;
    Ok(Then::Return(format!("Paused: {reason}")))
}

/// Ends the attempt in `state` and hands it back: no supervisor owns it now.
fn release(service: &mut Service, run: &Run, state: &str, report: &str) -> Result<()> {
    service.finish_run(run, state, None, report, None)?;
    service.release_supervisor(run)
}

fn wait_out_limit(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    reset_at: Option<i64>,
) -> Result<Then> {
    service.rate_wait(run, reset_at)?;
    match backoff::wait_for_limit_reset(service, run, ctx.cursor, &ctx.stop) {
        Ok(true) => return Ok(Then::Continue),
        Err(error) => {
            let Some(reason) = resource_limit(&error) else {
                return Err(error);
            };
            service.pause_wait(run, reason)?;
            if let Error::Capacity(refusal) = &error {
                service.record_storage_pause(run.attempt, refusal)?;
            }
            service.release_supervisor(run)?;
            return Ok(Then::Return(format!("Paused: {reason}")));
        }
        Ok(false) => {}
    }
    // Paused during the wait: Resume tries again at once.
    service.pause_wait(
        run,
        "Paused during a provider limit wait; Resume tries again now",
    )?;
    service.release_supervisor(run)?;
    Ok(Then::Return("Paused during a provider limit wait".into()))
}

/// The remediator changed the plan: the attempt ends and the plan is applied, at most
/// ten times per task.
fn replan(
    service: &mut Service,
    launch: &Launch<'_>,
    run: &Run,
    judgment: super::agent::Judgment,
) -> Result<Then> {
    let message = judge::describe(&judgment);
    service.finish_run(run, "interrupted", Some("interrupted"), &message, None)?;
    service.record_automatic_replan(run.task)?;
    judge::apply_judgment(service, run, launch.paths, launch.workspace, judgment)?;
    service.replan_applied(run)?;
    if launch.stop.load(Ordering::Relaxed) {
        return Ok(Then::Return(message));
    }
    Ok(Then::Continue)
}

/// A failed attempt is repaired automatically: the next attempt opens with the remediator.
/// Only a failure no repair can change stops execution.
fn fail(
    service: &mut Service,
    launch: &Launch<'_>,
    run: &Run,
    category: &'static str,
    message: &str,
    disposition: ObserverStop<'_>,
) -> Result<Then> {
    service.note(
        run,
        &format!("Attempt failed ({category}); evaluating automatic recovery"),
    )?;
    service.finish_run_with_handoff(run, "failed", Some(category), message, None, disposition)?;
    let task = service
        .task(run.task)?
        .ok_or_else(|| Error::Conflict("Current task disappeared".into()))?;
    if let Some(stop) = unresolvable(&task) {
        return Err(Error::Conflict(format!(
            "Task #{} stopped ({category}): {} {}",
            run.task, stop.reason, stop.unresolved
        )));
    }
    if disposition.handoff == ObserverHandoff::Final {
        return Err(Error::Conflict(format!(
            "Task #{} stopped ({category}): {message}",
            run.task
        )));
    }
    if launch.stop.load(Ordering::Relaxed) {
        return Ok(Then::Return(
            "Runner stopped; repair attempt not started".into(),
        ));
    }
    Ok(Then::Repair)
}
