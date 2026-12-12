//! Verified Git delivery. Every network command runs under the worker guardian.
use super::{
    Context, Outcome, backoff,
    process::{Invocation, Received, Worker},
    workspace::{git, is_ancestor},
};
use crate::{
    application::{
        Service,
        delivery::{DeliveryAttempt, PrObservation, PrState, Stage},
        execution::Run,
        progress::{Phase, REPAIR_ROUNDS},
    },
    storage::{Error, Result},
};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub(super) enum DeliveryError {
    Retry(String),
    Deadline,
    Safety(Error),
}
impl std::fmt::Display for DeliveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Retry(message) => message.fmt(f),
            Self::Deadline => f.write_str(
                "Active time limit reached during Git delivery; Retry restarts the limit",
            ),
            Self::Safety(error) => error.fmt(f),
        }
    }
}
impl From<Error> for DeliveryError {
    fn from(error: Error) -> Self {
        Self::Safety(error)
    }
}
impl From<std::io::Error> for DeliveryError {
    fn from(error: std::io::Error) -> Self {
        Self::Safety(error.into())
    }
}
type DeliveryResult<T> = std::result::Result<T, DeliveryError>;

pub(super) fn retry(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    error: &DeliveryError,
    retries: &mut u32,
) -> Result<Option<Outcome>> {
    if matches!(error, DeliveryError::Deadline) {
        return Ok(Some(Outcome::Failed("agent", error.to_string())));
    }
    if matches!(error, DeliveryError::Retry(_)) && *retries < 3 {
        let notice = format!("Git delivery retry: {error}");
        let outcome = backoff::announced_backoff(service, run, ctx, *retries, &notice)?;
        *retries += 1;
        Ok(outcome)
    } else {
        Ok(Some(Outcome::DeliveryFailure(error.to_string())))
    }
}

enum CommandResult {
    Exit(i32, String, String),
    Paused,
}

/// Delivery commands run without hooks so that local branch plumbing never executes
/// project code; only the publishing push keeps the configured hook path.
fn command(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    executable: &str,
    args: &[&str],
) -> DeliveryResult<CommandResult> {
    run_command(service, run, ctx, executable, args, false)
}

fn run_command(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    executable: &str,
    args: &[&str],
    hooks: bool,
) -> DeliveryResult<CommandResult> {
    let identity = super::workspace::git_identity(&ctx.workspace.root)?;
    let mut config = vec![("commit.gpgsign", "false")];
    if !hooks {
        config.push(("core.hooksPath", "/dev/null"));
    }
    let mut env = vec![
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("GCM_INTERACTIVE".into(), "never".into()),
        ("GIT_EDITOR".into(), "true".into()),
        ("GH_PROMPT_DISABLED".into(), "1".into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CONFIG_COUNT".into(), config.len().to_string()),
        ("GIT_COMMITTER_NAME".into(), identity.name),
        ("GIT_COMMITTER_EMAIL".into(), identity.email),
    ];
    for (index, (key, value)) in config.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{index}"), key.into()));
        env.push((format!("GIT_CONFIG_VALUE_{index}"), value.into()));
    }
    let invocation = Invocation {
        env,
        scratch_limits: Some(service.scratch_limits(run.attempt)?),
        ..ctx.invocation(
            PathBuf::from(executable),
            args.iter().map(|s| (*s).to_owned()).collect(),
            ctx.workspace.root.clone(),
        )
    };
    if ctx.deadline_outcome(run).is_some() {
        return Err(DeliveryError::Deadline);
    }
    let mut worker = Worker::spawn(&ctx.paths.executable, &invocation)
        .map_err(|e| DeliveryError::Retry(e.to_string()))?;
    let start = Instant::now();
    let mut last_active = Instant::now();
    let mut out = Vec::new();
    let mut err = Vec::new();
    loop {
        if last_active.elapsed() >= Duration::from_secs(1) {
            ctx.persist_active_time(service, run)?;
            last_active = Instant::now();
        }
        if ctx.interrupted(service, run)? {
            worker.join()?;
            return Ok(CommandResult::Paused);
        }
        if ctx.deadline_outcome(run).is_some() {
            worker.join()?;
            ctx.persist_active_time(service, run)?;
            return Err(DeliveryError::Deadline);
        }
        if start.elapsed() > Duration::from_secs(120) {
            worker.join()?;
            return Err(DeliveryError::Retry(format!(
                "{} timed out after 120 seconds",
                executable
            )));
        }
        match worker.receive(Duration::from_millis(50))? {
            Received::Idle => {}
            Received::Note(_) => {}
            Received::Output { stream, bytes } => {
                let buffer = if stream == "stdout" {
                    &mut out
                } else {
                    &mut err
                };
                if buffer.len().saturating_add(bytes.len()) > 4 * 1024 * 1024 {
                    worker.join()?;
                    return Err(DeliveryError::Retry(
                        "Delivery command output exceeded 4 MiB".into(),
                    ));
                }
                buffer.extend(bytes);
            }
            Received::Exited(code) => {
                ctx.persist_active_time(service, run)?;
                if ctx.deadline_outcome(run).is_some() {
                    return Err(DeliveryError::Deadline);
                }
                return Ok(CommandResult::Exit(
                    code,
                    String::from_utf8_lossy(&out).trim().into(),
                    String::from_utf8_lossy(&err).trim().into(),
                ));
            }
            Received::Failed(error) => {
                worker.join()?;
                return Err(DeliveryError::Retry(error));
            }
            Received::Disconnected => {
                return Err(DeliveryError::Retry("Delivery worker disconnected".into()));
            }
        }
    }
}
fn git_network(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    args: &[&str],
) -> DeliveryResult<CommandResult> {
    command(service, run, ctx, "git", args)
}
/// The publishing push honors the repository and user pre-push hooks.
fn git_push(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    args: &[&str],
) -> DeliveryResult<CommandResult> {
    run_command(service, run, ctx, "git", args, true)
}
fn require_ok(result: CommandResult, label: &str) -> DeliveryResult<Option<String>> {
    match result {
        CommandResult::Paused => Ok(None),
        CommandResult::Exit(0, out, _) => Ok(Some(out)),
        CommandResult::Exit(_, _, err) => Err(DeliveryError::Retry(format!("{label}: {err}"))),
    }
}
fn remote_ref(remote: &str, branch: &str) -> String {
    format!("refs/remotes/{remote}/{branch}")
}
fn fetch_refspec(remote: &str, branch: &str) -> String {
    format!("+refs/heads/{branch}:{}", remote_ref(remote, branch))
}
fn remote_head(root: &std::path::Path, remote: &str, branch: &str) -> Result<String> {
    git(
        root,
        &["rev-parse", "--verify", &remote_ref(remote, branch)],
    )
}
fn current_branch(root: &std::path::Path) -> Result<String> {
    git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
}

