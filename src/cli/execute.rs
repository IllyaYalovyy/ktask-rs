use super::{
    Failure, Result,
    args::*,
    output::{self, Reply},
};
use crate::application::{
    self as app, Definition, ModelConfig, Service, Task, VersionedTask, settings, transfer,
};
use serde_json::json;

fn task_with_dependencies(service: &mut Service, id: i64) -> Result<Reply> {
    let mut reply = Reply::task(&task(service, id)?);
    if let Some(pause) = service
        .launch_storage_pause()?
        .filter(|pause| pause.task == id)
    {
        reply.add_storage_pause(&pause);
    }
    let dependencies = service.dependencies(id)?;
    reply.data["dependencies"] = json!(dependencies);
    for dependency in dependencies {
        reply.text.push_str(&format!(
            "Dependency #{}: {} {}{} · {} · {} · {}\n",
            dependency.id,
            dependency.requirement.kind,
            dependency.requirement.item,
            dependency
                .requirement
                .version
                .as_ref()
                .map_or(String::new(), |v| format!(" {v}")),
            dependency.state,
            dependency.observed.as_deref().unwrap_or("not checked"),
            dependency.requirement.reproduction
        ));
    }
    Ok(reply)
}

/// Lists each truncated attempt's files, archived or not.
fn add_manifest(service: &mut Service, id: i64, reply: &mut Reply) -> Result<()> {
    let task = task(service, id)?;
    let mut listed = Vec::new();
    for attempt in task
        .attempts
        .iter()
        .filter(|a| a.truncated_evidence.is_some())
    {
        let files = service.evidence_manifest(attempt.id)?;
        reply
            .text
            .push_str(&format!("Evidence manifest of attempt #{}:\n", attempt.id));
        for file in &files {
            reply.text.push_str(&format!(
                "  {}\t{} bytes\tsha256 {}\t{}\n",
                output::safe(&file.name),
                file.size_bytes,
                file.checksum_sha256.as_deref().unwrap_or("unread"),
                file.omitted.as_deref().unwrap_or("archived")
            ));
        }
        listed.push(json!({"attempt":attempt.id,"files":files}));
    }
    reply.data["evidence_manifest"] = json!(listed);
    Ok(())
}

/// `limits`: list, or change one limit's stored value and ceiling in one scope.
fn limits(
    service: &mut Service,
    name: Option<&str>,
    (value, ceiling, reset): (Option<u64>, Option<u64>, bool),
    instance: bool,
) -> Result<Reply> {
    use crate::application::resource_limits::{LimitChange, LimitScope};
    let limit = name
        .map(|name| crate::resource::Limit::parse(name).expect("clap accepts only limit names"));
    let change = LimitChange {
        value: if reset { Some(None) } else { value.map(Some) },
        ceiling: if reset { Some(None) } else { ceiling.map(Some) },
    };
    let settings = match limit {
        Some(limit) if change.value.is_some() || change.ceiling.is_some() => {
            let scope = if instance {
                LimitScope::Instance
            } else {
                LimitScope::Project
            };
            vec![service.set_resource_limit(scope, limit, change, None)?]
        }
        Some(limit) => vec![service.resource_limit(limit)?],
        None => service.resource_limits()?,
    };
    let mut text = String::from("limit\tvalue\tceiling\tsource\thigh water\n");
    for setting in &settings {
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            setting.limit,
            setting.value,
            setting.ceiling,
            setting.source,
            setting
                .high_water
                .map_or("-".into(), |need| need.to_string())
        ));
    }
    for warning in settings.iter().filter_map(|s| s.warning.as_deref()) {
        text.push_str(&format!("Warning: {warning}\n"));
    }
    Ok(Reply {
        data: json!({"limits":settings}),
        text,
    })
}

impl Settings {
    pub(super) fn empty(&self) -> bool {
        self.model.is_empty()
            && self.effort.is_empty()
            && self.clear_model.is_empty()
            && self.attempt_limit.is_none()
            && self.timeout_ms.is_none()
            && self.task_limit.is_none()
            && self.stage_limit.is_none()
    }
    pub(super) fn validate(&self) -> Result<()> {
        for role in 0..4 {
            if self.model.iter().filter(|m| m.role == role).count()
                + self.clear_model.iter().filter(|r| **r == role).count()
                > 1
                || self.effort.iter().filter(|m| m.role == role).count() > 1
                || (self.clear_model.contains(&role) && self.effort.iter().any(|m| m.role == role))
            {
                return Err(Failure::usage(format!(
                    "Duplicate/conflicting settings for {}",
                    app::ROLES[role]
                )));
            }
        }
        Ok(())
    }
    fn apply(&self, d: &mut Definition) -> Result<()> {
        for &role in &self.clear_model {
            d.models[role] = None;
        }
        for setting in &self.model {
            let effort = d.models[setting.role]
                .as_ref()
                .and_then(|m| m.effort.clone());
            d.models[setting.role] = Some(ModelConfig {
                provider: setting.provider.clone(),
                model: setting.model.clone(),
                effort,
            });
        }
        for setting in &self.effort {
            let model = d.models[setting.role].as_mut().ok_or_else(|| {
                Failure::usage(format!(
                    "Configure a {} model before setting its effort",
                    app::ROLES[setting.role]
                ))
            })?;
            model.effort.clone_from(&setting.effort);
        }
        if let Some(limit) = self.attempt_limit {
            d.attempt_limit = limit.0;
        }
        if let Some(limit) = self.timeout_ms.or(self.task_limit) {
            d.timeout_ms = limit.0;
        }
        if let Some(limit) = self.stage_limit {
            d.stage_timeout_ms = limit.0;
        }
        d.validate()?;
        Ok(())
    }
}

