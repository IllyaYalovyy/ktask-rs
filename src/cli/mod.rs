mod args;
mod category;
mod discussion;
mod evidence;
mod execute;
pub(crate) mod knowledge;
mod lens;
mod output;
mod pause_all;
mod profile;
mod report;

use crate::{
    application::{self, Service},
    instance::Instance,
    storage::{self, Database},
};
use args::{Cli, Command};
use clap::{CommandFactory, FromArgMatches};
use serde_json::json;
use std::{
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

/// The status a shell reports for a process ended by SIGPIPE.
const SIGPIPE_EXIT: u8 = 141;

pub(super) struct Failure {
    pub status: u8,
    pub code: &'static str,
    pub message: String,
}
impl Failure {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            status: 2,
            code: "usage",
            message: message.into(),
        }
    }
    /// The reader of stdout went away (`| head`): like other tools, stop without a word.
    fn closed_output() -> Self {
        Self {
            status: SIGPIPE_EXIT,
            code: "closed_output",
            message: String::new(),
        }
    }
    fn missing(message: impl Into<String>) -> Self {
        Self {
            status: 3,
            code: "not_found",
            message: message.into(),
        }
    }
}
impl From<storage::Error> for Failure {
    fn from(error: storage::Error) -> Self {
        let (status, code) = match &error {
            storage::Error::Conflict(_)
            | storage::Error::Breach(_)
            | storage::Error::Capacity(_) => (4, "conflict"),
            storage::Error::Incompatible(_) => (1, "incompatible_database"),
            storage::Error::Io(_) => (1, "io"),
            storage::Error::Sql(_) => (1, "database"),
        };
        // The code already names a conflict; its message is the reason alone.
        let message = error.into_message();
        Self {
            status,
            code,
            message,
        }
    }
}
impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self {
            status: 1,
            code: "io",
            message: error.to_string(),
        }
    }
}
type Result<T> = std::result::Result<T, Failure>;

pub fn launch(instance: Instance) -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().collect();
    let requested_json = arguments
        .iter()
        .skip(1)
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");
    let command = Cli::command()
        .name(crate::PRODUCT)
        .bin_name(instance.name())
        .version(instance.version());
    let matches = match command.try_get_matches_from(arguments) {
        Ok(matches) => matches,
        Err(error) if !error.use_stderr() => {
            return match error.print() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                    report(Failure::closed_output(), requested_json)
                }
                Err(error) => report(error.into(), requested_json),
            };
        }
        Err(error) => return report(Failure::usage(error.to_string()), requested_json),
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(error) => return report(Failure::usage(error.to_string()), requested_json),
    };
    let result = run(instance, &cli);
    // A JSON error stays one object, so the warning joins the error's message.
    let warning = storage::take_open_warning();
    match result {
        Ok(()) => {
            if let Some(warning) = warning {
                note!("{warning}");
            }
            ExitCode::SUCCESS
        }
        Err(mut error) => {
            if let Some(warning) = warning {
                error.message.push('\n');
                error.message.push_str(&warning);
            }
            report(error, cli.json)
        }
    }
}

fn report(error: Failure, json_output: bool) -> ExitCode {
    if error.code == "closed_output" {
        return ExitCode::from(error.status);
    }
    let mut stderr = io::stderr().lock();
    // Never panic again if the error stream is itself closed.
    if json_output {
        let _ = writeln!(
            stderr,
            "{}",
            json!({"schema_version":1,"ok":false,"error":{"code":error.code,"message":error.message}})
        );
    } else {
        let _ = writeln!(
            stderr,
            "{}: {}",
            error.code,
            output::safe(&error.message).replace("\\n", "\n")
        );
    }
    ExitCode::from(error.status)
}
fn emit(reply: output::Reply, json_output: bool) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let written = if json_output {
        writeln!(
            stdout,
            "{}",
            json!({"schema_version":1,"ok":true,"data":reply.data})
        )
    } else {
        write!(stdout, "{}", reply.text)
    }
    .and_then(|()| stdout.flush());
    written.map_err(|error| match error.kind() {
        io::ErrorKind::BrokenPipe => Failure::closed_output(),
        _ => error.into(),
    })
}