pub(super) fn reconcile_resume(service: &mut Service, run: &Run, ctx: &Context<'_>) -> Result<()> {
    let delivery = service.attempt_delivery(run)?;
    if delivery.stage == Stage::Work {
        return Ok(());
    }
    let expected = if delivery.mode == "pr" {
        delivery.branch.as_deref()
    } else {
        Some(delivery.base_branch.as_str())
    };
    let git_dir = git(&ctx.workspace.root, &["rev-parse", "--absolute-git-dir"])?;
    let rebasing = ["rebase-merge", "rebase-apply"]
        .iter()
        .any(|name| std::path::Path::new(&git_dir).join(name).exists());
    if rebasing {
        if delivery.stage != Stage::Integrating {
            return Err(Error::Conflict(
                "Unexpected Git rebase during delivery".into(),
            ));
        }
        let head_name = ["rebase-merge/head-name", "rebase-apply/head-name"]
            .iter()
            .find_map(|name| {
                std::fs::read_to_string(std::path::Path::new(&git_dir).join(name)).ok()
            });
        if delivery.mode != "local"
            && head_name.as_deref().map(str::trim)
                != expected
                    .map(|branch| format!("refs/heads/{branch}"))
                    .as_deref()
        {
            return Err(Error::Conflict(
                "Rebase belongs to a different branch".into(),
            ));
        }
    } else if delivery.mode != "local"
        && current_branch(&ctx.workspace.root)?.as_str() != expected.unwrap_or_default()
    {
        return Err(Error::Conflict(
            "Delivery branch changed while attempt was paused".into(),
        ));
    }
    if delivery.stage == Stage::Checkpointing {
        let saved = delivery
            .checkpoint_head
            .as_deref()
            .ok_or_else(|| Error::Conflict("Missing checkpoint intent".into()))?;
        let actual = ctx.workspace.head()?;
        if actual != saved {
            let verified = service
                .progress(run)?
                .ok_or_else(|| Error::Conflict("Missing checkpoint proof".into()))?
                .verified_tree;
            let tree = git(&ctx.workspace.root, &["rev-parse", "HEAD^{tree}"])?;
            let parent = git(&ctx.workspace.root, &["rev-parse", "HEAD^"])?;
            let prior_parent = git(&ctx.workspace.root, &["rev-parse", &format!("{saved}^")]).ok();
            let subject = git(&ctx.workspace.root, &["log", "-1", "--format=%s"])?;
            if !ctx.workspace.clean()?
                || subject != format!("ktask: task #{}, attempt #{}", run.task, run.attempt)
                || (parent != saved && prior_parent.as_deref() != Some(parent.as_str()))
            {
                return Err(Error::Conflict(format!(
                    "Checkpoint commit differs from saved intent: expected HEAD {saved}; current HEAD {actual}. Publishing stopped; run `ktask restart {}` to recover",
                    run.task
                )));
            }
            if tree == verified {
                service.delivery_stage(run, Stage::Checkpointed, Some(&actual), None)?;
            } else {
                // The clean worktree holds what commit hooks added, so it can be verified.
                reset_verification(
                    service,
                    run,
                    &actual,
                    &format!(
                        "Commit hooks changed checkpoint {actual} before it was recorded; differing paths: {} · rerunning checks, review and validation before delivery; repair count retained",
                        ctx.workspace.tree_difference(&verified, &tree)?
                    ),
                )?;
            }
        }
    }
    if delivery.stage == Stage::Integrating {
        let progress = service
            .progress(run)?
            .ok_or_else(|| Error::Conflict("Missing delivery progress".into()))?;
        if rebasing {
            if matches!(
                progress.phase,
                Phase::Complete | Phase::Check | Phase::Review | Phase::Validate
            ) {
                if has_conflicts(&ctx.workspace.root)? {
                    conflict(
                        service,
                        run,
                        "Rebase was interrupted; inspect the retained conflict and continue repair",
                    )?;
                } else {
                    let mut progress = progress;
                    progress.phase = Phase::Integrate;
                    service.save_progress(run, &progress)?;
                }
            }
        } else {
            let head = ctx.workspace.head()?;
            if delivery.checkpoint_head.as_deref() != Some(&head) {
                let original = git(&ctx.workspace.root, &["rev-parse", "ORIG_HEAD"])?;
                let action = git(
                    &ctx.workspace.root,
                    &["reflog", "-1", "--format=%gs", "HEAD"],
                )?;
                let base = delivery
                    .fetched_base
                    .as_deref()
                    .ok_or_else(|| Error::Conflict("Missing integration target".into()))?;
                if delivery.checkpoint_head.as_deref() != Some(&original)
                    || !action.starts_with("rebase (finish):")
                    || !is_ancestor(&ctx.workspace.root, base, &head)?
                {
                    return Err(Error::Conflict(
                        "HEAD changed outside the recorded rebase; publishing stopped".into(),
                    ));
                }
            }
            reset_verification(
                service,
                run,
                &head,
                "Rebase completed before supervisor handoff; regenerate checks, review and validation",
            )?;
        }
    }
    Ok(())
}