fn kind(kind: Kind) -> app::Kind {
    match kind {
        Kind::Ai => app::Kind::Ai,
        Kind::Human => app::Kind::Human,
        Kind::Docs => app::Kind::Docs,
    }
}
fn task(service: &mut Service, id: i64) -> Result<Task> {
    service
        .task(id)?
        .ok_or_else(|| Failure::missing(format!("Task #{id} does not exist in this project")))
}
fn target(service: &mut Service, input: &Target) -> Result<(Task, VersionedTask)> {
    let task = task(service, input.id)?;
    let version = input.if_version.unwrap_or(task.version);
    if version != task.version {
        return Err(crate::storage::Error::Conflict(format!(
            "Task #{} is version {}, not {}; read it again before retrying",
            input.id, task.version, version
        ))
        .into());
    }
    Ok((
        task,
        VersionedTask {
            id: input.id,
            version,
        },
    ))
}
fn receipt(action: &str, target: VersionedTask) -> Reply {
    Reply {
        data: json!({"action":action,"id":target.id,"version":target.version + 1}),
        text: format!("{action}: #{} v{}\n", target.id, target.version + 1),
    }
}
/// A receipt for Stop or Mark done: the task's version after its worker stopped, and the
/// stash that holds the attempt's uncommitted changes, if it left any.
fn saved_receipt(
    service: &mut Service,
    action: &str,
    id: i64,
    stash: Option<String>,
) -> Result<Reply> {
    let version = task(service, id)?.version;
    let mut text = format!("{action}: #{id} v{version}\n");
    if let Some(stash) = &stash {
        text.push_str(&format!(
            "Uncommitted changes saved as git stash \"{stash}\"; git stash pop restores them\n"
        ));
    }
    Ok(Reply {
        data: json!({"action":action,"id":id,"version":version,"stash":stash}),
        text,
    })
}
fn created(ids: Vec<i64>) -> Reply {
    Reply {
        text: ids
            .iter()
            .map(|id| format!("created: #{id} v1\n"))
            .collect(),
        data: json!({"action":"created","tasks":ids.iter().map(|id| json!({"id":id,"version":1})).collect::<Vec<_>>()}),
    }
}

pub(super) fn add(service: &mut Service, add: &Add) -> Result<Reply> {
    let mut definition = Definition {
        title: add.title.clone(),
        goal: add.goal.clone(),
        kind: kind(add.kind),
        category: add.category.clone(),
        lenses: add.lenses.selection(),
        criteria: add.criterion.clone(),
        models: service.defaults()?,
        attempt_limit: Some(3),
        timeout_ms: None,
        stage_timeout_ms: None,
    };
    add.settings.apply(&mut definition)?;
    Ok(created(service.create(
        &[definition],
        add.before,
        matches!(add.approval, Approval::Ready),
    )?))
}

/// Task summaries; `show` loads one task with its output.
fn tasks(service: &mut Service, scope: Scope) -> Result<Vec<Task>> {
    let snapshot = service.snapshot_brief()?;
    Ok(match scope {
        Scope::Queue => snapshot.queue,
        Scope::History => snapshot.history,
        Scope::All => snapshot.queue.into_iter().chain(snapshot.history).collect(),
    })
}

/// Registers (already done by the caller), configures the check and reports readiness.
fn init(
    service: &mut Service,
    check_command: Option<&str>,
    check_name: &str,
    timeout_ms: Option<i64>,
    agent_network: Option<Switch>,
    check_before_task: Option<Switch>,
) -> Result<Reply> {
    let root = service.project_root()?;
    let check_source = if let Some(command) = check_command {
        service.configure_check(check_name, command, timeout_ms, None)?;
        Some("given".to_owned())
    } else {
        service
            .discover_checks(check_name, timeout_ms)?
            .map(|file| format!("detected from {file}"))
    };
    if let Some(switch) = agent_network {
        service.set_agent_network(matches!(switch, Switch::On))?;
    }
    if let Some(switch) = check_before_task {
        service.set_check_before_task(matches!(switch, Switch::On))?;
    }
    let checks = service.checks()?;
    let models: Vec<(&str, Option<ModelConfig>)> = app::configuration::MODEL_ROLES
        .iter()
        .copied()
        .zip(crate::application::profiles::effective_models(
            &service.effective_models()?,
        ))
        .collect();
    let network = service.agent_network()?;
    let verify_first = service.check_before_task()?;
    let problems = crate::runner::setup::problems(service)?;
    let delivery = service.delivery_config()?;
    let remaining = remaining_setup(&root, !checks.is_empty(), &delivery);
    let mut text = format!("Project {} at {}\n", service.project_name, root.display());
    for check in &checks {
        text.push_str(&format!(
            "Check {}: {}{}\n",
            output::safe(&check.name),
            output::safe(&check.command),
            check_source
                .as_deref()
                .filter(|_| check.name == check_name)
                .map_or(String::new(), |source| format!(" ({source})"))
        ));
    }
    for (role, model) in &models {
        text.push_str(&format!(
            "{}\n",
            output::safe(&crate::presentation::role_setting(role, model.as_ref()))
        ));
    }
    text.push_str(&format!(
        "Agent network: {}\nCheck before each task: {}\n",
        if network { "on" } else { "off" },
        if verify_first { "on" } else { "off" }
    ));
    text.push_str(&format!(
        "Delivery: {} via {}/{}\n",
        delivery.mode, delivery.remote, delivery.base_branch
    ));
    if !remaining.is_empty() {
        text.push_str("Project-specific setup still to do:\n");
        for (item, fix) in &remaining {
            text.push_str(&format!("- {item}: {fix}\n"));
        }
    }
    if !problems.is_empty() {
        let missing = problems
            .iter()
            .map(|p| format!("- {}: {}. Fix: {}", p.item, p.reason, p.fix))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(crate::storage::Error::Conflict(format!(
            "Setup saved, but the project cannot run tasks yet:\n{missing}\n\n{}",
            text.trim_end()
        ))
        .into());
    }
    text.push_str("Ready: add a task with ktask add, then ktask run\n");
    Ok(Reply {
        data: json!({
            "project": service.project_name, "root": root, "checks": checks,
            "check_source": check_source, "agent_network": network,
            "check_before_task": verify_first, "delivery": delivery,
            "remaining_setup": remaining.iter().map(|(item, fix)| json!({"item":item,"fix":fix})).collect::<Vec<_>>(),
            "models": models.into_iter().map(|(role, model)| (role.to_owned(), json!(model.as_ref().map(ModelConfig::identifier))))
                .collect::<serde_json::Map<_, _>>(),
        }),
        text,
    })
}