/// Lists every registered project without creating a database or selecting a project.
fn projects(paths: &crate::instance::Paths) -> Result<output::Reply> {
    let listed = match Database::open_existing(paths)? {
        Some(db) => crate::runner::registration::listed(paths, &db)?,
        None => Vec::new(),
    };
    let mut text = String::new();
    let mut data = Vec::new();
    for row in &listed {
        let project = &row.project;
        let attention = row.attention().name();
        let current = project.current.as_ref();
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            project.id,
            attention,
            project.queued,
            output::safe(&project.name),
            output::safe(&project.root.to_string_lossy()),
            current.map_or("-".into(), |task| format!(
                "#{} {} · {}{}",
                task.id,
                task.facts.phase.label(),
                output::safe(&task.title),
                row.situation.as_ref().map_or_else(String::new, |s| {
                    if s.label() == task.facts.phase.label() {
                        String::new()
                    } else {
                        format!(
                            " · {}{}",
                            output::safe(s.label()),
                            s.detail()
                                .map_or(String::new(), |detail| format!(" · {detail}"))
                        )
                    }
                })
            )),
        ));
        data.push(json!({
            "id": project.id,
            "name": project.name,
            "root": project.root.to_string_lossy(),
            "state": attention,
            "runner_alive": row.runner_alive,
            "situation": row.situation.as_ref().map(|s| s.report()),
            "queued": project.queued,
            "finished": project.finished,
            "current": current.map(|task| json!({
                "id": task.id,
                "title": task.title,
                "kind": task.facts.kind.as_str(),
                "state": task.facts.phase,
            })),
        }));
    }
    if listed.is_empty() {
        text.push_str("No projects.\n");
    }
    Ok(output::Reply {
        data: json!({"projects": data, "count": listed.len()}),
        text,
    })
}

/// The instance database for a project command that must not create storage.
fn registry_database(paths: &crate::instance::Paths, id: i64) -> Result<Database> {
    Database::open_existing(paths)?.ok_or_else(|| {
        crate::storage::Error::Conflict(format!("Project {id} is not registered")).into()
    })
}

fn project_move(instance: Instance, id: i64, folder: &std::path::Path) -> Result<output::Reply> {
    let paths = instance.paths()?;
    let mut db = registry_database(&paths, id)?;
    let folder = std::path::absolute(folder)?;
    let root = crate::application::registry::relocate(&mut db, &paths, id, &folder)?;
    Ok(output::Reply {
        text: format!("Project {id} moved to {}\n", root.display()),
        data: json!({"id": id, "root": root.to_string_lossy()}),
    })
}

fn project_delete(instance: Instance, id: i64, confirm: &str) -> Result<output::Reply> {
    let paths = instance.paths()?;
    let mut db = registry_database(&paths, id)?;
    let removed = crate::application::registry::remove(&mut db, &paths, id, confirm)?;
    let mut text = format!(
        "Deleted project {} ({}): {} tasks, {} attempts. {} was not touched.\n",
        removed.id,
        output::safe(&removed.name),
        removed.tasks,
        removed.attempts,
        removed.root.display()
    );
    for leftover in &removed.leftovers {
        text.push_str(&format!("not removed: {}\n", output::safe(leftover)));
    }
    Ok(output::Reply {
        text,
        data: json!({
            "id": removed.id,
            "name": removed.name,
            "root": removed.root.to_string_lossy(),
            "tasks": removed.tasks,
            "attempts": removed.attempts,
            "leftovers": removed.leftovers,
        }),
    })
}

/// Who a CLI command records its changes as.
fn actor(cli: &Cli) -> application::Actor {
    application::Actor {
        kind: if matches!(cli.actor_kind, Some(args::ActorKind::Ai)) {
            application::ActorKind::Ai
        } else {
            application::ActorKind::Human
        },
        name: cli.actor.clone().unwrap_or_else(|| "owner".into()),
    }
}