fn preparation_checkout(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    branch_at_same_tip: Option<&str>,
) -> Result<Option<String>> {
    let config = service.delivery_config()?;
    if config.mode == "local"
        || service
            .current_delivery_stage(run.task)?
            .is_some_and(|stage| stage != Stage::Preparing)
    {
        return Ok(None);
    }
    let baseline = service.attempt_base(run.task)?;
    let root = &ctx.workspace.root;
    // Read routing configuration without invoking the delivery lookup that the
    // worker may need to repair before the supervisor can pin the destination.
    let identity = (|| -> Result<_> {
        let head = ctx.workspace.head()?;
        if baseline.as_deref() != Some(&head) {
            return Ok(None);
        }
        let branch = branch_at_same_tip
            .map_or_else(|| current_branch(root), |branch| Ok(branch.to_owned()))?;
        Ok(routing_key(root, &config.remote)?.map(|routing| {
            let identity = serde_json::json!([
                config.mode,
                config.remote,
                config.base_branch,
                head,
                branch,
                routing
            ]);
            format!("{:x}", Sha256::digest(identity.to_string()))
        }))
    })();
    Ok(identity.ok().flatten())
}

fn routing_key(root: &Path, remote: &str) -> Result<Option<String>> {
    let git_config = git(root, &["config", "--null", "--list"])?;
    let entries = git_config
        .split('\0')
        .filter_map(|entry| entry.split_once('\n'));
    let fetch = format!("remote.{remote}.url");
    let push = format!("remote.{remote}.pushurl");
    let endpoints: Vec<_> = entries
        .clone()
        .filter(|(name, _)| *name == fetch || *name == push)
        .collect();
    if !endpoints.iter().any(|(name, _)| *name == fetch) {
        return Ok(None);
    }
    let has_push_url = endpoints.iter().any(|(name, _)| *name == push);
    let rewrites: Vec<_> = entries
        .filter(|(name, prefix)| {
            name.starts_with("url.")
                && (name.ends_with(".insteadof")
                    || (!has_push_url && name.ends_with(".pushinsteadof")))
                && endpoints.iter().any(|(_, url)| url.starts_with(*prefix))
        })
        .collect();
    let identity = serde_json::json!([endpoints, rewrites]);
    Ok(Some(format!("{:x}", Sha256::digest(identity.to_string()))))
}

fn preparation_tree(checkout: &str, tree: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{checkout}:{tree}")))
}

/// Only a clean baseline or a matching receipt can establish what the worker inherited.
pub(super) fn preparation_repair_origin(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    tree: &str,
    nudge_tree: Option<&str>,
) -> Result<Option<String>> {
    let Some(checkout) = preparation_checkout(service, run, ctx, None)? else {
        return Ok(None);
    };
    let identity = preparation_tree(&checkout, tree);
    Ok((git(&ctx.workspace.root, &["rev-parse", "HEAD^{tree}"])
        .is_ok_and(|baseline| baseline == tree)
        || nudge_tree == Some(identity.as_str())
        || service.has_preparation_repair_tree(run, Some(&identity))?)
    .then_some(checkout))
}

pub(super) fn preparation_repair_result(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    origin: &str,
) -> Result<Option<String>> {
    if preparation_checkout(service, run, ctx, None)?.as_deref() != Some(origin) {
        return Ok(None);
    }
    Ok(ctx
        .workspace
        .fingerprint(&ctx.scratch_root())
        .ok()
        .map(|tree| preparation_tree(origin, &tree)))
}

fn matching_preparation_repair(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    branch_at_same_tip: Option<&str>,
) -> Result<Option<String>> {
    if !service.has_preparation_repair_tree(run, None)? {
        return Ok(None);
    }
    let tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
    for branch in [None].into_iter().chain(branch_at_same_tip.map(Some)) {
        if let Some(checkout) = preparation_checkout(service, run, ctx, branch)?
            && service
                .has_preparation_repair_tree(run, Some(&preparation_tree(&checkout, &tree)))?
        {
            return Ok(Some(tree));
        }
    }
    Ok(None)
}