/// What no user default can supply: this project's own check, delivery destination and
/// domain instructions. Nothing here is copied from another project.
fn remaining_setup(
    root: &std::path::Path,
    has_check: bool,
    delivery: &crate::application::configuration::DeliveryConfig,
) -> Vec<(&'static str, String)> {
    let mut remaining = Vec::new();
    if !has_check {
        remaining.push((
            "Verification command",
            "none detected; ktask init --check-command CMD".to_owned(),
        ));
    }
    if delivery.mode != "local"
        && (delivery.base_branch.is_empty()
            || delivery.remote.is_empty()
            || crate::runner::workspace::git(root, &["remote", "get-url", "--", &delivery.remote])
                .is_err())
    {
        remaining.push((
            "Delivery destination",
            format!(
                "mode {} needs a configured destination (remote {:?}, branch {:?}); set it with ktask delivery --remote R --base B",
                delivery.mode, delivery.remote, delivery.base_branch
            ),
        ));
    }
    if !root.join("AGENTS.md").is_file() && !root.join("CLAUDE.md").is_file() {
        remaining.push((
            "Domain instructions",
            "add AGENTS.md or CLAUDE.md with this project's conventions".to_owned(),
        ));
    }
    remaining
}

/// What an export destination holds now: replacing an existing file needs --overwrite.
fn destination(file: &std::path::Path, overwrite: bool) -> Result<Option<Vec<u8>>> {
    if !file.try_exists()? {
        return Ok(None);
    }
    if !overwrite {
        return Err(crate::storage::Error::Conflict(
            "Destination exists; use --overwrite to replace it".into(),
        )
        .into());
    }
    Ok(Some(transfer::read(file)?))
}

fn settings_export(
    service: &mut Service,
    paths: &crate::instance::Paths,
    file: &std::path::Path,
    overwrite: bool,
) -> Result<Reply> {
    let expected = destination(file, overwrite)?;
    let export = service.export_settings(paths)?;
    transfer::replace(file, &export.text, expected.as_deref())?;
    Ok(Reply {
        data: json!({"path":file,"format":settings::FORMAT,"version":settings::VERSION,"written":export.written}),
        text: format!(
            "Exported {} settings to {}\n{}",
            export.written.len(),
            output::safe(&file.to_string_lossy()),
            export
                .written
                .iter()
                .map(|entry| format!(
                    "{}\n",
                    output::safe(&crate::presentation::settings_line(entry))
                ))
                .collect::<String>()
        ),
    })
}

/// A settings import or its preview, one line per setting.
pub(super) fn settings_report(report: &settings::Report) -> Reply {
    Reply {
        data: json!(report),
        text: crate::presentation::settings_report(report)
            .iter()
            .map(|line| format!("{}\n", output::safe(line)))
            .collect(),
    }
}