fn run(instance: Instance, cli: &Cli) -> Result<()> {
    if let Some(Command::Evidence {
        file,
        offset,
        limit,
        search,
    }) = &cli.command
    {
        let data = evidence::read(file, *offset, *limit as usize, search.as_deref())?;
        return emit(
            output::Reply {
                text: format!("{}\n", data),
                data,
            },
            cli.json,
        );
    }
    validate(cli)?;
    if cli.paths {
        let paths = instance.paths()?;
        if cli.json {
            for path in [
                &paths.executable,
                &paths.state,
                &paths.config,
                &paths.cache,
                &paths.data,
                &paths.runtime,
            ] {
                if path.to_str().is_none() {
                    return Err(Failure::usage(
                        "--json requires UTF-8 paths; use --paths without --json for native paths",
                    ));
                }
            }
            return emit(
                output::Reply {
                    data: json!({"instance":instance.name(),"executable":paths.executable,"state":paths.state,"config":paths.config,"cache":paths.cache,"data":paths.data,"runtime":paths.runtime}),
                    text: String::new(),
                },
                true,
            );
        }
        return emit(
            output::Reply {
                data: json!(null),
                text: paths.text(instance),
            },
            false,
        );
    }
    match cli.command {
        Some(Command::Pause { all: true }) => {
            return emit(pause_all::run(false, &actor(cli))?, cli.json);
        }
        Some(Command::Shutdown) => return emit(pause_all::run(true, &actor(cli))?, cli.json),
        Some(Command::Projects) => return emit(projects(&instance.paths()?)?, cli.json),
        Some(Command::ProjectMove { id, ref folder }) => {
            return emit(project_move(instance, id, folder)?, cli.json);
        }
        Some(Command::ProjectDelete { id, ref confirm }) => {
            return emit(project_delete(instance, id, confirm)?, cli.json);
        }
        _ => {}
    }
    let root = cli.project.clone().map_or_else(std::env::current_dir, Ok)?;
    let Some(command) = &cli.command else {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(Failure::usage(
                "The TUI needs a terminal; use list, current, or --help for CLI commands",
            ));
        }
        let explicit = cli.project.is_some() || cli.project_name.is_some();
        crate::launch_tui(
            instance,
            &root,
            cli.project_name.as_deref(),
            explicit,
            cli.demo,
        )?;
        return Ok(());
    };
    if let Command::FollowUp {
        title,
        goal,
        criterion,
    } = command
    {
        use crate::application::Filing;
        let reply = match crate::runner::callback::file(
            cli.worker_token.as_deref().unwrap_or_default(),
            title,
            goal,
            criterion,
        )? {
            Filing::Filed(id) => output::Reply {
                data: json!({"action":"created","tasks":[{"id":id,"version":1}]}),
                text: format!("created follow-up draft: #{id} v1\n"),
            },
            Filing::Queued(id) => output::Reply {
                data: json!({"action":"queued","tasks":[{"id":id}]}),
                text: format!("already queued: #{id}\n"),
            },
            Filing::Unstated => unreachable!("the callback files or names a task"),
        };
        return emit(reply, cli.json);
    }
    if let Command::DependencyRequest { requirement } = command {
        let id = crate::runner::callback::dependency(
            cli.worker_token.as_deref().unwrap_or_default(),
            &requirement.requirement(),
        )?;
        return emit(
            output::Reply {
                data: json!({"action":"dependency_requested","id":id}),
                text: format!("dependency requested: #{id}\n"),
            },
            cli.json,
        );
    }
    if let Command::Knowledge { action } = command
        && let Some(token) = &cli.worker_token
    {
        let lookup = knowledge::worker_action(action).ok_or_else(|| {
            Failure::usage("Workers can read verified guidance or propose private guidance from this task's discussion")
        })?;
        let data = crate::runner::callback::knowledge(token, lookup)?;
        return emit(knowledge::lookup_reply(data)?, cli.json);
    }
    // Import registers the folder inside its own transaction, and its preview registers
    // nothing, so neither opens the project first.
    if let Command::SettingsImport { file, preview } = command {
        let data = application::transfer::read(file)?;
        let paths = instance.paths()?;
        let request = application::settings::Request {
            paths: &paths,
            folder: &root,
            name: cli.project_name.as_deref(),
            data: &data,
        };
        let report = if *preview {
            request.preview()?
        } else {
            request.import()?
        };
        return emit(execute::settings_report(&report), cli.json);
    }
    // JSON preview reads the destination's defaults without changing instance storage.
    if let Command::Import {
        file,
        preview: true,
        before,
    } = command
    {
        let definitions = application::transfer::import(file)?;
        let defaults = if cli.json {
            application::transfer::preview_models(&instance.paths()?, &root)?
        } else {
            Default::default()
        };
        return emit(
            output::Reply {
                data: json!({"preview":true,"before":before,"count":definitions.len(),"definitions":definitions.iter().map(|d| output::definition(d, &defaults)).collect::<Vec<_>>()}),
                text: format!(
                    "Preview: {} tasks (no changes).\n{}",
                    definitions.len(),
                    definitions
                        .iter()
                        .map(|d| format!("{}\t{}\n", d.kind.as_str(), output::safe(&d.title)))
                        .collect::<String>()
                ),
            },
            cli.json,
        );
    }
    let paths = instance.paths()?;
    let creates_project = matches!(
        command,
        Command::Add(_)
            | Command::Import { preview: false, .. }
            | Command::CheckSet { .. }
            | Command::ModelDefault { .. }
            | Command::Defaults { .. }
            | Command::Profile { .. }
            | Command::Category { .. }
            | Command::Lens { .. }
            | Command::Init { .. }
    );
    let mut service = if creates_project {
        // Validate the source before registering a project for an import that cannot succeed.
        if let Command::Import { file, .. } = command {
            application::transfer::import(file)?;
        }
        Service::open_for_registration(
            Database::open(&paths)?,
            &root,
            cli.project_name.as_deref(),
            !matches!(command, Command::Init { .. } | Command::CheckSet { .. }),
        )?
    } else {
        let db = Database::open_existing(&paths)?.ok_or_else(|| {
            Failure::missing("No project database; use add to create the first task")
        })?;
        let service = Service::find(db, &root)?.ok_or_else(|| {
            Failure::missing("This directory is not a registered project; use add first")
        })?;
        if cli
            .project_name
            .as_ref()
            .is_some_and(|name| name != &service.project_name)
        {
            return Err(Failure::usage(
                "--project-name does not match the registered project",
            ));
        }
        service
    };
    service.set_actor(actor(cli))?;
    if let Command::Cache { action } = command {
        return emit(
            execute::cache_maintenance(&service, &paths, &root, action.as_ref())?,
            cli.json,
        );
    }
    if let Command::Ops { request } = command {
        let session = crate::instance::Session::register(&paths)?;
        let stopped = crate::runner::process::stopped()?;
        let request = crate::runner::ops::request(&mut service, request)?;
        let understood =
            request.understand(&paths, || {
                Ok(!stopped.load(std::sync::atomic::Ordering::Relaxed)
                    && !session.close_requested()?)
            });
        let done = crate::runner::ops::perform(&mut service, &paths, &request, understood)?;
        session.close()?;
        return emit(
            output::Reply {
                data: json!({"action":done.action,"id":done.task,"message":done.message}),
                text: format!("{}\n", done.message),
            },
            cli.json,
        );
    }
    if matches!(command, Command::QueueReview) {
        let request = crate::runner::queue_review::Request::prepare(&service, &paths)?;
        let session = crate::instance::Session::register(&paths)?;
        let stopped = crate::runner::process::stopped()?;
        note!("{}", request.progress());
        let response =
            request.run(&service, &paths, || {
                Ok(!stopped.load(std::sync::atomic::Ordering::Relaxed)
                    && !session.close_requested()?)
            })?;
        let review = response.finish(&mut service, &paths)?;
        for receipt in &review.discussion {
            crate::runner::brief::refresh(&mut service, &paths, receipt.task_id, |_| Ok(true));
        }
        let mut reply = output::Reply {
            text: crate::presentation::queue_review_text::review(&review),
            data: json!(review),
        };
        check_written(&mut service, &paths, Some(&session), &mut reply)?;
        crate::runner::queue_review::continue_queue(&mut service, &paths, &review);
        session.close()?;
        return emit(reply, cli.json);
    }
    if service
        .pending_control()?
        .is_some_and(|control| !control.completed)
        && !crate::runner::supervisor_alive(&service)?
    {
        crate::runner::control::finish_pending(&mut service)?;
    }
    if let Command::Restart {
        target,
        reason,
        background,
    } = command
    {
        let current = service
            .current_task()?
            .ok_or_else(|| Failure::missing("Queue is empty"))?;
        if current.id != target.id {
            return Err(storage::Error::Conflict(format!(
                "Task #{} is current; restart it before task #{}",
                current.id, target.id
            ))
            .into());
        }
        if target
            .if_version
            .is_some_and(|version| version != current.version)
        {
            return Err(storage::Error::Conflict(format!(
                "Task #{} is version {}; read it again before restarting",
                current.id, current.version
            ))
            .into());
        }
        let saved = crate::runner::control::restart(
            &mut service,
            application::VersionedTask {
                id: current.id,
                version: current.version,
            },
            reason,
        )?;
        let options = crate::runner::Options {
            restarted: true,
            ..Default::default()
        };
        let message = if *background {
            crate::runner::background_run(&mut service, &paths, &options)?;
            "Runner started; inspect Current in the TUI".to_owned()
        } else {
            crate::runner::run(&mut service, &paths, &options)?
        };
        return emit(
            output::Reply {
                data: json!({"action":"restarted","id":current.id,"stash":saved.stash,"message":message}),
                text: format!("restarted: #{}\n{message}\n", current.id),
            },
            cli.json,
        );
    }
    if let Command::Run {
        background,
        notify,
        terminal_startup,
        continue_session,
        observed_launch,
        storage_resume,
        raise,
        restarted,
    } = command
    {
        if *notify {
            // A detached supervisor leaves its launcher's session: with no controlling
            // terminal, closing that terminal or the TUI cannot signal it.
            nix::unistd::setsid().map_err(std::io::Error::from)?;
        }
        let storage_pause = service.launch_storage_pause()?;
        let mut storage_resume = storage_resume
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|error| Failure::usage(format!("Invalid storage resume request: {error}")))?;
        let mut raised = None;
        if let Some(to) = raise {
            if let Some(pause) = &storage_pause {
                storage_resume = Some(crate::runner::StorageResume {
                    pause: pause.clone(),
                    value: *to,
                });
            } else {
                let current = service
                    .current_task()?
                    .ok_or_else(|| Failure::missing("Queue is empty"))?;
                let (limit, from, to) = service.raise_paused_limit(current.id, *to)?;
                raised = Some(format!(
                    "Raised {limit} from {} to {} for this project; resumed",
                    limit.show(from),
                    limit.show(to)
                ));
            }
        }
        let options = crate::runner::Options {
            restarted: *restarted,
            notify: *notify,
            terminal_startup: *terminal_startup,
            continue_session: *continue_session,
            observed_launch: observed_launch.clone(),
            storage_resume,
            fixture_active_clock: instance == Instance::Development
                && std::env::var("KTASK_TEST_ACTIVE_CLOCK").as_deref() == Ok("1"),
            fixture_startup_clock: crate::runner::Options::fixture_startup_clock(instance),
        };
        let message = if *background {
            crate::runner::background_run(&mut service, &paths, &options)?;
            "Runner started; inspect Current in the TUI".to_owned()
        } else {
            crate::runner::run(&mut service, &paths, &options)?
        };
        if *notify {
            // A detached runner has no caller to answer: its outcome goes to its log.
            note!("{message}");
            return Ok(());
        }
        let mut reply = output::Reply {
            data: json!({"message":message}),
            text: format!("{message}\n"),
        };
        if let Some(pause) = service.launch_storage_pause()? {
            reply.add_storage_pause(&pause);
        }
        return emit(
            match raised {
                Some(raised) => reply.with_note(&raised),
                None => reply,
            },
            cli.json,
        );
    }
    if let Command::Breakdown { target, apply } = command {
        let task = service
            .task(target.id)?
            .ok_or_else(|| Failure::missing("Task not found"))?;
        if target
            .if_version
            .is_some_and(|version| version != task.version)
        {
            return Err(storage::Error::Conflict(format!(
                "Task #{} changed; read it again before retrying",
                target.id
            ))
            .into());
        }
        // Breaking a task down supersedes it, so only Pending work qualifies.
        task.require(application::lifecycle::Action::Supersede)?;
        let model = service.project_defaults()?[0]
            .clone()
            .ok_or_else(|| storage::Error::Conflict("Configure a planning model first".into()))?;
        service.validate_model("planning", &model)?;
        crate::runner::brief::refresh(&mut service, &paths, task.id, |_| Ok(true));
        let version = service.brief_version(task.id)?;
        let definition = &task.definition().definition;
        let proposal = crate::runner::agent::propose_breakdown(
            crate::runner::process::stopped()?.as_ref(),
            &model,
            definition,
            (version, &service.brief_prompt(task.id, version)?),
            &paths,
            &root,
        )?;
        let mut receipts = Vec::new();
        if *apply {
            let definitions = crate::runner::agent::breakdown_definitions(
                &proposal,
                service.default_executor()?,
                &task.definition().definition,
            );
            let ready = service.preferences(&paths.config)?.planner_approval
                == application::preferences::PlannerApproval::Automatic;
            receipts = service.apply_breakdown(
                application::VersionedTask {
                    id: task.id,
                    version: task.version,
                },
                &definitions,
                &proposal.reason,
                ready,
            )?;
        }
        let data = json!({"proposal":proposal,"applied":apply,"receipts":receipts});
        let mut reply = output::Reply {
            text: format!("{}\n", serde_json::to_string(&data).unwrap()),
            data,
        };
        if *apply {
            check_written(&mut service, &paths, None, &mut reply)?;
        }
        return emit(reply, cli.json);
    }
    if let Command::Retention {
        days,
        max_bytes,
        max_files,
        if_version,
    } = command
    {
        let expected = service.retention_policy()?;
        if if_version.is_some_and(|version| version != expected.version) {
            return Err(storage::Error::Conflict(
                "Retention version changed; read it again".into(),
            )
            .into());
        }
        let saved = service.set_storage_policy(
            expected,
            *days,
            max_bytes.unwrap_or(expected.max_bytes),
            max_files.unwrap_or(expected.max_files),
        )?;
        return emit(
            output::Reply {
                data: json!({"retention":saved}),
                text: format!(
                    "Retention: {} days, {} bytes, {} files (v{})\n",
                    saved.days, saved.max_bytes, saved.max_files, saved.version
                ),
            },
            cli.json,
        );
    }
    if let Command::Storage { apply } = command {
        let preview = service.storage_preview()?;
        let cleanup = if *apply {
            Some(service.cleanup_storage(&preview)?)
        } else {
            None
        };
        let mut text = format!(
            "Storage: {} logical bytes retained; {} bytes eligible across {} attempt(s){}\nArtifacts: {} logical bytes, {} distinct bytes. Other links retain {} allocated bytes after eligible paths are removed.\nAllocation: {} bytes in {} files/directories (SQLite {}, WAL {}, runner logs {}, evidence {}, directories {}); {} eligible file bytes, {} reusable SQLite bytes, {} protected bytes ({} younger than the {}-day minimum age, {} referenced by reused checks, {} open work). Limits: {} bytes, {} files{}{}{}\n{}",
            preview.usage_bytes,
            preview.reclaimable_bytes,
            preview.candidates.len(),
            if preview.deferred_for_live_work {
                " (deferred: live work)"
            } else {
                ""
            },
            preview.logical_artifact_bytes,
            preview.distinct_artifact_bytes,
            preview.protected_shared_file_bytes,
            preview.allocated_bytes,
            preview.allocated_files,
            preview.database_bytes,
            preview.wal_bytes,
            preview.runner_log_bytes,
            preview.evidence_bytes,
            preview.directory_entries,
            preview.eligible_file_bytes,
            preview.reusable_database_bytes,
            preview.protected_bytes,
            preview.protected_by_age_bytes,
            preview.policy.days,
            preview.protected_by_reference_bytes,
            preview.protected_open_bytes,
            preview.policy.max_bytes,
            preview.policy.max_files,
            if preview.effective_max_bytes != preview.policy.max_bytes || preview.effective_max_files != preview.policy.max_files {
                format!("; shared effective {} bytes, {} files", preview.effective_max_bytes, preview.effective_max_files)
            } else { String::new() },
            if preview.launch_capacity_reached { " · WORK PAUSED AT CAPACITY RESERVE" } else { "" },
            preview.vacuum_note.as_ref().map(|n| format!("\nNote: {n}")).unwrap_or_default(),
            preview
                .candidates
                .iter()
                .map(|c| format!(
                    "task #{} attempt #{}: {} output bytes, {} artifact bytes ({} files; {} pending cleanup)\n",
                    c.task_id, c.attempt_id, c.output_bytes, c.artifact_bytes, c.artifacts, c.pending_artifacts
                ))
                .collect::<String>()
        );
        if let Some(receipt) = &cleanup {
            text.push_str(&format!(
                "Processed {} attempt(s), {} bytes{}\n",
                receipt.attempts,
                receipt.bytes,
                if receipt.batch_limit_reached {
                    "; batch limit reached, repeat to continue"
                } else {
                    ""
                }
            ));
        }
        return emit(
            output::Reply {
                data: json!({"applied":apply,"preview":preview,"cleanup":cleanup}),
                text,
            },
            cli.json,
        );
    }
    execute_project_command(&mut service, &paths, command, cli.json)
}