/// Preparation belongs to the live attempt, so pause, retries and crash recovery retain it.
pub(super) fn prepare(service: &mut Service, run: &Run, ctx: &Context<'_>) -> DeliveryResult<bool> {
    let delivery = service.attempt_delivery(run)?;
    if delivery.retargeted
        && delivery.stage == Stage::Checkpointed
        && !adopt_checkpoint(service, run, ctx, &delivery)?
    {
        return Ok(false);
    }
    if delivery.stage != Stage::Preparing {
        return Ok(true);
    }
    service.delivery_stage(run, Stage::Preparing, None, None)?;
    check_destination(&ctx.workspace.root, &delivery)?;
    if delivery.mode == "pr" {
        super::executable("gh")?;
    }
    let refspec = fetch_refspec(&delivery.remote, &delivery.base_branch);
    if require_ok(
        git_network(
            service,
            run,
            ctx,
            &["fetch", "--no-tags", "--", &delivery.remote, &refspec],
        )?,
        "Git fetch",
    )?
    .is_none()
    {
        return Ok(false);
    }
    let base = remote_head(&ctx.workspace.root, &delivery.remote, &delivery.base_branch)?;
    if delivery.mode == "direct" && !continue_direct_prepare(service, run, ctx, &delivery)? {
        return Ok(false);
    }
    let branch = if delivery.mode == "direct" {
        git(&ctx.workspace.root, &["branch", "--show-current"])?
    } else {
        current_branch(&ctx.workspace.root)?
    };
    let head = ctx.workspace.head()?;
    let prior = service
        .attempt_base(run.task)?
        .ok_or_else(|| Error::Conflict("Missing preparation baseline".into()))?;
    let mut repair_tree_to_switch = None;
    if !ctx.workspace.clean()? {
        // A prior attempt owns its edits, not permission to publish its baseline under
        // a newly selected delivery policy. Validate destination/branch ownership first.
        if delivery.mode == "direct" {
            if branch != delivery.base_branch || !is_ancestor(&ctx.workspace.root, &head, &base)? {
                return Err(Error::Conflict("Retained work is not based on the configured remote base branch; unpublished baseline will not be delivered".into()).into());
            }
        } else {
            let owned = service.delivery_owned_tip()?;
            let expected_tip = owned.as_deref().unwrap_or(&base);
            if delivery.branch.as_deref() != Some(&branch) || head != expected_tip {
                if branch == delivery.base_branch
                    && head == prior
                    && head == base
                    && head == expected_tip
                {
                    repair_tree_to_switch = matching_preparation_repair(service, run, ctx, None)?;
                }
                if repair_tree_to_switch.is_none() {
                    return Err(Error::Conflict(
                        "Retained work is not on the recorded owned PR branch and baseline".into(),
                    )
                    .into());
                }
            }
        }
        // Retry retained work without changing its baseline. Integration follows verification.
        if repair_tree_to_switch.is_none() {
            // A same-tip PR switch may have completed before its preparation receipt settled.
            let original_branch =
                (delivery.mode == "pr" && head == base).then_some(delivery.base_branch.as_str());
            if head == prior
                && (service.prior_progress(run)?.is_some()
                    || matching_preparation_repair(service, run, ctx, original_branch)?.is_some())
            {
                service.finish_delivery_prepare(run, &head)?;
                return Ok(true);
            }
            return Err(
                Error::Conflict("Delivery preparation requires a clean workspace".into()).into(),
            );
        }
    }
    if delivery.mode == "direct" {
        if !prepare_direct(service, run, ctx, &delivery, &branch, &base)? {
            return Ok(false);
        }
    } else {
        let project_branch = delivery
            .branch
            .as_deref()
            .ok_or_else(|| Error::Conflict("Missing PR branch".into()))?;
        let owned = service.delivery_owned_tip()?;
        let head = if owned.is_none()
            && branch == delivery.base_branch
            && head != base
            && is_ancestor(&ctx.workspace.root, &head, &base)?
        {
            ctx.workspace.preserve_ignored_for(&base)?;
            service.delivery_stage(run, Stage::Preparing, Some(&head), Some(&base))?;
            if require_ok(
                git_network(
                    service,
                    run,
                    ctx,
                    &["merge", "--ff-only", "--no-overwrite-ignore", &base],
                )?,
                "Git fast-forward",
            )?
            .is_none()
            {
                return Ok(false);
            }
            ctx.workspace.head()?
        } else {
            head
        };
        if branch != project_branch {
            if let Ok(tip) = git(
                &ctx.workspace.root,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/heads/{project_branch}"),
                ],
            ) {
                if tip != owned.as_deref().unwrap_or(&base) {
                    return Err(Error::Conflict(
                        "Existing local PR branch is not the recorded owned tip".into(),
                    )
                    .into());
                }
                ctx.workspace.preserve_ignored_for(&tip)?;
                if require_ok(
                    git_network(
                        service,
                        run,
                        ctx,
                        &["switch", "--no-overwrite-ignore", project_branch],
                    )?,
                    "Git switch",
                )?
                .is_none()
                {
                    return Ok(false);
                }
            } else {
                if branch != delivery.base_branch || head != base {
                    return Err(Error::Conflict(
                        "Pull request branch must start from a clean remote base branch".into(),
                    )
                    .into());
                }
                if require_ok(
                    git_network(
                        service,
                        run,
                        ctx,
                        &["switch", "--no-overwrite-ignore", "-c", project_branch],
                    )?,
                    "Git branch creation",
                )?
                .is_none()
                {
                    return Ok(false);
                }
            }
        }
        if ctx.workspace.head()? != owned.as_deref().unwrap_or(&base) {
            return Err(Error::Conflict(
                "PR branch contains unpublished local commits outside the current attempt".into(),
            )
            .into());
        }
        if let Some(tree) = repair_tree_to_switch
            && (current_branch(&ctx.workspace.root)? != project_branch
                || matching_preparation_repair(service, run, ctx, Some(&delivery.base_branch))?
                    .as_deref()
                    != Some(tree.as_str()))
        {
            return Err(
                Error::Conflict("Delivery preparation requires a clean workspace".into()).into(),
            );
        }
    }
    service.finish_delivery_prepare(run, &ctx.workspace.head()?)?;
    Ok(true)
}

/// A stopped supervisor may have been repositioning the branch. Continue only
/// the empty replay whose original tip and target still match both durable records.
fn continue_direct_prepare(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    delivery: &DeliveryAttempt,
) -> DeliveryResult<bool> {
    let git_dir = git(&ctx.workspace.root, &["rev-parse", "--absolute-git-dir"])?;
    let state = std::path::Path::new(&git_dir).join("rebase-merge");
    if !state.try_exists()? {
        return Ok(true);
    }
    let parked = ctx.workspace.parked_owner_tip(&delivery.base_branch)?;
    let base = delivery.fetched_base.as_deref().ok_or_else(|| {
        Error::Conflict("Interrupted direct preparation has no recorded target".into())
    })?;
    let target = format!("refs/heads/{}", delivery.base_branch);
    let saved = |name| {
        std::fs::read_to_string(state.join(name))
            .ok()
            .map(|s| s.trim().to_owned())
    };
    if saved("orig-head").as_deref() != Some(parked.as_str())
        || saved("onto").as_deref() != Some(base)
        || saved("head-name").as_deref() != Some(target.as_str())
    {
        return Err(Error::Conflict(
            "Interrupted direct preparation does not match the saved Git baselines".into(),
        )
        .into());
    }
    Ok(require_ok(
        git_network(service, run, ctx, &["rebase", "--continue"])?,
        "Git continue branch preparation",
    )?
    .is_some())
}

/// Unfinished commits made by the supervisor are eligible input when every
/// unpublished ancestor in the chain was recorded by this project.
fn trusted_baseline(
    service: &Service,
    root: &std::path::Path,
    mut head: String,
    base: &str,
) -> Result<bool> {
    while !is_ancestor(root, &head, base)? {
        if !service.is_preserved_commit(&head)? {
            return Ok(false);
        }
        head = git(root, &["rev-parse", "--verify", &format!("{head}^")])?;
    }
    Ok(true)
}