/// The defaults new projects start with, and this project's values beside them.
fn defaults(
    service: &mut Service,
    config: &std::path::Path,
    value: &crate::application::user_defaults::UserDefaults,
    saved: bool,
    apply: bool,
) -> Result<Reply> {
    use crate::application::user_defaults::on_off;
    let preview = service.defaults_preview(config)?;
    let (applied, rows) = if apply {
        (true, service.apply_user_defaults(config, &preview)?)
    } else {
        (false, preview.clone())
    };
    let mut text = format!(
        "User defaults v{}{}\nAgent network: {}\nBaseline checks: {}\nFull-check timeout: {} ms\nQuick-check timeout: {} ms\nRun mode: {}\nPlanner approval: {}\nDelivery mode: {}\n",
        value.version,
        if saved { " (saved)" } else { "" },
        on_off(value.agent_network),
        on_off(value.check_before_task),
        value.check_timeout_ms,
        app::user_defaults::QUICK_CHECK_TIMEOUT_MS,
        value.continuation.name(),
        value.planner_approval.name(),
        value.delivery_mode
    );
    for (role, model) in app::configuration::MODEL_ROLES
        .iter()
        .zip(service.new_project_defaults()?)
    {
        text.push_str(&format!(
            "{}\n",
            output::safe(&crate::presentation::role_setting(role, model.as_ref()))
        ));
    }
    text.push_str(if applied {
        "\nApplied to this project; its tasks and attempts keep their pinned inputs:\n"
    } else {
        "\nThis project (not changed; --apply sets the right-hand values):\n"
    });
    for row in &rows {
        text.push_str(&format!(
            "- {}: {}{}\n",
            row.setting,
            output::safe(&row.current),
            if applied || !row.changes {
                String::new()
            } else {
                format!(" -> {}", output::safe(&row.default))
            }
        ));
    }
    Ok(Reply {
        data: json!({
            "defaults": value, "applied": applied, "preview": rows,
            "models": app::configuration::MODEL_ROLES.iter().zip(service.new_project_defaults()?)
                .map(|(role, model)| ((*role).to_owned(), json!(model)))
                .collect::<serde_json::Map<_, _>>(),
        }),
        text,
    })
}