fn execute_project_command(
    service: &mut Service,
    paths: &crate::instance::Paths,
    command: &Command,
    json_output: bool,
) -> Result<()> {
    let (mut reply, viewed_discussion) = if let Command::Discussion {
        target,
        action: None,
    } = command
    {
        let topics = service.discussion(target.id)?;
        let brief = service.brief(target.id)?;
        (
            discussion::transcript(target.id, brief.as_ref(), &topics),
            Some((target.id, topics)),
        )
    } else {
        (
            execute::command(service, &paths.config, paths, command)?,
            None,
        )
    };
    let continuation = if matches!(command, Command::Approve { .. } | Command::Done { .. }) {
        crate::runner::continue_after_intervention(service, paths)
    } else {
        Ok(false)
    };
    if matches!(
        command,
        Command::Add(_) | Command::Edit { .. } | Command::Import { .. } | Command::Copy { .. }
    ) {
        check_written(service, paths, None, &mut reply)?;
    }
    // The intervention is committed. Report any continuation failure alongside its receipt.
    if let Err(error) = continuation {
        let message = error.to_string();
        reply.data["continuation_error"] = json!(message);
        reply
            .text
            .push_str(&format!("Continuation could not be confirmed: {message}\n"));
    }
    // Before the observer is considered: with no planner to run, no review needs it.
    if let Err(error) = crate::runner::queue_review::request(service, paths) {
        note!("Planner review could not be requested: {error}");
    }
    if service.instance_needs_observer().unwrap_or(false) {
        crate::runner::observer::ensure(paths);
    }
    emit(reply, json_output)?;
    if let Some((task, topics)) = viewed_discussion {
        service.mark_discussion_seen(task, &topics)?;
    }
    Ok(())
}