/// Prepare only the configured direct branch. Local-only commits are preserved under a
/// recovery ref before its checked-out tip moves to the fetched, trusted baseline.
fn prepare_direct(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    delivery: &DeliveryAttempt,
    branch: &str,
    base: &str,
) -> DeliveryResult<bool> {
    if branch != delivery.base_branch {
        ctx.workspace.remember_checkout(branch)?;
        let target = &delivery.base_branch;
        let reference = format!("refs/heads/{target}");
        let existing = git(
            &ctx.workspace.root,
            &["show-ref", "--verify", "--hash", &reference],
        )
        .ok();
        ctx.workspace
            .preserve_ignored_for(existing.as_deref().unwrap_or(base))?;
        let args = if existing.is_some() {
            vec!["switch", "--no-overwrite-ignore", "--", target]
        } else {
            vec!["switch", "--no-overwrite-ignore", "--create", target, base]
        };
        if require_ok(
            git_network(service, run, ctx, &args)?,
            "Git checkout direct branch",
        )?
        .is_none()
        {
            return Ok(false);
        }
    }
    if current_branch(&ctx.workspace.root)? != delivery.base_branch || !ctx.workspace.clean()? {
        return Err(Error::Conflict(
            "Direct delivery needs its configured branch and a clean checkout".into(),
        )
        .into());
    }
    let head = ctx.workspace.head()?;
    if head != base {
        service.delivery_stage(run, Stage::Preparing, None, Some(base))?;
        let (args, label) = if is_ancestor(&ctx.workspace.root, &head, base)? {
            (
                vec!["merge", "--ff-only", "--no-overwrite-ignore", base],
                "Git fast-forward",
            )
        } else {
            if trusted_baseline(service, &ctx.workspace.root, head.clone(), base)? {
                // Review scope includes the preserved prerequisite's full diff.
                return Ok(true);
            }
            if ctx.workspace.review_scope(&head, &head)?.base() != head {
                return Err(Error::Conflict(
                    "Unfinished task commits share unpublished history whose ownership could not be verified; kept the entire branch"
                        .into(),
                ).into());
            }
            ctx.workspace.park_owner_tip(&delivery.base_branch, &head)?;
            service.note(
                run,
                &format!(
                    "Preserved original local tip {head}; preparing from fetched remote base {base}"
                ),
            )?;
            (
                vec![
                    "rebase",
                    "--merge",
                    "--no-fork-point",
                    "--no-autostash",
                    "--no-rebase-merges",
                    "--no-update-refs",
                    "--onto",
                    base,
                    &head,
                ],
                "Git prepare from remote base",
            )
        };
        ctx.workspace.preserve_ignored_for(base)?;
        if require_ok(git_network(service, run, ctx, &args)?, label)?.is_none() {
            return Ok(false);
        }
        if ctx.workspace.head()? != base || !ctx.workspace.clean()? {
            return Err(
                Error::Conflict("Direct delivery checkout changed while preparing".into()).into(),
            );
        }
    }
    Ok(true)
}

/// A stopped checkpoint is still owned by its original branch. Establish the new
/// local delivery branch at that exact commit before any proof or repair resumes.
/// Each Git step can finish before its acknowledgement; the marker clears last.
fn adopt_checkpoint(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    delivery: &DeliveryAttempt,
) -> DeliveryResult<bool> {
    let checkpoint = delivery
        .checkpoint_head
        .as_deref()
        .ok_or_else(|| Error::Conflict("Retained delivery checkpoint is missing".into()))?;
    if ctx.workspace.head()? != checkpoint || !ctx.workspace.clean()? {
        return Err(Error::Conflict(
            "Retained delivery checkpoint changed before the new settings were applied".into(),
        )
        .into());
    }
    let target = match delivery.mode.as_str() {
        "direct" => Some(delivery.base_branch.as_str()),
        "pr" => Some(
            delivery
                .branch
                .as_deref()
                .ok_or_else(|| Error::Conflict("Missing PR branch".into()))?,
        ),
        _ => None,
    };
    if let Some(branch) = target
        && current_branch(&ctx.workspace.root)? != branch
    {
        let existing = git(
            &ctx.workspace.root,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        );
        match existing {
            Ok(tip) if tip != checkpoint => {
                if !is_ancestor(&ctx.workspace.root, &tip, checkpoint)? {
                    return Err(Error::Conflict(
                        "Configured local delivery branch has divergent commits; retained checkpoint and branch were not changed".into(),
                    ).into());
                }
                if require_ok(
                    git_network(service, run, ctx, &["branch", "-f", branch, checkpoint])?,
                    "Git branch",
                )?
                .is_none()
                {
                    return Ok(false);
                }
                if require_ok(
                    git_network(
                        service,
                        run,
                        ctx,
                        &["switch", "--no-overwrite-ignore", branch],
                    )?,
                    "Git switch",
                )?
                .is_none()
                {
                    return Ok(false);
                }
            }
            Ok(_) => {
                if require_ok(
                    git_network(
                        service,
                        run,
                        ctx,
                        &["switch", "--no-overwrite-ignore", branch],
                    )?,
                    "Git switch",
                )?
                .is_none()
                {
                    return Ok(false);
                }
            }
            Err(_) => {
                if require_ok(
                    git_network(
                        service,
                        run,
                        ctx,
                        &["switch", "--no-overwrite-ignore", "-c", branch],
                    )?,
                    "Git switch",
                )?
                .is_none()
                {
                    return Ok(false);
                }
            }
        }
    }
    if ctx.workspace.head()? != checkpoint || !ctx.workspace.clean()? {
        return Err(
            Error::Conflict("Delivery branch changed during checkpoint adoption".into()).into(),
        );
    }
    service.complete_delivery_retarget(run)?;
    Ok(true)
}

/// The remote still fetches from and pushes to the attempt's pinned destination.
fn check_destination(root: &std::path::Path, delivery: &DeliveryAttempt) -> Result<()> {
    check_destination_or(
        root,
        delivery,
        "Delivery remote URL changed or fetch/push destinations differ",
    )
}

fn check_destination_or(
    root: &std::path::Path,
    delivery: &DeliveryAttempt,
    changed: &str,
) -> Result<()> {
    let fetch = git(root, &["remote", "get-url", &delivery.remote])?;
    let push = git(root, &["remote", "get-url", "--push", &delivery.remote])?;
    if fetch != delivery.destination_url || push != delivery.destination_url {
        return Err(Error::Conflict(changed.into()));
    }
    Ok(())
}