pub(super) fn command(
    service: &mut Service,
    config: &std::path::Path,
    cache: &std::path::Path,
    paths: &crate::instance::Paths,
    command: &Command,
) -> Result<Reply> {
    match command {
        Command::Delivery {
            mode,
            remote,
            base,
            if_version,
        } => {
            let current = service.delivery_config()?;
            if let Some(version) = if_version
                && *version != current.version
            {
                return Err(crate::storage::Error::Conflict(format!(
                    "Delivery configuration is version {}, not {}",
                    current.version, version
                ))
                .into());
            }
            let mut value = current.clone();
            if let Some(mode) = mode {
                value.mode.clone_from(mode);
            }
            if let Some(remote) = remote {
                value.remote.clone_from(remote);
            }
            if let Some(base) = base {
                value.base_branch.clone_from(base);
            }
            let saved = if value != current {
                service.save_delivery_config(&current, &value)?
            } else {
                current
            };
            Ok(Reply {
                data: json!({"delivery":saved}),
                text: format!(
                    "Delivery v{}: {} via {}/{}\n",
                    saved.version, saved.mode, saved.remote, saved.base_branch
                ),
            })
        }
        Command::Defaults {
            agent_network,
            check_before_task,
            check_timeout_ms,
            run_mode,
            planner_approval,
            delivery_mode,
            if_version,
            apply,
        } => {
            use crate::application::preferences::{Continuation, PlannerApproval};
            let current = service.user_defaults()?;
            if let Some(version) = if_version
                && *version != current.version
            {
                return Err(crate::storage::Error::Conflict(format!(
                    "User defaults are version {}, not {}",
                    current.version, version
                ))
                .into());
            }
            let mut value = current.clone();
            if let Some(switch) = agent_network {
                value.agent_network = matches!(switch, Switch::On);
            }
            if let Some(switch) = check_before_task {
                value.check_before_task = matches!(switch, Switch::On);
            }
            if let Some(timeout) = check_timeout_ms {
                value.check_timeout_ms = *timeout;
            }
            if let Some(mode) = run_mode {
                value.continuation = if mode == "one" {
                    Continuation::Single
                } else {
                    Continuation::Queue
                };
            }
            if let Some(approval) = planner_approval {
                value.planner_approval = if approval == "review-required" {
                    PlannerApproval::ReviewRequired
                } else {
                    PlannerApproval::Automatic
                };
            }
            if let Some(mode) = delivery_mode {
                value.delivery_mode.clone_from(mode);
            }
            let changed = value != current;
            let saved = if changed {
                service.save_user_defaults(&current, &value)?
            } else {
                current
            };
            defaults(service, config, &saved, changed, *apply)
        }
        Command::Profile { action } => super::profile::profile(service, action),
        Command::Category { action } => super::category::category(service, action),
        Command::Lens { action } => super::lens::lens(service, action),
        Command::Run { .. }
        | Command::Restart { .. }
        | Command::Storage { .. }
        | Command::Cache { .. }
        | Command::Retention { .. } => {
            unreachable!("runner dispatch")
        }
        Command::Init {
            check_command,
            check_name,
            check_timeout_ms,
            agent_network,
            check_before_task,
        } => init(
            service,
            check_command.as_deref(),
            check_name,
            *check_timeout_ms,
            *agent_network,
            *check_before_task,
        ),
        Command::Pause { all: true }
        | Command::Shutdown
        | Command::Projects
        | Command::ProjectMove { .. }
        | Command::ProjectDelete { .. } => {
            unreachable!("global commands")
        }
        Command::Pause { all: false } => {
            let intent = service
                .execution_session()?
                .is_some_and(|session| session.observer_enabled);
            let paused = crate::runner::control::pause(service, paths)?;
            let text = match paused {
                None if intent => "Queue paused; run resumes it\n".to_owned(),
                None => "Nothing is running\n".to_owned(),
                Some(None) => "Runner stopped; no task was running\n".to_owned(),
                Some(Some(id)) => format!("#{id} paused; run resumes it\n"),
            };
            Ok(Reply {
                data: json!({"action":"paused","id":paused.flatten(),"runner_was_running":paused.is_some()}),
                text,
            })
        }
        Command::Stop {
            target: input,
            reason,
        } => {
            let (_, target) = target(service, input)?;
            let saved = crate::runner::control::stop(service, target, reason)?;
            saved_receipt(service, "stopped", target.id, saved.stash)
        }
        Command::Done {
            target: input,
            reason,
        } => {
            let (_, target) = target(service, input)?;
            let saved = crate::runner::control::mark_done(service, target, reason)?;
            saved_receipt(service, "done", target.id, saved.stash)
        }
        Command::Cancel {
            target: input,
            reason,
        } => {
            let (_, target) = target(service, input)?;
            service.cancel(target, reason)?;
            Ok(receipt("cancelled", target))
        }
        Command::Supersede {
            target: input,
            by,
            reason,
        } => {
            let (_, target) = target(service, input)?;
            service.supersede(target, by, reason)?;
            Ok(receipt("superseded", target))
        }
        Command::Copy {
            target: input,
            before,
        } => {
            let (_, target) = target(service, input)?;
            let id = service.copy_to_queue(target, *before)?;
            Ok(Reply {
                data: json!({"action":"copied","from":target.id,"tasks":[{"id":id,"version":1}]}),
                text: format!("copied #{} to the queue as #{id}\n", target.id),
            })
        }
        Command::Answer {
            target: input,
            text,
        } => {
            let (_, target) = target(service, input)?;
            service.answer(target, text)?;
            Ok(receipt("answered", target))
        }
        Command::Require {
            target: input,
            requirement,
        } => {
            let (_, target) = target(service, input)?;
            let id = service.declare_requirement(target, &requirement.requirement())?;
            Ok(Reply {
                data: json!({"action":"required","id":id,"dependencies":service.dependencies(target.id)?}),
                text: format!("requirement #{id} declared\n"),
            })
        }
        Command::DependencyRecheck { target: input } => {
            let (_, target) = target(service, input)?;
            let scratch = cache.join("workers");
            let passed =
                service.recheck_dependencies(target, &scratch, &std::env::current_exe()?, paths)?;
            let dependencies = service.dependencies(target.id)?;
            let text = if passed {
                "dependency recheck: ready to resume\n".to_owned()
            } else {
                let mut text = String::from("dependency recheck: not verified\n");
                for dependency in dependencies
                    .iter()
                    .filter(|d| d.probe_ready() && d.state != "satisfied")
                {
                    text.push_str(&format!(
                        "{} {}: {}\n",
                        dependency.requirement.kind,
                        dependency.requirement.item,
                        dependency.observed.as_deref().unwrap_or("not checked")
                    ));
                }
                text
            };
            Ok(Reply {
                data: json!({"action":"dependency_rechecked","passed":passed,"dependencies":dependencies}),
                text,
            })
        }
        Command::CheckSet {
            name,
            command,
            timeout_ms,
            class,
        } => {
            service.configure_check(
                name,
                command,
                *timeout_ms,
                class.as_deref().map(|c| c == "quick"),
            )?;
            Ok(Reply {
                data: json!({"checks":service.checks()?}),
                text: format!("Check saved: {name}\n"),
            })
        }
        Command::Checks => {
            let checks = service.checks()?;
            Ok(Reply {
                data: json!({"checks":checks}),
                text: checks
                    .iter()
                    .map(|c| {
                        format!(
                            "{}\t{}\t{} ms\n",
                            output::safe(&c.name),
                            output::safe(&c.command),
                            c.timeout_ms
                        )
                    })
                    .collect(),
            })
        }
        Command::ModelDefault {
            role,
            provider,
            model,
            effort,
            new_projects,
        } => {
            let model = model
                .clone()
                .or_else(|| ModelConfig::default_model(provider).map(String::from))
                .ok_or_else(|| {
                    crate::storage::Error::Conflict(format!(
                        "--model is required for provider {provider}"
                    ))
                })?;
            service.set_default(
                role,
                &ModelConfig {
                    provider: provider.clone(),
                    model: model.clone(),
                    effort: effort.clone(),
                },
                *new_projects,
            )?;
            Ok(Reply {
                data: json!({"role":role,"provider":provider,"model":model,"effort":effort,"new_projects":new_projects}),
                text: format!(
                    "Default saved for {role}{}; existing tasks unchanged\n",
                    if *new_projects {
                        " and for new projects"
                    } else {
                        ""
                    }
                ),
            })
        }
        Command::List {
            scope,
            search,
            kind: filter,
        } => {
            let mut rows = tasks(service, *scope)?;
            rows.retain(|t| {
                filter.is_none_or(|k| t.definition().definition.kind == kind(k))
                    && search.as_ref().is_none_or(|s| {
                        crate::application::search::matches(
                            t.id,
                            t.state(),
                            &t.definition().definition.title,
                            s,
                        )
                    })
            });
            Ok(Reply::list(&rows))
        }
        Command::Show { id, manifest } => {
            let mut reply = task_with_dependencies(service, *id)?;
            if *manifest {
                add_manifest(service, *id, &mut reply)?;
            }
            Ok(reply)
        }
        Command::Limits {
            name,
            value,
            ceiling,
            reset,
            instance,
        } => limits(
            service,
            name.as_deref(),
            (*value, *ceiling, *reset),
            *instance,
        ),
        Command::Artifact { id } => {
            let (artifact, content) = service.open_text_artifact(*id)?;
            Ok(Reply {
                data: json!({"artifact":artifact,"content":content}),
                text: content,
            })
        }
        Command::Current => match service.snapshot_brief()?.queue.first() {
            Some(current) => task_with_dependencies(service, current.id),
            None => Ok(Reply {
                data: json!(null),
                text: "No current task.\n".into(),
            }),
        },
        Command::Add(input) => add(service, input),
        Command::Mcp => unreachable!("stdio MCP dispatch"),
        Command::Agent { .. } => unreachable!("agent report and fix dispatch"),
        Command::Evidence { .. } => unreachable!("read-only evidence dispatch"),
        Command::FollowUp { .. } | Command::DependencyRequest { .. } | Command::InFix { .. } => {
            unreachable!("worker callback dispatch")
        }
        Command::Edit {
            target: input,
            pending,
            changes,
        } => edit(service, input, *pending, changes),
        Command::Move {
            target: input,
            before,
        } => {
            let (_, target) = target(service, input)?;
            service.move_before(target, *before)?;
            Ok(receipt("moved", target))
        }
        Command::Approve { target: input } => {
            let (_, target) = target(service, input)?;
            service.decide(target, true, "Approved via CLI")?;
            Ok(receipt("approved", target))
        }
        Command::Reject {
            target: input,
            reason,
        } => {
            let (_, target) = target(service, input)?;
            service.decide(target, false, reason)?;
            Ok(receipt("rejected", target))
        }
        Command::Import { file, before, .. } => {
            Ok(created(service.import(&transfer::import(file)?, *before)?))
        }
        Command::Export {
            file,
            scope,
            overwrite,
        } => {
            let definitions = tasks(service, *scope)?
                .into_iter()
                .map(|t| t.definition().definition.clone())
                .collect::<Vec<_>>();
            let data = transfer::encode(&definitions)?;
            let expected = destination(file, *overwrite)?;
            transfer::export(file, &data, expected.as_deref())?;
            Ok(Reply {
                data: json!({"path":file,"count":definitions.len()}),
                text: format!(
                    "Exported {} definitions to {}\n",
                    definitions.len(),
                    output::safe(&file.to_string_lossy())
                ),
            })
        }
        Command::SettingsExport { file, overwrite } => {
            settings_export(service, paths, file, *overwrite)
        }
        Command::SettingsImport { .. } => unreachable!("settings import dispatch"),
        Command::Events { after, limit } => {
            let events = service.events_after(*after, *limit)?;
            Ok(Reply {
                data: json!({"events":events,"next_after":events.last().map_or(*after, |e| e.id)}),
                text: if events.is_empty() {
                    "No events.\n".into()
                } else {
                    events
                        .iter()
                        .map(|e| {
                            format!(
                                "{}\t{}\t{}\t{}\n",
                                e.id,
                                e.occurred_at_ms,
                                e.kind,
                                output::safe(&e.message)
                            )
                        })
                        .collect()
                },
            })
        }
        Command::Stats => stats(service),
        Command::Breakdown { .. } => Err(Failure::usage("proposal command was not dispatched")),
        Command::Tool { .. } => Err(Failure::usage("tool command was not dispatched")),
    }
}