/// What this command added or revised is checked against earlier decisions before it
/// returns. A verdict worth reading is reported with the receipt.
fn check_written(
    service: &mut Service,
    paths: &crate::instance::Paths,
    session: Option<&crate::instance::Session>,
    reply: &mut output::Reply,
) -> Result<()> {
    if service.reversal_checks_due()?.is_empty() {
        return Ok(());
    }
    // The planner's turn makes this a long-lived process, which shutdown has to reach.
    let own = match session {
        Some(_) => None,
        None => Some(crate::instance::Session::register(paths)?),
    };
    let session = session.or(own.as_ref()).expect("a registered session");
    let stopped = crate::runner::process::stopped()?;
    let checked = crate::runner::reversal::check_due(service, paths, |_| {
        !stopped.load(std::sync::atomic::Ordering::Relaxed)
            && !session.close_requested().unwrap_or(true)
    });
    if let Some(own) = own {
        own.close()?;
    }
    // The command is committed: a check that cannot run leaves the task due for the runner.
    let checked = checked.unwrap_or_else(|error| {
        note!("Not checked against earlier decisions yet: {error}");
        Vec::new()
    });
    let mut reversals = Vec::new();
    for task in checked {
        if let Some((revision, record)) = service.reversal_record(task)? {
            reply.text.push_str(&format!(
                "#{task} revision {revision} · {}: {}\n",
                record.label(),
                output::safe(&record.evidence)
            ));
            reversals.push(
                json!({"task":task,"revision":revision,"verdict":record.verdict,
                "evidence":record.evidence,"planner":record.planner}),
            );
        }
    }
    if !reversals.is_empty() {
        reply.data["reversals"] = json!(reversals);
    }
    Ok(())
}