pub(super) enum DeliveryOutcome {
    Done(String),
    Retry,
    Paused,
    Exhausted(String),
}
pub(super) fn publish(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    summary: &str,
    head: &str,
) -> DeliveryResult<DeliveryOutcome> {
    let mut delivery = service.attempt_delivery(run)?;
    if delivery.mode == "local" {
        return Ok(DeliveryOutcome::Done(summary.into()));
    }
    service.record_publish(run)?;
    if delivery.mode == "pr" {
        repository_identity(&delivery.destination_url)?;
    }
    check_destination_or(
        &ctx.workspace.root,
        &delivery,
        "Delivery remote URL changed during the attempt",
    )?;
    if delivery.mode == "pr"
        && let Some((pending, expected)) = service.pending_delivery_push(run)?
    {
        let Some(remote) = remote_tip(service, run, ctx, &delivery)? else {
            return Ok(DeliveryOutcome::Paused);
        };
        if remote == pending {
            service.record_delivery_tip(run, service.delivery_owned_tip()?.as_deref(), &pending)?;
        } else if remote != expected && !remote.is_empty() {
            return Err(Error::Conflict(
                "PR branch changed outside the recorded push intent".into(),
            )
            .into());
        }
    }
    service.delivery_stage(run, Stage::Checkpointed, Some(head), None)?;
    let refspec = fetch_refspec(&delivery.remote, &delivery.base_branch);
    let fetched = require_ok(
        git_network(
            service,
            run,
            ctx,
            &["fetch", "--no-tags", "--", &delivery.remote, &refspec],
        )?,
        "Git fetch",
    )?;
    if fetched.is_none() {
        return Ok(DeliveryOutcome::Paused);
    }
    let base = remote_head(&ctx.workspace.root, &delivery.remote, &delivery.base_branch)?;
    let baseline = service
        .attempt_base(run.task)?
        .ok_or_else(|| Error::Conflict("Missing verified delivery baseline".into()))?;
    let owned_baseline = if delivery.mode == "pr" {
        match service.delivery_owned_tip()? {
            Some(tip) => is_ancestor(&ctx.workspace.root, &baseline, &tip)?,
            None => false,
        }
    } else {
        false
    };
    if !owned_baseline && !trusted_baseline(service, &ctx.workspace.root, baseline, &base)? {
        return Err(Error::Conflict(
            "The destination does not contain the verified baseline; retained commits cannot be published there automatically".into(),
        ).into());
    }
    // Record the pushed commit before integration can move the checkpoint to a newer tip.
    if delivery.mode == "direct"
        && let Some((pending, _)) = service.pending_delivery_push(run)?
        && is_ancestor(&ctx.workspace.root, &pending, &base)?
    {
        service.record_direct_push(run, &pending)?;
        delivery.pushed_head = Some(pending);
    }
    if !is_ancestor(&ctx.workspace.root, &base, head)? {
        if ctx.workspace.head()? != head || !ctx.workspace.clean()? {
            return Err(Error::Conflict(
                "Checkout changed before the recorded checkpoint could be rebased".into(),
            )
            .into());
        }
        if !service.begin_delivery_integration(run, &base)? {
            return Err(Error::Conflict("Remote advanced beyond six synchronization cycles. Work and proof are retained; Resume preserves this bound. After remote writers settle, s Stop, then r Run for a fresh bounded synchronization batch.".into()).into());
        }
        ctx.workspace.preserve_ignored_for(&base)?;
        match git_network(
            service,
            run,
            ctx,
            &["rebase", "--no-update-refs", "--no-autostash", &base],
        )? {
            CommandResult::Paused => return Ok(DeliveryOutcome::Paused),
            CommandResult::Exit(0, _, _) => {
                reset_verification(
                    service,
                    run,
                    &ctx.workspace.head()?,
                    "Remote base advanced; rebased checkpoint requires new checks and independent review",
                )?;
                return Ok(DeliveryOutcome::Retry);
            }
            CommandResult::Exit(_, _, err) => {
                if !has_conflicts(&ctx.workspace.root)? {
                    return Err(DeliveryError::Retry(format!("Git rebase failed: {err}")));
                }
                if service
                    .progress(run)?
                    .is_some_and(|p| p.round >= REPAIR_ROUNDS)
                {
                    return Ok(DeliveryOutcome::Exhausted(err));
                }
                conflict(service, run, &err)?;
                return Ok(DeliveryOutcome::Retry);
            }
        }
    }
    // A push or fast-forward merge can put our checkpoint on the remote before a retry.
    // Keep the prior base so the task's checkpoint is still credited to the task.
    let fetched_base = (base != head).then_some(base.as_str());
    service.delivery_stage(run, Stage::Checkpointed, None, fetched_base)?;
    let current = ctx.workspace.head()?;
    if current != head {
        return Err(Error::Conflict(
            "HEAD changed before delivery; verification retained and push stopped".into(),
        )
        .into());
    }
    let refspec = if delivery.mode == "direct" {
        format!("{head}:refs/heads/{}", delivery.base_branch)
    } else {
        format!(
            "{head}:refs/heads/{}",
            delivery
                .branch
                .as_deref()
                .ok_or_else(|| Error::Conflict("Missing PR branch".into()))?
        )
    };
    let remote_branch = if delivery.mode == "direct" {
        base.clone()
    } else {
        match remote_tip(service, run, ctx, &delivery)? {
            Some(tip) => tip,
            None => return Ok(DeliveryOutcome::Paused),
        }
    };
    if delivery.mode == "pr" {
        let owned = service.delivery_owned_tip()?;
        if !remote_branch.is_empty()
            && remote_branch != owned.clone().unwrap_or_default()
            && remote_branch != current
        {
            return Err(Error::Conflict(
                "PR branch has external commits; refusing to overwrite an unowned remote tip"
                    .into(),
            )
            .into());
        }
    }
    if remote_branch != current {
        let lease = if delivery.mode == "pr" {
            Some(format!(
                "--force-with-lease=refs/heads/{}:{}",
                delivery.branch.as_deref().unwrap(),
                remote_branch
            ))
        } else {
            None
        };
        let mut args = vec!["push"];
        if let Some(ref lease) = lease {
            args.push(lease)
        }
        args.extend(["--", &delivery.remote, &refspec]);
        service.delivery_push_intent(run, &current, &remote_branch)?;
        match git_push(service, run, ctx, &args)? {
            CommandResult::Paused => return Ok(DeliveryOutcome::Paused),
            CommandResult::Exit(0, _, _) => {}
            CommandResult::Exit(_, _, err) => {
                return Err(DeliveryError::Retry(format!("Git push failed: {err}")));
            }
        }
        if delivery.mode == "direct" {
            service.record_direct_push(run, &current)?;
            delivery.pushed_head = Some(current.clone());
        }
    }
    if delivery.mode == "pr" {
        service.record_delivery_tip(run, service.delivery_owned_tip()?.as_deref(), &current)?;
    } else {
        service.delivery_stage(run, Stage::Pushed, None, None)?;
    }
    if delivery.mode == "pr"
        && git(&ctx.workspace.root, &["rev-parse", "HEAD^{tree}"])?
            == git(
                &ctx.workspace.root,
                &["rev-parse", &format!("{base}^{{tree}}")],
            )?
    {
        return Ok(DeliveryOutcome::Done(format!(
            "{summary}; project branch matches the base, no pull request needed"
        )));
    }
    if delivery.mode == "pr" {
        let Some((url, observed_at)) = ensure_pr(service, run, ctx, &delivery)? else {
            return Ok(DeliveryOutcome::Paused);
        };
        service.record_open_pr(run, &url, observed_at)?;
        return Ok(DeliveryOutcome::Done(format!(
            "{summary}; pull request {url}"
        )));
    }
    let destination = format!("{}/{}", delivery.remote, delivery.base_branch);
    let report = if delivery.pushed_head.as_deref() == Some(&current) {
        format!("{summary}; published {current} to {destination}")
    } else {
        format!("{summary}; verified {current} on {destination}")
    };
    Ok(DeliveryOutcome::Done(report))
}