fn edit(service: &mut Service, input: &Target, pending: bool, changes: &Changes) -> Result<Reply> {
    let (task, target) = target(service, input)?;
    let selected = task.definition();
    let revision = if pending {
        task.revisions
            .iter()
            .rev()
            .find(|r| {
                r.lifecycle == "draft"
                    && (selected.lifecycle != "ready" || r.number > selected.number)
            })
            .ok_or_else(|| Failure::missing("Task has no pending draft"))?
    } else {
        selected
    };
    let mut d = revision.definition.clone();
    if changes.preview_project_defaults {
        let defaults = service.defaults()?;
        return Ok(Reply {
            data: json!({"action":"preview_project_defaults","id":target.id,"models":app::ROLES.iter().zip(defaults.iter()).map(|(role, model)| (*role, model)).collect::<std::collections::BTreeMap<_, _>>()}),
            text: app::ROLES
                .iter()
                .zip(defaults.iter())
                .map(|(role, model)| {
                    format!(
                        "{}\n",
                        crate::presentation::role_setting(role, model.as_ref())
                    )
                })
                .collect(),
        });
    }
    if changes.apply_project_defaults {
        d.models = service.defaults()?;
    }
    if let Some(title) = &changes.title {
        d.title.clone_from(title);
    }
    if let Some(goal) = &changes.goal {
        d.goal.clone_from(goal);
    }
    if let Some(k) = changes.kind {
        d.kind = kind(k);
        // The kind's own default applies again unless a category is named, and the
        // project's default lenses unless lenses are chosen.
        d.category = None;
        d.lenses = None;
    }
    if let Some(name) = &changes.category {
        d.category = Some(name.clone());
    }
    if let Some(lenses) = changes.lenses.selection() {
        d.lenses = Some(lenses);
    }
    if !changes.criterion.is_empty() {
        d.criteria.clone_from(&changes.criterion);
    }
    changes.settings.apply(&mut d)?;
    let ready = changes.approval.map_or(revision.lifecycle == "ready", |a| {
        matches!(a, Approval::Ready)
    });
    service.revise(target, &d, ready)?;
    Ok(receipt("revised", target))
}
fn stats(service: &mut Service) -> Result<Reply> {
    let snapshot = service.snapshot_brief()?;
    let all: Vec<_> = snapshot.queue.iter().chain(&snapshot.history).collect();
    let succeeded = all
        .iter()
        .filter(|t| matches!(t.lifecycle.as_str(), "succeeded" | "succeeded_override"))
        .count();
    let timing = service.project_timing()?;
    let failed = timing.failed;
    let active_ms = timing.active_ms;
    let waiting_ms = timing.waiting_ms;
    let usage = service.project_usage()?;
    let cost = usage.cost_microusd;
    let delivered = service.delivered_by_model()?;
    let limits = service.resource_limit_stats()?;
    let mut text = format!(
        "Queue: {}\nHistory: {}\nSucceeded: {succeeded}\nAttempts: {}\nFailed attempts: {failed}\nActive: {}\nWaiting: {}\nProject usage: {}\n{}",
        snapshot.queue.len(),
        snapshot.history.len(),
        timing.attempts,
        crate::application::limits::elapsed(active_ms),
        crate::application::limits::elapsed(waiting_ms),
        usage.label(),
        cost.map_or_else(String::new, |n| format!("Recorded cost (micro-USD): {n}\n"))
    );
    if !delivered.is_empty() {
        text.push_str("Cost to result, average per delivered task, by execution model:\n");
    }
    for model in &delivered {
        text.push_str(&format!(
            "  {}: {} task(s) · {} · {} new tokens · {} cached · {:.1} repair rounds\n",
            output::safe(&model.model),
            model.tasks,
            crate::application::limits::elapsed(model.active_ms),
            crate::application::usage_report::count(Some(model.new_tokens)),
            crate::application::usage_report::count(Some(model.cached_tokens)),
            model.repair_rounds,
        ));
    }
    text.push_str(&crate::application::resource_breach::limit_lines(&limits));
    Ok(Reply {
        data: json!({"queue":snapshot.queue.len(),"history":snapshot.history.len(),"succeeded":succeeded,"attempts":timing.attempts,"failed_attempts":failed,"active_ms":active_ms,"waiting_ms":waiting_ms,"recorded_cost_microusd":cost,"usage":usage,"delivered_by_model":delivered,"resource_limits":limits}),
        text,
    })
}

