use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// The guide printed after the command list by `--help`; `-h` keeps the short form.
const GUIDE: &str = include_str!("guide.txt");

/// Supervises AI coding agents on a Git project. Without a command, opens the TUI.
///
/// ktask RS keeps a queue of tasks for one Git repository. Each task is a Goal and
/// acceptance criteria. `run` gives the current task to an AI agent (Codex, Claude Code or
/// OpenCode). The supervisor then runs the project's checks, has independent read-only
/// models review and validate the change, repairs findings for up to ten rounds, and
/// commits the passing change and optionally delivers it by direct push or pull request.
/// Everything is recorded in SQLite: tasks, revisions,
/// attempts, events, token usage and cost. The TUI and this CLI share the same commands
/// and rules.
#[derive(Parser)]
#[command(version, after_long_help = GUIDE, color = clap::ColorChoice::Never)]
pub struct Cli {
    /// Print one JSON line on stdout ({"schema_version":1,"ok":true,"data":...}); errors go to
    /// stderr as JSON.
    #[arg(long, global = true)]
    pub json: bool,
    /// Project directory (a Git repository); defaults to cwd. Never changes the instance's
    /// data root.
    #[arg(long, global = true)]
    pub project: Option<PathBuf>,
    /// Unique name when add, import, settings-import or the TUI registers a new project;
    /// checked otherwise.
    #[arg(long, global = true)]
    pub project_name: Option<String>,
    /// Who makes the change, for attribution. Defaults to human.
    #[arg(long, global = true, value_enum)]
    pub actor_kind: Option<ActorKind>,
    /// Name recorded with changes, such as claude-code; defaults to owner.
    #[arg(long, global = true)]
    pub actor: Option<String>,
    /// Attempt capability for the restricted worker callback.
    #[arg(long, global = true, hide = true)]
    pub worker_token: Option<String>,
    /// Print this executable's instance-specific paths without opening storage.
    #[arg(long, conflicts_with = "demo")]
    pub paths: bool,
    /// Open the isolated simulator; never reads or writes the real database.
    #[arg(long)]
    pub demo: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum CacheAction {
    /// Set the command or timeout for maintenance before fresh tasks in this project.
    Set {
        /// The exact shell command to run from the registered project root.
        #[arg(long, value_parser = nonempty, required_unless_present = "timeout_ms")]
        command: Option<String>,
        /// The positive time limit in milliseconds. Keeps the saved limit if omitted.
        #[arg(long, value_parser = positive)]
        timeout_ms: Option<i64>,
        /// Reject if the setting changed since this version.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Disable maintenance for this project.
    Disable {
        /// Reject if the setting changed since this version.
        #[arg(long)]
        if_version: Option<i64>,
    },
}

#[derive(Subcommand)]
pub enum AgentAction {
    /// Start an investigation in the background and print its ID at once.
    ///
    /// Without QUESTION it explains the current state of the project and of its current
    /// task. One investigation runs per project; a second request exits 4 naming the
    /// running one. Read the result with agent show ID.
    Report {
        /// Ask about this task; defaults to the current task.
        #[arg(long, value_parser = positive)]
        task: Option<i64>,
        /// What to find out, as one quoted argument.
        #[arg(value_parser = nonempty)]
        question: Option<String>,
    },
    /// Have an agent repair this project, from a report or an instruction, and record it.
    ///
    /// Prints the fix ID at once; read it with agent show ID and end it with agent stop ID.
    /// Only the owner starts one (not --actor-kind ai); ktask never does. The fix first pauses the project runner and waits
    /// for it to exit, and no runner starts while it works. Work found in the tree that no
    /// task owns is saved as a git stash naming the fix; a paused or failed task's own work
    /// stays for it. The project's checks, unmet requirements and what the agent names as
    /// failing are repeated before and after: only a failure that now passes makes a
    /// verified fix, and --resume then continues the queue. Otherwise the runner stays
    /// paused. One fix or report runs per project (exit 4 names the running one).
    ///
    /// The agent may use ktask commands for this project (configuration, checks, models,
    /// limits, delivery, task edits, adding and moving tasks, stop, restart, retry, and
    /// answering a question the instruction answers), repair the project folder and its Git
    /// state without discarding work, and change this account's setup. It may not delete or
    /// move projects, touch other projects, shut ktask down, judge tasks done or cancelled,
    /// approve drafts unless the instruction says "approve #ID", gain privileges, or write
    /// product code (it adds tasks for that). Refused steps are listed as left for the owner.
    Fix {
        /// Carry out the proposed steps of this finished report of this project.
        #[arg(long, value_parser = positive, conflicts_with = "instruction", required_unless_present = "instruction")]
        report: Option<i64>,
        /// What to repair, as one quoted argument.
        #[arg(value_parser = nonempty)]
        instruction: Option<String>,
        /// Continue the queue if the fix is verified.
        #[arg(long)]
        resume: bool,
        /// Print the steps it would take and change nothing. With --report these are the
        /// report's steps; an instruction is planned by a read-only agent turn.
        #[arg(long)]
        dry_run: bool,
    },
    /// End a running report or fix, reap its processes and keep what it had done.
    Stop {
        /// Report or fix ID.
        #[arg(value_parser = positive)]
        id: i64,
    },
    /// List this project's reports and fixes, newest first.
    List,
    /// Show one report or fix: the report or record, or why it ended and what it had done.
    Show {
        /// Report or fix ID.
        #[arg(value_parser = positive)]
        id: i64,
    },
    /// Show or change the time and cost one report (default 15 min, $2) or fix (default
    /// 30 min, $5) may use.
    ///
    /// The cost limit ends an investigation whose provider reports a higher cost: Claude
    /// Code also enforces it itself, OpenCode reports cost per step, and Codex reports no
    /// cost, so only the time limit bounds a Codex investigation. Investigations that
    /// already run keep the limits they started with.
    Limits {
        /// Time one investigation may take, in milliseconds.
        #[arg(long, value_parser = positive)]
        time_limit_ms: Option<i64>,
        /// Cost one investigation may use, in US dollars (0.01 to 1000).
        #[arg(long, value_parser = usd)]
        cost_limit_usd: Option<Usd>,
        /// Time one fix may take, in milliseconds.
        #[arg(long, value_parser = positive)]
        fix_time_limit_ms: Option<i64>,
        /// Cost one fix may use, in US dollars (0.01 to 1000).
        #[arg(long, value_parser = usd)]
        fix_cost_limit_usd: Option<Usd>,
        /// Reject a stale edit of the limits.
        #[arg(long)]
        if_version: Option<i64>,
    },
}

/// US dollars as millionths.
#[derive(Clone, Copy, Debug)]
pub struct Usd(pub i64);

fn usd(text: &str) -> Result<Usd, String> {
    let value: f64 = text
        .parse()
        .map_err(|_| "expected an amount in US dollars, such as 2.50".to_owned())?;
    if !value.is_finite() || !(0.01..=1000.0).contains(&value) {
        return Err("expected an amount from 0.01 to 1000 US dollars".into());
    }
    Ok(Usd((value * 1_000_000.0).round() as i64))
}

#[derive(Subcommand)]
pub enum ProfileAction {
    /// List profiles with what selects them.
    List,
    /// Show one profile's role models.
    Show {
        /// Profile name (case-insensitive).
        #[arg(value_parser = nonempty)]
        name: String,
    },
    /// Create a profile from role models, or from this project's effective models.
    ///
    /// Roles: planning, execution, review, validation, remediation, operator. Models are written
    /// ROLE=PROVIDER/MODEL with the providers and model names the provider CLI accepts; ktask
    /// checks the shape and effort spelling, never that a model exists. --from-project copies
    /// every effective model of this project, so a profile can capture the Claude/high
    /// setup the project already uses. Roles a profile leaves out inherit the user defaults.
    Create {
        /// Profile name, at most 64 characters; "none" is reserved.
        #[arg(value_parser = nonempty)]
        name: String,
        /// Start from this project's effective role models.
        #[arg(long)]
        from_project: bool,
        /// ROLE=PROVIDER/MODEL; repeat per role. Replaces a role copied by --from-project.
        #[arg(long, value_parser = profile_model)]
        model: Vec<ProfileModel>,
        /// ROLE=EFFORT or ROLE=none; the role needs a model.
        #[arg(long, value_parser = profile_effort)]
        effort: Vec<ProfileEffort>,
        /// Also select it for this project.
        #[arg(long)]
        select: bool,
        /// Also make it the profile new projects start with.
        #[arg(long)]
        make_default: bool,
    },
    /// Change a profile's name or role models; only tasks defined later use the change.
    ///
    /// A profile that a project or the new-project default selects may change a role's
    /// model but not drop the role.
    Edit {
        /// Profile name.
        #[arg(value_parser = nonempty)]
        name: String,
        /// New name.
        #[arg(long, value_parser = nonempty)]
        rename: Option<String>,
        /// ROLE=PROVIDER/MODEL; repeat per role.
        #[arg(long, value_parser = profile_model)]
        model: Vec<ProfileModel>,
        /// ROLE=EFFORT or ROLE=none. Omitted effort is preserved.
        #[arg(long, value_parser = profile_effort)]
        effort: Vec<ProfileEffort>,
        /// Remove a role from the profile so it inherits the user default.
        #[arg(long, value_parser = model_role)]
        clear_model: Vec<usize>,
        /// Reject a stale edit; the version comes from show or list.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Delete a profile that no project and no new-project default selects.
    Delete {
        /// Profile name.
        #[arg(value_parser = nonempty)]
        name: String,
        /// Reject a stale delete.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Select a profile for this project, or --none to inherit the user defaults alone.
    Select {
        /// Profile name.
        #[arg(value_parser = nonempty, required_unless_present = "none")]
        name: Option<String>,
        /// Stop using a profile.
        #[arg(long, conflicts_with = "name")]
        none: bool,
    },
    /// Choose the profile new projects select, or --none for no default profile.
    Default {
        /// Profile name.
        #[arg(value_parser = nonempty, required_unless_present = "none")]
        name: Option<String>,
        /// Clear the default profile.
        #[arg(long, conflicts_with = "name")]
        none: bool,
    },
    /// Show each role's effective model and which layer supplies it.
    ///
    /// Precedence: user defaults, the selected profile, this project's overrides, then a
    /// task's own models. With --task, shows that task's pinned models beside what a new
    /// revision would get now; pinned models never change on their own.
    Effective {
        /// A task whose pinned models to compare.
        #[arg(long, value_parser = positive)]
        task: Option<i64>,
        /// Show what a project registered now would get instead.
        #[arg(long, conflicts_with = "task")]
        new_project: bool,
    },
    /// Clear this project's own model overrides so the roles inherit again.
    Inherit {
        /// Roles to clear: planning, execution, review, validation, remediation or operator.
        #[arg(value_parser = model_role)]
        roles: Vec<usize>,
        /// Clear every role.
        #[arg(long, conflicts_with = "roles")]
        all: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ActorKind {
    Human,
    Ai,
}
#[derive(Clone, Copy, Default, ValueEnum, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Run by AI agents.
    #[default]
    Ai,
    /// Done by the owner and confirmed with ack.
    Human,
    /// Documents and plans: AI-run and reviewed, but no project checks.
    Docs,
}
#[derive(Clone, Copy, ValueEnum)]
pub enum Scope {
    /// Current and pending work, in execution order.
    Queue,
    /// Finished work, newest first.
    History,
    /// Queue, then History.
    All,
}
#[derive(Clone, Copy, ValueEnum)]
pub enum Approval {
    /// Approved: may run.
    Ready,
    /// Waits for approve or reject.
    Draft,
}
#[derive(Clone, Copy, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

#[derive(Subcommand)]
pub enum Command {
    /// Find and maintain guidance belonging to the selected project.
    Knowledge {
        #[command(subcommand)]
        action: KnowledgeAction,
    },
    /// Read or contribute to the planner conversation on a task.
    Discussion {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: Option<DiscussionAction>,
    },
    /// Page or search an evidence file or a read-only check output reference.
    Evidence {
        /// Regular evidence file to inspect.
        file: PathBuf,
        /// Start at this byte offset; continue with next_offset from the reply.
        #[arg(long, default_value_t = 0)]
        offset: u64,
        /// Maximum text bytes per page (at most 8192).
        #[arg(long, default_value_t = 4096, value_parser = clap::value_parser!(u32).range(1..=8192))]
        limit: u32,
        /// Find a literal string, scanning at most 1 MiB per call.
        #[arg(long)]
        search: Option<String>,
    },
    /// Show or change the settings every new project starts with; --apply applies them here.
    ///
    /// Saved once per user and instance, next to model-default --new-projects (the role
    /// models and effort). Only a project registered later inherits them; an existing project
    /// keeps its settings until --apply, and tasks and attempts keep their pinned inputs.
    /// Output lists, per setting, this project's value and what the defaults would set; the
    /// check command, remote and base branch are never part of them. --apply changes the
    /// project to the defaults shown, refusing during a live attempt or if they moved on.
    Defaults {
        /// Let writable agent turns use the network.
        #[arg(long, value_enum)]
        agent_network: Option<Switch>,
        /// Run the project checks on a task's clean starting commit first.
        #[arg(long, value_enum)]
        check_before_task: Option<Switch>,
        /// Time allowed for one run of a check.
        #[arg(long, value_parser=positive)]
        check_timeout_ms: Option<i64>,
        /// Whether the planner's and remediator's tasks need the owner's approval.
        #[arg(long, value_parser=["automatic", "review-required"])]
        planner_approval: Option<String>,
        /// Local commits only, direct push to the base branch, or one pull request.
        #[arg(long, value_parser=["local", "direct", "pr"])]
        delivery_mode: Option<String>,
        /// Reject a stale edit of the defaults.
        #[arg(long)]
        if_version: Option<i64>,
        /// Apply the defaults to this project, as previewed.
        #[arg(long)]
        apply: bool,
    },
    /// Show or change how verified commits leave this project.
    Delivery {
        /// Local commits only, direct push to the base branch, or one project pull request.
        #[arg(long, value_parser=["local", "direct", "pr"])]
        mode: Option<String>,
        /// Git remote name, detected per repository at registration.
        #[arg(long)]
        remote: Option<String>,
        /// Target branch, detected per repository at registration.
        #[arg(long)]
        base: Option<String>,
        /// Reject a stale configuration edit.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Set up this project: register it, configure its check, report what is missing.
    ///
    /// A new project starts with the user defaults: the models saved by model-default
    /// --new-projects and the settings saved by the defaults command (agent network,
    /// baseline checks, check timeout, planner approval, delivery mode). Options
    /// given here override them for this project. Never copied from another project: the
    /// check command, directories, remote and base branch; the output lists what is left to
    /// set. Without --check-command, a project that has no check gets one detected from its files:
    /// a Makefile check or test target, Cargo.toml, a package.json test script, go.mod, or
    /// Python test files. Rerunning is safe. Exits 4, after saving what it could, when the
    /// project still cannot run tasks; the message lists each missing piece and its fix.
    Init {
        /// Check command, run from the project root; exit status 0 means passed.
        #[arg(long, value_parser=nonempty)]
        check_command: Option<String>,
        /// Name of the check that --check-command sets.
        #[arg(long, default_value = "check", value_parser=nonempty)]
        check_name: String,
        /// Time allowed for one run. Full checks default to 60 minutes, quick checks to 10.
        #[arg(long, value_parser=positive)]
        check_timeout_ms: Option<i64>,
        /// Let agents that change the project use the network, for example to install
        /// dependencies. Codex otherwise runs them without network. Unchanged when omitted.
        #[arg(long, value_enum)]
        agent_network: Option<Switch>,
        /// Run the project checks on a task's clean starting commit before any agent works,
        /// and repair failures automatically while preserving the original goal.
        /// On by default. Unchanged when omitted.
        #[arg(long, value_enum)]
        check_before_task: Option<Switch>,
    },
    /// Show stored output and what retention would remove; --apply removes it.
    ///
    /// Lists retained bytes and the completed attempts that are eligible for cleanup.
    /// Queue evidence, unresolved failures and History records are always kept.
    Storage {
        /// Remove the previewed output now.
        #[arg(long)]
        apply: bool,
    },
    /// Show or configure the selected project's build cache maintenance command and timeout.
    Cache {
        #[command(subcommand)]
        action: Option<CacheAction>,
    },
    /// Set how many days completed attempts keep their output (0 means immediately).
    Retention {
        /// Age in days after which completed attempts become eligible for cleanup.
        days: i64,
        /// Maximum physical bytes allocated by this instance (shared SQLite and files).
        #[arg(long)]
        max_bytes: Option<i64>,
        /// Maximum files and directories allocated by this instance.
        #[arg(long)]
        max_files: Option<i64>,
        /// Reject if the retention policy changed since this version.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Move the current task forward: Run a pending task, Resume a paused one, or Retry a
    /// failed one; then continue the queue.
    ///
    /// Run starts fresh: the project checks run on the clean starting commit, then the
    /// agent works, and checks, review and validation follow, with up to ten repair rounds.
    /// Retry keeps the failed attempt's changes and continues from the checks. Run and
    /// Retry restart the task's attempt and time limits. Success commits the change and
    /// moves on to the next task unless the completed task was marked with stop-after.
    /// Without --background it blocks until the run stops, then prints why.
    /// resume and retry are aliases.
    ///
    /// Needs a Git repository with a commit, at least one check (check-set) and a
    /// model for all four roles. For a fresh task, ktask preserves unrelated
    /// checkout changes in a named Git stash before starting work.
    #[command(visible_aliases = ["resume", "retry"])]
    Run {
        /// Start a detached supervisor and return once it is running.
        #[arg(long)]
        background: bool,
        #[arg(long, hide = true)]
        notify: bool,
        /// Internal handoff after an intervention in an existing queue session.
        #[arg(long, hide = true)]
        continue_session: bool,
        #[arg(long, hide = true, requires_all = ["notify", "continue_session"], conflicts_with_all = ["raise", "background", "storage_resume"], value_parser = parse_observed_launch)]
        observed_launch: Option<crate::application::session::ObservedLaunch>,
        /// Accepted storage offer passed to the detached supervisor.
        #[arg(long, hide = true, requires = "notify", conflicts_with_all = ["raise", "background", "continue_session"])]
        storage_resume: Option<String>,
        #[arg(long, hide = true, requires = "notify", conflicts_with_all = ["raise", "background", "continue_session", "storage_resume"])]
        recheck_dependency: Option<String>,
        /// Raise and resume: raise a resource limit or storage budget, then resume work.
        /// Omit VALUE to use the proposal, or when both storage budgets need raising.
        #[arg(long, value_name = "VALUE", num_args = 0..=1)]
        raise: Option<Option<u64>>,
    },
    /// Stop the queue when this exact task completes. Use --clear to remove the marker.
    StopAfter {
        #[command(flatten)]
        target: Target,
        /// Remove the stop-after-completion marker from this task.
        #[arg(long)]
        clear: bool,
    },
    /// Show and change the resource limits.
    ///
    /// Lists every limit with the value in force, its ceiling, where the value comes from
    /// (env, project, automatic, instance or default) and the most a successful task of
    /// this project needed. Project values override instance defaults; a change applies to
    /// the next step of a paused attempt. A KTASK_ variable of the same limit overrides
    /// both, for tests.
    Limits {
        /// One limit by name, such as artifact_attempt_files; omit to list all.
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(
            crate::resource::Limit::SETTINGS.map(crate::resource::Limit::name)
        ))]
        name: Option<String>,
        /// Store this value.
        #[arg(long, requires = "name", value_parser = clap::value_parser!(u64).range(1..))]
        value: Option<u64>,
        /// Store this ceiling: automatic extensions and Raise and resume never exceed it.
        #[arg(long, requires = "name", value_parser = clap::value_parser!(u64).range(1..))]
        ceiling: Option<u64>,
        /// Remove the stored value and ceiling, so the limit is inherited again.
        #[arg(long, requires = "name", conflicts_with_all = ["value", "ceiling"])]
        reset: bool,
        /// Change the instance default that every project inherits, not this project.
        #[arg(long, requires = "name")]
        instance: bool,
    },
    /// Pause the runner and wait until it has exited; run resumes the same attempt.
    ///
    /// The worker stops and its scratch is cleaned; the attempt keeps its phase, changes
    /// and provider session. Nothing to pause is not an error.
    Pause {
        /// Pause runners for all registered projects in both ktask instances.
        #[arg(long, conflicts_with_all = ["project", "project_name"])]
        all: bool,
    },
    /// Pause every runner and close the TUIs in both ktask instances for an upgrade.
    Shutdown,
    /// List every registered project of this instance, from any working directory.
    ///
    /// Each line: ID, state, unfinished tasks, name, root, then the current task. States:
    /// running, needs_owner (approval, answer, prerequisite, failure or Human task), paused,
    /// ready, idle, missing (the root is no longer a directory). Never registers a project.
    Projects,
    /// Point a registered project at another folder; its tasks and history follow it.
    ///
    /// ktask moves no files: move or clone the repository first. Refused while the
    /// project's runner is alive or the folder already is a project.
    ProjectMove {
        /// Project ID, from `ktask projects`.
        id: i64,
        /// The existing folder the project now lives in.
        folder: PathBuf,
    },
    /// DANGER: permanently delete a project with all its tasks, attempts, output,
    /// evidence, usage and settings, and ktask's own files for it. Cannot be undone.
    ///
    /// Nothing in the project's folder is touched. Refused while its runner is alive.
    ProjectDelete {
        /// Project ID, from `ktask projects`.
        id: i64,
        /// The project's exact name, as confirmation.
        #[arg(long)]
        confirm: String,
    },
    /// Stop a running, paused, waiting or failed task: it returns to Pending.
    ///
    /// The worker stops, the attempt ends and its uncommitted changes are saved as a git
    /// stash named "ktask: task #ID attempt #N" (restore them with git stash pop). The next
    /// run starts fresh with full limits.
    Stop {
        #[command(flatten)]
        target: Target,
        /// Why; recorded with the attempt. Defaults to who stopped it.
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Stop and reap the current task's worker, stash unfinished changes, then run it
    /// fresh from the current HEAD. A retained real checkpoint is rechecked before delivery.
    Restart {
        #[command(flatten)]
        target: Target,
        /// Why; recorded with the stopped attempt.
        #[arg(long, default_value = "")]
        reason: String,
        /// Return once a background supervisor has started the fresh run.
        #[arg(long)]
        background: bool,
    },
    /// Mark a task done, whatever its state, overriding the supervisor's verdict.
    ///
    /// A live attempt is stopped first and its uncommitted changes are stashed as for stop;
    /// commit them before marking done to keep them in the tree.
    Done {
        #[command(flatten)]
        target: Target,
        /// Why; recorded with the task. Defaults to who marked it.
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Cancel a pending task: it moves to History. copy brings it back as a new task.
    Cancel {
        #[command(flatten)]
        target: Target,
        /// Why; recorded with the task. Defaults to who cancelled it.
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Mark a pending task as replaced by other tasks of this project.
    Supersede {
        #[command(flatten)]
        target: Target,
        /// Replacing task IDs, comma separated; at least one.
        #[arg(long, required = true, value_delimiter = ',', value_parser = positive)]
        by: Vec<i64>,
        /// Why; recorded with the task.
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Copy a done, cancelled or superseded task into the queue as a new pending task.
    Copy {
        #[command(flatten)]
        target: Target,
        /// Insert before this task ID instead of at the end.
        #[arg(long, value_parser = positive)]
        before: Option<i64>,
    },
    /// Answer the question a task needs input on; the task continues at once.
    ///
    /// An active queue session continues unless the task has a stop-after marker.
    Answer {
        #[command(flatten)]
        target: Target,
        /// The answer passed to the agent.
        #[arg(long, value_parser=nonempty)]
        text: String,
    },
    /// Declare a local prerequisite on the pending Current Task before its baseline.
    Require {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        requirement: RequirementArgs,
    },
    /// Probe unmet prerequisites locally. A successful result enables an explicit Run.
    DependencyRecheck {
        #[command(flatten)]
        target: Target,
    },
    /// Decline an unmet prerequisite and continue without it.
    DependencyDecline {
        #[command(flatten)]
        target: Target,
        /// Requirement ID from show or current.
        #[arg(long, value_parser = positive)]
        requirement: i64,
        /// Reason the prerequisite will not be provided.
        #[arg(long, value_parser = nonempty)]
        reason: String,
    },
    /// Add or update a project check: a shell command run from the project root.
    ///
    /// Every attempt must pass all enabled checks, for example: check-set build --command
    /// 'make check'. Checks cannot change while an attempt is live.
    CheckSet {
        /// Check name; an existing name is replaced.
        #[arg(value_parser=nonempty)]
        name: String,
        /// Shell command to run.
        #[arg(long, value_parser=nonempty)]
        command: String,
        /// Choose the timeout preset for this check. An explicit timeout overrides it.
        #[arg(long, value_parser=["full", "quick"])]
        class: Option<String>,
        /// Time allowed for one run of the check.
        #[arg(long, value_parser=positive)]
        timeout_ms: Option<i64>,
        /// Whether the command must emit a complete version 1 result report.
        #[arg(long, value_parser = ["optional", "required"])]
        report: Option<String>,
    },
    /// List enabled project checks.
    Checks,
    /// Set the project's default model for a role; only tasks added later use it.
    ///
    /// Roles: planning (used by breakdown), execution, review, validation, remediation,
    /// operator (agent reports; unset, it uses the remediation model).
    /// To change existing tasks, use edit --model ROLE=PROVIDER/MODEL.
    ModelDefault {
        /// planning, execution, review, validation, remediation or operator.
        #[arg(value_parser=nonempty)]
        role: String,
        /// codex, claude or opencode.
        #[arg(long, value_parser=nonempty)]
        provider: String,
        /// Model name, such as gpt-6-sol. Optional for claude, which defaults to sonnet.
        #[arg(long, value_parser=nonempty)]
        model: Option<String>,
        /// Reasoning effort passed to the provider, such as high.
        #[arg(long, value_parser=nonempty)]
        effort: Option<String>,
        /// Also make it the default that projects registered later start with.
        #[arg(long)]
        new_projects: bool,
    },
    /// Manage named role/model/effort profiles and see where each model comes from.
    ///
    /// A profile maps roles to models for the existing providers (codex, claude,
    /// opencode); it adds no provider and promises no model's availability. Models resolve
    /// through the user defaults (model-default --new-projects), the project's selected
    /// profile, the project's own overrides (model-default), then a task's own models.
    /// Profile changes affect only tasks defined afterwards; existing revisions and attempts
    /// keep their pinned models, and pending tasks change only through
    /// edit --apply-project-defaults.
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Manage work categories: the templates that tell AI turns how to execute, review,
    /// validate and remediate a kind of work.
    ///
    /// Built-in categories are code (project checks apply), documents and art (no checks).
    /// Save your own in the user scope, override any of them per project, pick one with
    /// `add --category NAME`, and see the effective prompt with `category preview`. A task
    /// revision pins the templates it was defined with; later edits reach only tasks
    /// defined afterwards. The supervisor's rules, evidence handling and response schema
    /// are not part of a category.
    Category {
        #[command(subcommand)]
        action: CategoryAction,
    },
    /// Manage review lenses: named specialist reviews a task can opt into.
    ///
    /// Built-in lenses are concurrency, security and simplicity. Save your own in the user
    /// scope, override any of them per project, choose the project's defaults with
    /// `lens defaults`, and select lenses on a task with `add --lens NAME` or
    /// `edit --lens NAME`. A task with lenses is reviewed once per lens, each in its own
    /// read-only session on the configured review model, instead of by the single ordinary
    /// review; all of them finish before one repair is requested. A revision pins the
    /// instructions it was defined with. The supervisor's rules are not part of a lens.
    Lens {
        #[command(subcommand)]
        action: LensAction,
    },
    /// List tasks in execution order (history: newest resolution first).
    List {
        /// Which tasks to list.
        #[arg(long, value_enum, default_value = "queue")]
        scope: Scope,
        /// Case-insensitive match on "#ID STATUS TITLE".
        #[arg(long)]
        search: Option<String>,
        /// Only tasks of this kind.
        #[arg(long, value_enum)]
        kind: Option<Kind>,
    },
    /// Show one task: definition, revisions, attempts with steps, usage, cost and reports.
    ///
    /// Draft appears as needs_approval in the JSON "state" field. Other values include
    /// pending, running, paused, needs_input, failed, done, cancelled and superseded.
    Show {
        /// Task ID.
        #[arg(value_parser = positive)]
        id: i64,
        /// Also list every file of truncated evidence with its size and checksum.
        #[arg(long)]
        manifest: bool,
    },
    /// Open a retained text artifact by ID (listed by show/current).
    Artifact {
        /// Artifact ID listed by show or current.
        #[arg(value_parser = positive)]
        id: i64,
    },
    /// Show the current task like show; prints null when the queue is empty.
    Current,
    /// Have an agent investigate this project and report what happened, or repair it.
    ///
    /// An agent fix (agent fix) repairs the project on request and records every change;
    /// see its help. An agent report is started by the owner and changes nothing: no file,
    /// task, attempt or setting. The agent runs on this host in a read-only sandbox with its own TMPDIR,
    /// under the time and cost limits of agent limits, with the operator model (model-default
    /// operator; unset, the remediation model). It reads ktask's records of the project, the
    /// project folder and Git state, and may probe the host. It works whether the runner is
    /// running, paused, failed or absent, and never touches a live attempt. The finished
    /// report states what happened, the cause with its references and proposed fix steps.
    Agent {
        #[command(subcommand)]
        action: AgentAction,
    },
    /// Add a task at the end of the queue (or --before ID). Ready unless --approval draft.
    ///
    /// Models and effort come from the project defaults (model-default) unless --model or
    /// --effort is given. New tasks allow 3 attempts and have no time limits.
    Add(Add),
    /// One command of a running agent fix (its callback only).
    #[command(hide = true)]
    #[command(name = "fix-command")]
    InFix {
        #[arg(last = true, required = true)]
        args: Vec<String>,
    },
    /// Append a follow-up draft to the queue from inside an attempt (worker callback only).
    FollowUp {
        /// Short title.
        #[arg(long, value_parser = nonempty)]
        title: String,
        /// The outcome wanted.
        #[arg(long, value_parser = nonempty)]
        goal: String,
        /// One acceptance criterion; repeat for each.
        #[arg(long, required = true, value_parser = nonempty)]
        criterion: Vec<String>,
    },
    /// Request a missing prerequisite from inside a live execution attempt (worker callback only).
    DependencyRequest {
        #[command(flatten)]
        requirement: RequirementArgs,
    },
    /// Change a task by appending a revision; unspecified fields are kept.
    ///
    /// The approval state is kept unless --approval is given. Edit is available for
    /// Pending, Draft, Paused, Needs input and Failed tasks. Use Stop to
    /// return a task in Needs dependency to Pending before editing.
    Edit {
        #[command(flatten)]
        target: Target,
        /// Edit the latest pending draft rather than the effective definition.
        #[arg(long)]
        pending: bool,
        #[command(flatten)]
        changes: Changes,
    },
    /// Move pending work before task --before; without it, to the end of the queue.
    Move {
        #[command(flatten)]
        target: Target,
        /// Task ID to move in front of.
        #[arg(long, value_parser = positive)]
        before: Option<i64>,
    },
    /// Approve the newest pending revision so it can run.
    Approve {
        #[command(flatten)]
        target: Target,
    },
    /// Reject the newest draft; an earlier ready revision remains usable.
    Reject {
        #[command(flatten)]
        target: Target,
        /// Why; recorded with the revision.
        #[arg(long, value_parser = nonempty)]
        reason: String,
    },
    /// Ask the planning model to review the project's unfinished tasks.
    ///
    /// Prepares pending drafts, returns recommendations and posts questions to task
    /// discussions while the snapshot is current. Drafts still need owner approval.
    QueueReview,
    /// Ask the planning model to split a task into ordered subtasks.
    ///
    /// Works on a pending task. With --apply the subtasks are added in its place and the
    /// original is superseded by them.
    Breakdown {
        #[command(flatten)]
        target: Target,
        /// Add the subtasks and supersede the original.
        #[arg(long)]
        apply: bool,
    },
    /// Preview or atomically import a ktask-tasks TSV file (v1 through v5).
    Import {
        /// TSV file written by export.
        file: PathBuf,
        /// Validate and list the tasks without changing anything.
        #[arg(long)]
        preview: bool,
        /// Insert before this task ID instead of at the end.
        #[arg(long, value_parser = positive)]
        before: Option<i64>,
    },
    /// Export task definitions as TSV (not an attempt or history backup).
    Export {
        /// Destination file.
        file: PathBuf,
        /// Which tasks to export.
        #[arg(long, value_enum, default_value = "queue")]
        scope: Scope,
        /// Explicit permission to replace an existing regular file.
        #[arg(long)]
        overwrite: bool,
    },
    /// Write this project's settings to one file, to move the project to another computer.
    ///
    /// Settings are everything configured that is not a task: checks, role models, profiles,
    /// custom categories and lenses with the default lenses, delivery, retention, project
    /// resource limits and ceilings, agent report and fix limits, network, baseline checks
    /// and preferences, plus what the project shares with the instance:
    /// user defaults, user categories and lenses. Paths inside the
    /// project are written relative to its root. History, attempts, evidence, usage and cost
    /// are not part of the file, nor are installed prerequisites and credentials; export
    /// tasks with `export`. Only reads, so it works while the runner is running.
    SettingsExport {
        /// Destination file, a readable, versioned JSON document. Keep it outside the
        /// project: an untracked file stops the next run.
        file: PathBuf,
        /// Explicit permission to replace an existing regular file.
        #[arg(long)]
        overwrite: bool,
    },
    /// Apply a settings file to the project of --project or the current directory.
    ///
    /// Registers the folder, which must be the root of a Git repository, when it is not a
    /// project yet. Applies everything or nothing. Replaces the settings the file names and
    /// keeps the rest; tasks and history are never touched, and existing tasks keep their
    /// revisions. Paths are resolved against this folder; absolute paths outside the project
    /// are kept and listed for you to confirm. Settings marked "shared" apply to every
    /// project of the instance. Changing what a running attempt uses (checks, delivery,
    /// agent network, baseline checks, planner approval, retention, resource
    /// limits) requires the runner to be paused.
    SettingsImport {
        /// File written by settings-export.
        file: PathBuf,
        /// Print what would be added, changed or left, the folder, the rewritten paths and
        /// the missing programs and models, without changing anything.
        #[arg(long)]
        preview: bool,
    },
    /// Read events (progress, results, waits, changes) in ascending ID order.
    ///
    /// Poll with --after set to the previous reply's next_after to follow a run.
    Events {
        /// Return events with a larger ID than this.
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(i64).range(0..))]
        after: i64,
        /// Maximum events to return (1 to 1000).
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(i64).range(1..=1000))]
        limit: i64,
    },
    /// Project counts, active and waiting time, recorded token usage, and cost.
    Stats,
}

#[derive(Subcommand)]
pub enum KnowledgeAction {
    /// Search verified project and instance-shared guidance.
    Search {
        /// Words to match against guidance, titles and applicability. Omit to browse.
        #[arg(default_value = "")]
        query: String,
        /// Maximum number of summaries to return (1 to 20).
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..=20))]
        limit: u32,
        /// Include proposals, conflicts and archived guidance for owner inspection.
        #[arg(long)]
        all: bool,
    },
    /// Open one entry by its stable ID.
    Get {
        /// Stable entry ID from search.
        id: String,
        /// Include inactive entries and show conflicts and decision history.
        #[arg(long)]
        all: bool,
    },
    /// Propose one reusable decision or fix against a current source.
    Propose {
        /// Whether the entry records a decision or a proven fix.
        #[arg(long, value_enum)]
        kind: KnowledgeKind,
        /// Stable lowercase key shared by claims about the same decision or fix.
        #[arg(long)]
        topic: String,
        /// Short title shown in search results.
        #[arg(long)]
        title: String,
        /// Describe where and when the guidance applies.
        #[arg(long)]
        applicability: String,
        /// Exact lowercase version label. Omit for guidance that applies across versions.
        #[arg(long, default_value = "")]
        version_scope: String,
        /// Exact lowercase environment label. Omit for guidance that applies across environments.
        #[arg(long, default_value = "")]
        environment_scope: String,
        /// The decision to follow or the fix to reuse.
        #[arg(long)]
        guidance: String,
        /// Why the guidance matters beyond the originating task.
        #[arg(long)]
        reusable_because: String,
        /// What kind of evidence the source points to.
        #[arg(long, value_enum)]
        source_kind: KnowledgeSource,
        /// Repository-relative file, full commit ID, or task/message.
        #[arg(long)]
        source: String,
    },
    /// Admit a source-backed claim after confirming its applicability and reusable value.
    Approve {
        /// Stable ID of the entry to approve.
        id: String,
        /// Why the evidence supports using this guidance in the project.
        #[arg(long)]
        reason: String,
    },
    /// Withdraw a claim while retaining its sources and history.
    Archive {
        /// Stable ID of the entry to archive.
        id: String,
        /// Why the guidance should be withdrawn.
        #[arg(long)]
        reason: String,
    },
    /// Preview or save an entry in place. Choose "This project" (default) or
    /// "All my projects on this instance". Saving as project-only withdraws its publication.
    Save {
        /// Stable ID of a project entry, including a proposal from a task discussion.
        id: String,
        /// project = This project, instance = All my projects on this instance.
        #[arg(long, value_enum, default_value = "project")]
        scope: KnowledgeScope,
        /// Replacement title shown in search results.
        #[arg(long)]
        title: Option<String>,
        /// Exact replacement wording to preview and save.
        #[arg(long)]
        guidance: Option<String>,
        /// Where the revised guidance applies.
        #[arg(long)]
        applicability: Option<String>,
        /// Replacement rationale for reusing this guidance.
        #[arg(long)]
        reusable_because: Option<String>,
        /// Agent role for automatic inclusion. Omit to keep the current setting.
        #[arg(long, value_enum)]
        role: Option<crate::application::knowledge::Audience>,
        /// Exact work category for automatic inclusion. Set to empty to clear it.
        #[arg(long)]
        category: Option<String>,
        /// Task words for automatic inclusion. Omit to use the topic of a new entry.
        #[arg(long)]
        keywords: Option<String>,
        /// Registered project name to exclude. Repeat to replace the exception list.
        #[arg(long, conflicts_with = "clear_exceptions")]
        except_project: Vec<String>,
        /// Clear the entry's project exceptions.
        #[arg(long)]
        clear_exceptions: bool,
        /// Why the evidence supports this wording, scope, or withdrawal.
        #[arg(long)]
        reason: String,
        /// Apply the exact preview with this token. Omit for a read-only preview.
        #[arg(long, value_name = "TOKEN")]
        apply: Option<String>,
    },
    /// Write a versioned JSON file containing only selected IDs.
    Export {
        /// Destination for the versioned JSON file.
        file: std::path::PathBuf,
        /// Stable IDs of the entries to include.
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Preview import into the selected project, or apply the previewed rules.
    Import {
        /// Versioned JSON file produced by knowledge export.
        file: std::path::PathBuf,
        /// Apply the import to the selected project. Omit to preview changes.
        #[arg(long)]
        apply: bool,
        /// Preserve divergent edits as separate claims. The default refuses those imports.
        #[arg(long)]
        keep_both: bool,
    },
    /// Show the periodic planning review schedule, or set its interval in hours (0 disables it).
    Schedule {
        /// Hours between reviews. Use 0 to disable review or omit to show the schedule.
        #[arg(long, value_parser = clap::value_parser!(i64).range(0..=8760))]
        hours: Option<i64>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum KnowledgeScope {
    Project,
    Instance,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum KnowledgeKind {
    Decision,
    Fix,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum KnowledgeSource {
    File,
    Commit,
    Discussion,
}

#[derive(Subcommand)]
pub enum DiscussionAction {
    /// Start an independent topic. Questions request a planner reply.
    Topic {
        /// Title of the new topic.
        title: String,
        #[command(flatten)]
        message: DiscussionMessage,
    },
    /// Append a message. An answer names the question it answers with --reply-to.
    Reply {
        /// ID of the topic to reply to, from discussion.
        #[arg(value_parser = positive)]
        topic: i64,
        #[command(flatten)]
        message: DiscussionMessage,
    },
    /// Promote a message and keep its link to the original discussion.
    Promote {
        /// ID of the message to promote, from discussion.
        #[arg(value_parser = positive)]
        message: i64,
        /// Title of the promoted topic.
        title: String,
    },
    /// Ask the planner to challenge the task or a proposed design in a topic.
    Challenge {
        /// ID of the topic where the critique will appear.
        #[arg(value_parser = positive)]
        topic: i64,
        /// Describe the task or design for the planner to challenge.
        body: String,
    },
}

#[derive(Args)]
pub struct DiscussionMessage {
    /// Text of the message to post.
    pub body: String,
    /// Classify the message. A question requests a planner reply.
    #[arg(long, default_value = "comment", value_parser = clap::builder::PossibleValuesParser::new(
        crate::application::discussion::MessageKind::OWNER.iter().map(|kind| kind.as_str())
    ))]
    pub kind: String,
    /// ID of the message being answered or discussed. Required for an answer.
    #[arg(long, value_parser = positive)]
    pub reply_to: Option<i64>,
    /// Request a planner response even when the task is idle.
    #[arg(long)]
    pub plan: bool,
}

#[derive(Args)]
pub struct Target {
    /// Task ID.
    #[arg(value_parser = positive)]
    pub id: i64,
    /// Reject if the task changed since the version returned by show/list.
    #[arg(long, value_parser = positive)]
    pub if_version: Option<i64>,
}

#[derive(Args)]
pub struct RequirementArgs {
    /// Local prerequisite kind. Supported probes cover executable and capability.
    #[arg(long, value_parser = ["executable", "capability", "sdk_component", "registered_tool"])]
    pub kind: String,
    /// Executable name/path, or absolute capability path.
    #[arg(long, value_parser = nonempty)]
    pub item: String,
    /// Minimum acceptable version by default. Requires --version-reason.
    #[arg(long)]
    pub version: Option<String>,
    /// Use exact equality or an inclusive maximum when the project requires it.
    #[arg(long, value_enum)]
    pub version_bound: Option<crate::application::dependency::VersionBound>,
    /// Quote the project file or failing command that explains the version bound.
    #[arg(long)]
    pub version_reason: Option<String>,
    /// Where this prerequisite is needed: task, project or host.
    #[arg(long, value_parser = ["task", "project", "host"])]
    pub scope: String,
    /// Workflow stage affected by the missing prerequisite.
    #[arg(long, value_parser = ["baseline", "execution", "check", "review", "validation"])]
    pub stage: String,
    /// A bounded, concrete reproduction of the missing prerequisite.
    #[arg(long, value_parser = nonempty)]
    pub reproduction: String,
}

impl RequirementArgs {
    pub fn requirement(&self) -> crate::application::dependency::Requirement {
        crate::application::dependency::Requirement {
            kind: self.kind.clone(),
            item: self.item.clone(),
            version: self.version.clone(),
            version_bound: self.version_bound.unwrap_or_default(),
            version_reason: self.version_reason.clone(),
            scope: self.scope.clone(),
            stage: self.stage.clone(),
            reproduction: self.reproduction.clone(),
        }
    }
}

#[derive(Args)]
pub struct Add {
    /// Short title.
    #[arg(long, value_parser = nonempty)]
    pub title: String,
    /// The outcome wanted, not the implementation steps.
    #[arg(long, value_parser = nonempty)]
    pub goal: String,
    /// One verifiable acceptance criterion; repeat for each.
    #[arg(long, required = true, value_parser = nonempty)]
    pub criterion: Vec<String>,
    /// Who does the work.
    #[arg(long, value_enum, default_value = "ai")]
    pub kind: Kind,
    /// Work category whose templates drive the AI turns (see `category list`); the default
    /// follows the kind: code for ai, documents for docs.
    #[arg(long, value_parser = nonempty)]
    pub category: Option<String>,
    #[command(flatten)]
    pub lenses: LensChoice,
    /// ready may run at once; draft waits for approve.
    #[arg(long, value_enum, default_value = "ready")]
    pub approval: Approval,
    /// Insert before this task ID instead of at the end.
    #[arg(long, value_parser = positive)]
    pub before: Option<i64>,
    #[command(flatten)]
    pub settings: Settings,
}

#[derive(Args, Default)]
pub struct Changes {
    /// Copy the project's current effective models (user defaults, selected profile, project overrides) into a new task revision.
    #[arg(long)]
    pub apply_project_defaults: bool,
    /// Show each effective project model without changing the task.
    #[arg(long, conflicts_with = "apply_project_defaults")]
    pub preview_project_defaults: bool,
    /// New title.
    #[arg(long, value_parser = nonempty)]
    pub title: Option<String>,
    /// New goal.
    #[arg(long, value_parser = nonempty)]
    pub goal: Option<String>,
    /// Replaces the full criterion list when supplied; repeat for multiple criteria.
    #[arg(long, value_parser = nonempty)]
    pub criterion: Vec<String>,
    /// New kind. Without --category the kind's default category applies again.
    #[arg(long, value_enum)]
    pub kind: Option<Kind>,
    /// New work category, pinned with its current templates by the new revision.
    #[arg(long, value_parser = nonempty)]
    pub category: Option<String>,
    #[command(flatten)]
    pub lenses: LensChoice,
    /// Store the revision as ready or draft; kept from the edited revision by default.
    #[arg(long, value_enum)]
    pub approval: Option<Approval>,
    #[command(flatten)]
    pub settings: Settings,
}

/// A task's review lenses: opt-in specialist reviews that replace the ordinary single review.
#[derive(Args, Default)]
pub struct LensChoice {
    /// Review through this lens (see `lens list`); repeat for several, reviewed in the order
    /// given. Without --lens or --no-lenses a new task takes the project's default lenses
    /// (`lens defaults`) and an edited task keeps its own.
    #[arg(long = "lens", value_parser = nonempty)]
    pub lens: Vec<String>,
    /// Keep the ordinary single review, whatever the project's default lenses are.
    #[arg(long = "no-lenses", conflicts_with = "lens")]
    pub none: bool,
}

impl LensChoice {
    /// The selection this asks for; `None` leaves the choice to the default.
    pub fn selection(&self) -> Option<Vec<String>> {
        if self.none {
            Some(Vec::new())
        } else {
            (!self.lens.is_empty()).then(|| self.lens.clone())
        }
    }
}

#[derive(Args, Default)]
pub struct Settings {
    /// ROLE=PROVIDER/MODEL, such as review=codex/gpt-6-sol; repeat per role.
    /// Roles: execution, review, validation, remediation.
    #[arg(long, value_parser = model_setting)]
    pub model: Vec<ModelSetting>,
    /// ROLE=EFFORT or ROLE=none. Omitted effort is preserved.
    #[arg(long, value_parser = effort_setting)]
    pub effort: Vec<EffortSetting>,
    /// Remove a role's model and effort. Execution needs all four roles configured.
    #[arg(long, value_parser = role)]
    pub clear_model: Vec<usize>,
    /// Positive count or unlimited. New tasks default to 3.
    #[arg(long, value_parser = limit)]
    pub attempt_limit: Option<Limit>,
    /// Consecutive fresh full-suite runs required after work. Defaults to 1 (allows reuse).
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
    pub check_runs: Option<i64>,
    /// Positive task-wide active milliseconds or unlimited. New tasks default to unlimited.
    #[arg(long, value_parser = limit)]
    pub timeout_ms: Option<Limit>,
    /// Task limit, active time across all attempts: off, on (6 h) or a duration such as 8h.
    #[arg(long, value_parser = task_limit, conflicts_with = "timeout_ms")]
    pub task_limit: Option<Limit>,
    /// Stage limit, one agent turn without a result: off, on (30 min) or a duration such as 45m.
    #[arg(long, value_parser = stage_limit)]
    pub stage_limit: Option<Limit>,
}
#[derive(Clone)]
pub struct ProfileModel {
    pub role: usize,
    pub provider: String,
    pub model: String,
}
#[derive(Clone)]
pub struct ProfileEffort {
    pub role: usize,
    pub effort: Option<String>,
}
#[derive(Clone)]
pub struct ModelSetting {
    pub role: usize,
    pub provider: String,
    pub model: String,
}
#[derive(Clone)]
pub struct EffortSetting {
    pub role: usize,
    pub effort: Option<String>,
}
#[derive(Clone, Copy)]
pub struct Limit(pub Option<i64>);
fn parse_observed_launch(
    s: &str,
) -> Result<crate::application::session::ObservedLaunch, serde_json::Error> {
    serde_json::from_str(s)
}

fn positive(s: &str) -> Result<i64, String> {
    s.parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| "expected a positive integer".into())
}
fn nonempty(s: &str) -> Result<String, String> {
    if s.trim().is_empty() {
        Err("value must not be blank".into())
    } else {
        Ok(s.into())
    }
}
fn duration_limit(s: &str, standard: i64) -> Result<Limit, String> {
    if s.eq_ignore_ascii_case("on") {
        return Ok(Limit(Some(standard)));
    }
    crate::application::limits::parse(s).map(Limit)
}
fn task_limit(s: &str) -> Result<Limit, String> {
    duration_limit(s, crate::application::limits::TASK_LIMIT_MS)
}
fn stage_limit(s: &str) -> Result<Limit, String> {
    duration_limit(s, crate::application::limits::STAGE_LIMIT_MS)
}
fn limit(s: &str) -> Result<Limit, String> {
    if s == "unlimited" {
        Ok(Limit(None))
    } else {
        positive(s).map(|n| Limit(Some(n)))
    }
}
fn role(s: &str) -> Result<usize, String> {
    crate::application::ROLES
        .iter()
        .position(|r| *r == s)
        .ok_or_else(|| "expected execution, review, validation, or remediation".into())
}
fn model_role(s: &str) -> Result<usize, String> {
    crate::application::configuration::MODEL_ROLES
        .iter()
        .position(|r| *r == s)
        .ok_or_else(|| {
            "expected planning, execution, review, validation, remediation or operator".into()
        })
}
fn profile_model(s: &str) -> Result<ProfileModel, String> {
    let (r, value) = s.split_once('=').ok_or("expected ROLE=PROVIDER/MODEL")?;
    let (provider, model) = crate::application::ModelConfig::split_identifier(value)?;
    Ok(ProfileModel {
        role: model_role(r)?,
        provider,
        model,
    })
}
fn profile_effort(s: &str) -> Result<ProfileEffort, String> {
    let (r, value) = s
        .split_once('=')
        .ok_or("expected ROLE=EFFORT or ROLE=none")?;
    Ok(ProfileEffort {
        role: model_role(r)?,
        effort: if value == "none" {
            None
        } else {
            Some(nonempty(value)?)
        },
    })
}
fn model_setting(s: &str) -> Result<ModelSetting, String> {
    let (r, value) = s.split_once('=').ok_or("expected ROLE=PROVIDER/MODEL")?;
    let (provider, model) = crate::application::ModelConfig::split_identifier(value)?;
    Ok(ModelSetting {
        role: role(r)?,
        provider,
        model,
    })
}
fn effort_setting(s: &str) -> Result<EffortSetting, String> {
    let (r, value) = s
        .split_once('=')
        .ok_or("expected ROLE=EFFORT or ROLE=none")?;
    Ok(EffortSetting {
        role: role(r)?,
        effort: if value == "none" {
            None
        } else {
            Some(nonempty(value)?)
        },
    })
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    /// The help is the reference other tools and agents read, so nothing visible goes
    /// undocumented.
    #[test]
    fn every_visible_command_and_argument_has_help() {
        fn walk(command: &clap::Command, path: &str, missing: &mut Vec<String>) {
            for arg in command.get_arguments() {
                let builtin = matches!(arg.get_id().as_str(), "help" | "version");
                if !arg.is_hide_set() && !builtin && arg.get_help().is_none() {
                    missing.push(format!("{path} --{}", arg.get_id()));
                }
            }
            for sub in command.get_subcommands().filter(|s| !s.is_hide_set()) {
                let name = format!("{path} {}", sub.get_name());
                if sub.get_name() != "help" && sub.get_about().is_none() {
                    missing.push(name.clone());
                }
                walk(sub, &name, missing);
            }
        }
        let command = Cli::command();
        command.clone().debug_assert();
        let mut missing = Vec::new();
        walk(&command, "ktask", &mut missing);
        assert!(missing.is_empty(), "missing help: {missing:?}");
    }
}

#[derive(Subcommand)]
pub enum LensAction {
    /// List the lenses this project can choose, each from the scope that wins.
    List,
    /// Show a lens: where it comes from and its instructions.
    Show {
        /// Lens name (case-insensitive).
        #[arg(value_parser = nonempty)]
        name: String,
        /// Show one scope's definition instead of the effective one.
        #[arg(long, value_enum)]
        scope: Option<CategoryScope>,
    },
    /// Create or change a lens in the user or project scope.
    ///
    /// The first save of a name in a scope starts from the lens it would override (project
    /// over user over built-in) and a brand-new name needs --instructions. Instructions use
    /// {{title}}, {{goal}}, {{criteria}}, {{category}} and {{context}} (see `category
    /// placeholders`); pass @PATH to read them from a file. Only tasks defined afterwards use
    /// the change.
    Save {
        /// Lens name: letters, digits, spaces, '-', '_' or '.', at most 64 characters.
        #[arg(value_parser = nonempty)]
        name: String,
        /// Where to save it.
        #[arg(long, value_enum, default_value = "user")]
        scope: CategoryScope,
        /// One line saying what the lens looks for.
        #[arg(long)]
        description: Option<String>,
        /// The review instructions, or @PATH.
        #[arg(long)]
        instructions: Option<String>,
        /// Reject a stale save; the version comes from show or list.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Delete a user or project lens so the name inherits again.
    ///
    /// Tasks that already pinned the lens keep their copy.
    Delete {
        /// Lens name.
        #[arg(value_parser = nonempty)]
        name: String,
        /// The scope to delete from.
        #[arg(long, value_enum, default_value = "user")]
        scope: CategoryScope,
        /// Reject a stale delete.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Show or set the lenses new tasks of this project select, in review order.
    ///
    /// Without options the current defaults are shown. Existing tasks keep the lenses their
    /// revisions pinned; a task can always override the defaults.
    Defaults {
        /// Replace the defaults with these lenses, in review order.
        #[arg(long = "set", value_parser = nonempty, num_args = 1.., conflicts_with = "clear")]
        set: Vec<String>,
        /// Remove the defaults: new tasks use the ordinary single review.
        #[arg(long)]
        clear: bool,
        /// Reject the change if the defaults are no longer these lenses (comma separated,
        /// as shown by `lens defaults`); an empty value means none.
        #[arg(long, value_delimiter = ',')]
        if_current: Option<Vec<String>>,
    },
    /// Show the effective prompt of a lens review, with runtime-only parts labelled.
    ///
    /// With --task, the task's title, goal and criteria are filled in and its category is
    /// used; otherwise an example task is.
    Preview {
        /// Lens name; with --task, defaults to the task's first pinned lens.
        #[arg(value_parser = nonempty, required_unless_present = "task")]
        name: Option<String>,
        /// Preview this task's content and category.
        #[arg(long, value_parser = positive)]
        task: Option<i64>,
    },
}

/// A scope of work categories on the command line.
#[derive(Clone, Copy, ValueEnum)]
pub enum CategoryScope {
    /// Every project of this instance.
    User,
    /// This project only; overrides the user scope and the built-in categories.
    Project,
    /// Compiled-in defaults (read only).
    #[value(name = "built-in")]
    BuiltIn,
}

impl From<CategoryScope> for crate::application::categories::Scope {
    fn from(value: CategoryScope) -> Self {
        match value {
            CategoryScope::User => Self::User,
            CategoryScope::Project => Self::Project,
            CategoryScope::BuiltIn => Self::BuiltIn,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum CategoryRole {
    Execution,
    Review,
    Validation,
    Remediation,
}

#[derive(Subcommand)]
pub enum CategoryAction {
    /// List the categories this project can choose, each from the scope that wins.
    List,
    /// Show a category: where it comes from, whether checks apply and every template.
    Show {
        /// Category name (case-insensitive).
        #[arg(value_parser = nonempty)]
        name: String,
        /// Show one scope's definition instead of the effective one.
        #[arg(long, value_enum)]
        scope: Option<CategoryScope>,
    },
    /// Create or change a category in the user or project scope.
    ///
    /// The first save of a name in a scope starts from the category it would override
    /// (project over user over built-in) or from --from, and a brand-new name must supply
    /// all four templates and --checks or --no-checks. Later saves change only what is
    /// given. Templates use {{title}}, {{goal}}, {{criteria}}, {{category}} and {{context}};
    /// see `category placeholders`. Pass @PATH to read a template from a file. Placeholders
    /// are checked on save. Only tasks defined afterwards use the change.
    Save {
        /// Category name: letters, digits, spaces, '-', '_' or '.', at most 64 characters.
        #[arg(value_parser = nonempty)]
        name: String,
        /// Where to save it.
        #[arg(long, value_enum, default_value = "user")]
        scope: CategoryScope,
        /// Start a new definition from this category.
        #[arg(long, value_parser = nonempty)]
        from: Option<String>,
        /// One line saying what the category is for.
        #[arg(long)]
        description: Option<String>,
        /// The project's checks gate this work.
        #[arg(long, conflicts_with = "no_checks")]
        checks: bool,
        /// The project's checks do not apply to this work.
        #[arg(long)]
        no_checks: bool,
        /// Template for the execution turn, or @PATH.
        #[arg(long)]
        execution: Option<String>,
        /// Template for review turns, or @PATH.
        #[arg(long)]
        review: Option<String>,
        /// Template for validation turns, or @PATH.
        #[arg(long)]
        validation: Option<String>,
        /// Template for the remediator and repair turns, or @PATH.
        #[arg(long)]
        remediation: Option<String>,
        /// Reject a stale save; the version comes from show or list.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Delete a user or project category so the name inherits again.
    ///
    /// Tasks that already pinned the category keep their copy.
    Delete {
        /// Category name.
        #[arg(value_parser = nonempty)]
        name: String,
        /// The scope to delete from.
        #[arg(long, value_enum, default_value = "user")]
        scope: CategoryScope,
        /// Reject a stale delete.
        #[arg(long)]
        if_version: Option<i64>,
    },
    /// Show the effective prompt a role would get, with runtime-only parts labelled.
    ///
    /// With --task, the task's title, goal and criteria are filled in; otherwise an example
    /// task is used. The supervisor's rules are shown first because no category can edit
    /// them. Context and the worker callback only exist while a turn runs.
    Preview {
        /// Category name; with --task, defaults to the category the task pinned.
        #[arg(value_parser = nonempty, required_unless_present = "task")]
        name: Option<String>,
        /// Preview this task's content, and its pinned templates unless a name is given.
        #[arg(long, value_parser = positive)]
        task: Option<i64>,
        /// One role only; default all four.
        #[arg(long, value_enum)]
        role: Option<CategoryRole>,
        /// Preview one scope's definition instead of the effective one.
        #[arg(long, value_enum, conflicts_with = "task")]
        scope: Option<CategoryScope>,
    },
    /// List the placeholders templates may use.
    Placeholders,
}