fn remote_tip(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    delivery: &DeliveryAttempt,
) -> DeliveryResult<Option<String>> {
    let refname = format!("refs/heads/{}", delivery.branch.as_deref().unwrap());
    match require_ok(
        git_network(
            service,
            run,
            ctx,
            &["ls-remote", "--heads", "--", &delivery.remote, &refname],
        )?,
        "Git ls-remote",
    )? {
        None => Ok(None),
        Some(out) => Ok(Some(out.split_whitespace().next().unwrap_or("").into())),
    }
}
/// Sends a delivery's new commit back through checks, review and validation.
pub(super) fn reset_verification(
    service: &mut Service,
    run: &Run,
    head: &str,
    reason: &str,
) -> Result<()> {
    service.note(run, reason)?;
    service.reset_delivery_verification(run, head, reason)
}
fn has_conflicts(root: &std::path::Path) -> Result<bool> {
    Ok(!git(root, &["diff", "--name-only", "--diff-filter=U"])?.is_empty())
}
fn conflict(service: &mut Service, run: &Run, reason: &str) -> Result<()> {
    let mut progress = service
        .progress(run)?
        .ok_or_else(|| Error::Conflict("Missing verification progress".into()))?;
    if progress.round >= REPAIR_ROUNDS {
        return Err(Error::Conflict(format!(
            "Remote conflict remains after {REPAIR_ROUNDS} repair rounds: {reason}"
        )));
    }
    super::cycle::request_fixes(
        service,
        run,
        &mut progress,
        &format!(
            "Remote rebase conflict. Preserve work and resolve conflicting files without committing. Supervisor will continue the rebase. Git reported: {reason}"
        ),
    )?;
    progress.verified_tree.clear();
    service.save_progress(run, &progress)
}
pub(super) fn continue_integration(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
) -> Result<Outcome> {
    let mut retries = 0;
    loop {
        git(&ctx.workspace.root, &["add", "--all"])?;
        let result = git_network(
            service,
            run,
            ctx,
            &["-c", "core.editor=true", "rebase", "--continue"],
        );
        let error = match result {
            Ok(CommandResult::Paused) => return Ok(Outcome::Paused),
            Ok(CommandResult::Exit(0, _, _)) => {
                reset_verification(
                    service,
                    run,
                    &ctx.workspace.head()?,
                    "Rebase completed; regenerating proof",
                )?;
                return Ok(Outcome::Passed(
                    "Rebase completed; regenerating proof".into(),
                ));
            }
            Ok(CommandResult::Exit(_, _, err)) if has_conflicts(&ctx.workspace.root)? => {
                return Ok(Outcome::Changes {
                    report: format!("Rebase still needs conflict resolution: {err}"),
                    repair_summary: None,
                });
            }
            Ok(CommandResult::Exit(_, _, err)) => {
                DeliveryError::Retry(format!("Git rebase continuation: {err}"))
            }
            Err(error) => error,
        };
        if let Some(outcome) = retry(service, run, ctx, &error, &mut retries)? {
            return Ok(outcome);
        }
    }
}

fn repository_identity(destination: &str) -> Result<String> {
    let normalized = if let Some(rest) = destination
        .strip_prefix("https://")
        .or_else(|| destination.strip_prefix("http://"))
        .or_else(|| destination.strip_prefix("ssh://"))
    {
        rest.rsplit_once('@')
            .map_or(rest, |(_, suffix)| suffix)
            .to_owned()
    } else if let Some((host, path)) = destination.split_once(':') {
        format!("{}/{}", host.rsplit('@').next().unwrap_or(host), path)
    } else {
        return Err(Error::Conflict(
            "PR delivery requires a host-qualified Git remote URL".into(),
        ));
    };
    let normalized = normalized.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<_> = normalized.split('/').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) || normalized.contains(['?', '#']) {
        return Err(Error::Conflict(
            "Cannot identify the PR repository from its Git destination".into(),
        ));
    }
    Ok(normalized.to_ascii_lowercase())
}
/// GitHub preserves repository casing in PR URLs. Match the entire repository
/// and require a numeric PR identifier before passing the URL back to gh.
fn matches_pr(url: &str, repo: &str) -> bool {
    let Some((prefix, number)) = url.rsplit_once("/pull/") else {
        return false;
    };
    prefix
        .strip_prefix("https://")
        .is_some_and(|identity| identity.eq_ignore_ascii_case(repo))
        && !number.is_empty()
        && number.bytes().all(|byte| byte.is_ascii_digit())
}