/// `tool` and its actions.
pub(super) fn tool(
    service: &mut Service,
    paths: &crate::instance::Paths,
    action: &ToolAction,
) -> Result<Reply> {
    Ok(match action {
        ToolAction::ProvisionPlan { recipe, source } => {
            let plan = service.provision_plan(paths, recipe, *source)?;
            Reply {
                text: format!(
                    "{}\n",
                    serde_json::to_string_pretty(&plan).expect("plan JSON")
                ),
                data: json!({"plan":plan}),
            }
        }
        ToolAction::ProvisionMode { mode } => {
            let enabled = matches!(mode, ProvisionMode::Automatic);
            service.set_provision_enabled(enabled)?;
            Reply {
                text: format!(
                    "provisioning mode: {}\n",
                    if enabled { "automatic" } else { "manual" }
                ),
                data: json!({"mode":if enabled { "automatic" } else { "manual" }}),
            }
        }
        ToolAction::ProvisionConsent { recipe, source } => {
            service.consent_to_provision(recipe, *source)?;
            Reply {
                text: format!("recorded human license consent for {recipe}\n"),
                data: json!({"action":"consented","recipe":recipe}),
            }
        }
        ToolAction::ProvisionInstall { recipe, source } => {
            let waiting = service.provision_target()?;
            let id = service.provision_android(paths, recipe, *source)?;
            let (rechecked, resumed) =
                crate::runner::continue_after_provision(service, paths, waiting)?;
            Reply {
                text: format!(
                    "published and bound Android SDK generation #{id}; dependency rechecked: {rechecked}; resumed: {resumed}\n"
                ),
                data: json!({"action":"provisioned","id":id,"rechecked":rechecked,"resumed":resumed}),
            }
        }
        ToolAction::ProvisionStatus => {
            let status = service.provision_status(paths)?;
            Reply {
                text: format!(
                    "{}\n",
                    serde_json::to_string_pretty(&status).expect("status JSON")
                ),
                data: json!({"status":status}),
            }
        }
        ToolAction::ProvisionCancel => {
            service.cancel_provision(paths)?;
            Reply {
                text: "provisioning cancellation requested\n".into(),
                data: json!({"action":"cancellation_requested"}),
            }
        }
        ToolAction::List => {
            let tools = service.tools()?;
            Reply {
                data: json!({"tools":tools}),
                text: tools
                    .iter()
                    .map(|t| {
                        format!(
                            "#{} v{} {} {} {} {} {} {} {} {}\n",
                            t.id,
                            t.row_version,
                            t.name,
                            t.version,
                            t.platform,
                            t.architecture,
                            t.path.display(),
                            t.provenance,
                            if t.ready {
                                "ready"
                            } else {
                                "changed or missing"
                            },
                            t.binding_version
                                .map_or(String::new(), |v| format!("bound v{v}"))
                        )
                    })
                    .collect(),
            }
        }
        ToolAction::Register {
            name,
            version,
            platform,
            architecture,
            path,
            components,
            managed,
        } => {
            let id = service.register_tool(
                paths,
                &app::tools::Registration {
                    name,
                    version,
                    platform,
                    architecture,
                    components,
                    path,
                    managed: *managed,
                },
            )?;
            Reply {
                data: json!({"action":"registered","id":id}),
                text: format!("registered generation #{id}\n"),
            }
        }
        ToolAction::Bind {
            name,
            generation,
            if_version,
        } => {
            let version = service.bind_tool(name, *generation, *if_version)?;
            Reply {
                data: json!({"action":"bound","name":name,"generation":generation,"version":version}),
                text: format!("bound {name} to #{generation} v{version}\n"),
            }
        }
        ToolAction::Unbind { name, if_version } => {
            service.unbind_tool(name, *if_version)?;
            Reply {
                data: json!({"action":"unbound","name":name}),
                text: format!("unbound {name}\n"),
            }
        }
        ToolAction::Refresh {
            generation,
            version,
            components,
            if_version,
        } => {
            let row_version = service.refresh_external_tool(
                paths,
                *generation,
                *if_version,
                version,
                components,
            )?;
            Reply {
                data: json!({"action":"refreshed","id":generation,"version":row_version}),
                text: format!("refreshed generation #{generation} v{row_version}\n"),
            }
        }
    })
}