fn validate(cli: &Cli) -> Result<()> {
    let knowledge_lookup = matches!(&cli.command, Some(Command::Knowledge { action })
        if cli.worker_token.is_some() && knowledge::worker_action(action).is_some());
    if knowledge_lookup && cli.project.is_some() {
        return Err(Failure::usage(
            "Worker knowledge commands use the capability's project; omit --project",
        ));
    }
    let callback = knowledge_lookup
        || matches!(
            cli.command,
            Some(Command::FollowUp { .. } | Command::DependencyRequest { .. })
        );
    if std::env::var_os("KTASK_WORKER_CALLBACK").is_some() && !callback {
        return Err(Failure::usage(
            "Workers may only search project guidance, request follow-up drafts or report missing dependencies",
        ));
    }
    if cli.worker_token.is_some() != callback {
        return Err(Failure::usage(
            "Worker callbacks require --worker-token and a live worker",
        ));
    }
    if cli.worker_token.is_some()
        && (cli.actor.is_some()
            || matches!(cli.actor_kind, Some(args::ActorKind::Ai))
            || cli.project_name.is_some()
            || cli.paths
            || cli.demo)
    {
        return Err(Failure::usage(
            "Worker callbacks cannot set actor or instance options",
        ));
    }
    if matches!(cli.command, Some(Command::Run { notify: true, .. })) && cli.json {
        return Err(Failure::usage(
            "--notify is an internal startup handshake, not JSON output",
        ));
    }
    if cli.json
        && let Some(Command::Import { file, .. } | Command::Export { file, .. }) = &cli.command
        && file.to_str().is_none()
    {
        return Err(Failure::usage("--json requires a UTF-8 import/export path"));
    }
    if matches!(
        cli.command,
        Some(
            Command::Shutdown
                | Command::Projects
                | Command::ProjectMove { .. }
                | Command::ProjectDelete { .. }
        )
    ) && (cli.project.is_some() || cli.project_name.is_some())
    {
        return Err(Failure::usage(
            "shutdown, projects, project-move and project-delete take no --project; name the project by ID",
        ));
    }
    if (cli.paths || cli.demo) && cli.command.is_some() {
        return Err(Failure::usage(
            "--paths and --demo cannot be combined with task commands",
        ));
    }
    if cli.demo
        && (cli.json
            || cli.project.is_some()
            || cli.project_name.is_some()
            || cli.actor.is_some()
            || matches!(cli.actor_kind, Some(args::ActorKind::Ai)))
    {
        return Err(Failure::usage(
            "--demo opens only the isolated simulator; do not combine it with project/actor/JSON options",
        ));
    }
    if cli.command.is_none()
        && !cli.paths
        && (cli.json || cli.actor.is_some() || matches!(cli.actor_kind, Some(args::ActorKind::Ai)))
    {
        return Err(Failure::usage(
            "JSON and actor options require a task command",
        ));
    }
    if matches!(cli.actor_kind, Some(args::ActorKind::Ai)) && cli.actor.is_none() {
        return Err(Failure::usage("--actor-kind ai requires --actor NAME"));
    }
    if cli.actor.as_ref().is_some_and(|s| s.trim().is_empty())
        || cli
            .project_name
            .as_ref()
            .is_some_and(|s| s.trim().is_empty())
    {
        return Err(Failure::usage("Actor and project names must not be blank"));
    }
    match &cli.command {
        Some(Command::Add(add)) => add.settings.validate()?,
        Some(Command::Edit { changes, .. }) => {
            changes.settings.validate()?;
            if changes.title.is_none()
                && changes.goal.is_none()
                && changes.kind.is_none()
                && changes.category.is_none()
                && changes.lenses.selection().is_none()
                && changes.criterion.is_empty()
                && changes.approval.is_none()
                && changes.settings.empty()
                && !changes.apply_project_defaults
                && !changes.preview_project_defaults
            {
                return Err(Failure::usage("edit requires at least one changed field"));
            }
        }
        _ => {}
    }
    Ok(())
}