/// Read the recorded PR by URL, even when the Git branch is gone or settings have changed.
pub(crate) fn observe_pr(
    instance: crate::instance::Instance,
    paths: &crate::instance::Paths,
    destination: &str,
    url: &str,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<PrObservation> {
    let unavailable = || Error::Conflict("PR status unavailable from the remote".into());
    let repo = repository_identity(destination)?;
    if !matches_pr(url, &repo) {
        return Err(unavailable());
    }
    // This read owns no checkout and may run alongside another window or the runner.
    let workers = paths.cache.join("workers");
    let request = crate::scratch::Scratch::new(&workers)?;
    let mut command = Invocation::new(
        super::executable("gh")?,
        vec![
            "pr".into(),
            "view".into(),
            url.into(),
            format!("--repo={repo}"),
            "--json".into(),
            "url,state".into(),
        ],
        paths.state.clone(),
        workers,
        request.path().join("worker.lock"),
    );
    command.env.push(("GH_PROMPT_DISABLED".into(), "1".into()));
    let observed_at_ms = crate::application::now_ms();
    let fixture_clock = super::process::fixture_clock(instance)
        .then(|| paths.state.join("run").join("pr-check-clock-ready"));
    let (code, output, stderr) = super::process::capture_readonly(
        &paths.executable,
        &command,
        cancelled,
        Duration::from_secs(8),
        fixture_clock,
    )?;
    if code != 0 {
        let stderr = String::from_utf8_lossy(&stderr);
        let stderr = stderr.trim();
        let exit = format!("gh pr view exited with code {code}");
        return Err(Error::Conflict(if stderr.is_empty() {
            exit
        } else {
            format!("{exit}: {stderr}")
        }));
    }
    let result: serde_json::Value = serde_json::from_slice(&output).map_err(|_| unavailable())?;
    if !result["url"]
        .as_str()
        .is_some_and(|actual| actual.eq_ignore_ascii_case(url))
    {
        return Err(unavailable());
    }
    let state = result["state"]
        .as_str()
        .and_then(PrState::parse)
        .ok_or_else(unavailable)?;
    Ok(PrObservation {
        state,
        observed_at_ms,
    })
}

fn ensure_pr(
    service: &mut Service,
    run: &Run,
    ctx: &Context<'_>,
    delivery: &DeliveryAttempt,
) -> DeliveryResult<Option<(String, i64)>> {
    check_destination(&ctx.workspace.root, delivery)?;
    let repo = repository_identity(&delivery.destination_url)?;
    let Some(identity) = require_ok(
        command(
            service,
            run,
            ctx,
            "gh",
            &["repo", "view", &repo, "--json", "nameWithOwner,url"],
        )?,
        "gh repo view",
    )?
    else {
        return Ok(None);
    };
    let identity: serde_json::Value = serde_json::from_str(&identity)
        .map_err(|e| Error::Conflict(format!("Invalid gh repository identity: {e}")))?;
    let canonical = identity["url"]
        .as_str()
        .ok_or_else(|| Error::Conflict("gh repository URL missing".into()))?;
    let expected_name = repo
        .split_once('/')
        .map(|(_, name)| name)
        .unwrap_or_default();
    if repository_identity(canonical)? != repo
        || identity["nameWithOwner"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .as_deref()
            != Some(expected_name)
    {
        return Err(Error::Conflict(
            "GitHub repository identity differs from the pinned Git destination".into(),
        )
        .into());
    }
    let branch = delivery
        .branch
        .as_deref()
        .ok_or_else(|| Error::Conflict("Missing PR branch".into()))?;
    let (title, body) = service.delivery_pr_description(run)?;
    // Always query the exact repository and branch again after creation. This reconciles
    // successful requests whose response was lost, and verifies the returned head.
    for created in [false, true] {
        let observed_at = crate::application::now_ms();
        let Some(listed) = require_ok(
            command(
                service,
                run,
                ctx,
                "gh",
                &[
                    "pr",
                    "list",
                    "--repo",
                    &repo,
                    "--head",
                    branch,
                    "--base",
                    &delivery.base_branch,
                    "--state",
                    "open",
                    "--json",
                    "url,headRefOid",
                ],
            )?,
            "gh pr list",
        )?
        else {
            return Ok(None);
        };
        let prs: Vec<serde_json::Value> = serde_json::from_str(&listed)
            .map_err(|e| Error::Conflict(format!("Invalid gh PR list: {e}")))?;
        if prs.len() > 1 {
            return Err(
                Error::Conflict("Multiple open PRs match the delivery branch".into()).into(),
            );
        }
        if let Some(pr) = prs.first() {
            if pr["headRefOid"].as_str() != Some(ctx.workspace.head()?.as_str()) {
                return Err(DeliveryError::Retry(
                    "PR head has not caught up with the verified pushed commit".into(),
                ));
            }
            let url = pr["url"]
                .as_str()
                .ok_or_else(|| Error::Conflict("PR URL missing".into()))?;
            if !matches_pr(url, &repo) {
                return Err(
                    Error::Conflict("PR URL differs from the pinned repository".into()).into(),
                );
            }
            if require_ok(
                command(
                    service,
                    run,
                    ctx,
                    "gh",
                    &[
                        "pr", "edit", url, "--repo", &repo, "--title", &title, "--body", &body,
                    ],
                )?,
                "gh pr edit",
            )?
            .is_none()
            {
                return Ok(None);
            }
            return Ok(Some((url.into(), observed_at)));
        }
        if created {
            return Err(DeliveryError::Retry(
                "Created PR is not visible yet; reconciling before retry".into(),
            ));
        }
        if require_ok(
            command(
                service,
                run,
                ctx,
                "gh",
                &[
                    "pr",
                    "create",
                    "--repo",
                    &repo,
                    "--head",
                    branch,
                    "--base",
                    &delivery.base_branch,
                    "--title",
                    &title,
                    "--body",
                    &body,
                ],
            )?,
            "gh pr create",
        )?
        .is_none()
        {
            return Ok(None);
        }
    }
    unreachable!("creation is followed by reconciliation")
}