/// `cache` and its actions, through the same `build_cache` commands as the TUI.
pub(super) fn cache(
    paths: &crate::instance::Paths,
    project: &std::path::Path,
    action: Option<&CacheAction>,
) -> Result<output::Reply> {
    use crate::build_cache as cache;
    let bytes = |n: u64| format!("{n} bytes");
    match action {
        None => {
            let inv = cache::inventory(paths, project)?;
            Ok(output::Reply {
                text: inv
                    .render()
                    .lines()
                    .map(|line| output::safe(line) + "\n")
                    .collect(),
                data: json!({"cache":inv}),
            })
        }
        Some(CacheAction::Clean { apply }) => {
            let done = cache::clean(paths, *apply)?;
            let mut text = format!(
                "{} cleanup of {} owned cache(s); {} abandoned scratch run(s) reclaimed\n",
                if *apply { "Applied" } else { "Preview" },
                done.reports.len(),
                done.scratch_reclaimed
            );
            for r in &done.reports {
                text.push_str(&match &r.deferred {
                    Some(why) => format!("  {}: deferred, {why}\n", r.root.display()),
                    None => format!(
                        "  {}: {} generation(s) {}, {} freed, {} protected; {} → {}{}\n",
                        r.root.display(),
                        r.removed_generations,
                        if *apply {
                            "removed"
                        } else {
                            "would be removed"
                        },
                        bytes(r.freed_bytes),
                        r.protected_generations,
                        bytes(r.before_bytes),
                        bytes(r.after_bytes),
                        if r.over_capacity {
                            " · STILL OVER LIMIT (only warm or protected output remains)"
                        } else {
                            ""
                        },
                    ),
                });
                for note in &r.skipped {
                    text.push_str(&format!("    {note}\n"));
                }
            }
            Ok(output::Reply {
                data: json!({"applied":apply,"scratch_reclaimed":done.scratch_reclaimed,"caches":done.reports}),
                text,
            })
        }
        Some(CacheAction::Adopt { path }) => {
            let target = path.clone().unwrap_or_else(|| project.join("target"));
            let claim = cache::adopt(paths, project, &target)?;
            Ok(output::Reply {
                data: json!({"root":claim.root,"already_owned":claim.already_owned}),
                text: format!(
                    "{} {}\n",
                    if claim.already_owned {
                        "Already owned:"
                    } else {
                        "Now owned:"
                    },
                    claim.root.display()
                ),
            })
        }
        Some(CacheAction::Limits {
            max_bytes,
            max_files,
            keep_generations,
            grace_secs,
            min_free_bytes,
            if_version,
        }) => {
            let current = cache::policy(paths)?;
            let mut next = current;
            let edits = [
                max_bytes,
                max_files,
                keep_generations,
                grace_secs,
                min_free_bytes,
            ];
            if edits.iter().any(|e| e.is_some()) {
                if if_version.is_some_and(|v| v != current.version) {
                    return Err(crate::storage::Error::Conflict(
                        "Build cache policy changed; read it again".into(),
                    )
                    .into());
                }
                next.max_bytes = max_bytes.unwrap_or(next.max_bytes);
                next.max_files = max_files.unwrap_or(next.max_files);
                next.keep_generations = keep_generations.unwrap_or(next.keep_generations);
                next.grace_secs = grace_secs.unwrap_or(next.grace_secs);
                next.min_free_bytes = min_free_bytes.unwrap_or(next.min_free_bytes);
                next = cache::set_policy(paths, current, next)?;
            }
            Ok(output::Reply {
                data: json!({"limits":next}),
                text: format!(
                    "Build cache limits (v{}): {} bytes, {} files per cache; keep {} generations; {}s grace; {} byte free-space floor\n",
                    next.version,
                    next.max_bytes,
                    next.max_files,
                    next.keep_generations,
                    next.grace_secs,
                    next.min_free_bytes
                ),
            })
        }
    }
}
