//! Read-only launch inspection for the Current Task screen.
use crate::{
    application::{
        ROLES, Service, Task, dependency::Dependency, lifecycle::Action as TaskAction, situation,
    },
    runner::{provider::Provider, workspace},
};
use std::{fs::File, path::Path, process::Command};

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}

#[derive(Clone, Default)]
pub(crate) struct Readiness {
    pub lines: Vec<String>,
    pub blockers: usize,
    pub refresh_failed: bool,
    first_blocker: Option<String>,
    missing_check: bool,
    missing_models: bool,
    pub live: bool,
    pub revision_adoption_blocked: bool,
}

impl Readiness {
    pub fn refresh_error(reason: &str) -> Self {
        Self {
            lines: vec![format!("BLOCK · {reason} → Refresh before running")],
            blockers: 1,
            refresh_failed: true,
            ..Self::default()
        }
    }

    pub fn summary(&self) -> situation::Readiness {
        use situation::Readiness::*;
        if self.refresh_failed || self.live {
            return Unknown;
        }
        if self.missing_check && self.missing_models {
            return Blocked("Missing check and role models".into());
        }
        self.first_blocker
            .as_ref()
            .map_or(Ready, |reason| Blocked(reason.clone()))
    }

    fn check(&mut self, name: &str, result: Result<(), String>, action: &str) {
        match result {
            Ok(()) => self.lines.push(format!("OK · {name}")),
            Err(reason) => {
                self.blockers += 1;
                self.missing_check |= name == "Project checks" && reason == "No enabled check";
                self.missing_models |= name.ends_with(" model") && reason == "No model selected";
                self.first_blocker.get_or_insert_with(|| match name {
                    "Project checks" if self.missing_check => "Missing project check".into(),
                    _ if name.ends_with(" model") && reason == "No model selected" => {
                        format!("Missing {name}")
                    }
                    _ => format!("{name}: {reason}"),
                });
                self.lines
                    .push(format!("BLOCK · {name}: {reason} → {action}"));
            }
        }
    }

    fn check_dependency(&mut self, dependency: Dependency) {
        let name = format!("{} · {}", dependency.label(), dependency.requirement.stage);
        if let Some(action) = dependency.decline_restriction() {
            if dependency.state == "satisfied" {
                self.check(&name, Ok(()), "");
            } else {
                self.check(
                    &name,
                    Err(dependency
                        .necessity_reason
                        .unwrap_or(dependency.requirement.reproduction)),
                    action,
                );
            }
        } else if let Some(reason) = dependency.requirement.unsupported_probe() {
            self.check(
                &name,
                Err(reason),
                "decline or recheck to resolve the request",
            );
        } else if dependency.state == "satisfied" {
            self.check(&name, Ok(()), "");
        } else {
            self.check(
                &name,
                Err(format!(
                    "{} · {}",
                    dependency.observed.as_deref().unwrap_or("Not checked"),
                    dependency.requirement.reproduction
                )),
                "install/configure externally, then r Recheck",
            );
        }
    }

    fn check_execution_state(&mut self, task: &Task) {
        if let Some(blocker) = task.revision_adoption_blocker() {
            self.revision_adoption_blocked = true;
            self.check(
                "Execution state",
                Err(blocker),
                "s Stop to decide the draft",
            );
            return;
        }
        let state = task.state();
        let result = match state.forward() {
            Some(TaskAction::Approve) => Err("Approve a revision before Run".into()),
            Some(_) => Ok(()),
            None => Err(state.refusal(TaskAction::Run)),
        };
        self.check("Execution state", result, "v Approve / w Answer / r Run");
    }
}

fn commit_identity(report: &mut Readiness, root: &Path) {
    match crate::runner::workspace::git_identity(root) {
        Ok(identity) => report.check(
            &format!("Commit identity: {} <{}>", identity.name, identity.email),
            Ok(()),
            "",
        ),
        Err(_) => report.check(
            "Git commit identity",
            Err("Git user.name and user.email must be configured for this project".into()),
            crate::runner::workspace::GIT_IDENTITY_FIX,
        ),
    }
}

/// Only a live owner blocks. A dead guardian's leftover marker does not: the next runner
/// stops the workers it names and clears it before it starts.
fn ownership(common: &Path, name: &str, description: &str) -> Result<(), String> {
    let path = common.join(name);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Cannot inspect {description} ownership: {error}")),
    };
    match crate::runner::process::inspect(&file, |_| Ok(())) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(format!(
            "A live {description} owns the workspace; wait for release"
        )),
        Err(error) => Err(format!("Cannot inspect {description} ownership: {error}")),
    }
}

fn baseline(service: &Service, root: &Path, task: &crate::application::Task) -> Result<(), String> {
    let top = git(root, &["rev-parse", "--show-toplevel"])?;
    if root.canonicalize().map_err(|e| e.to_string())?
        != Path::new(&top).canonicalize().map_err(|e| e.to_string())?
    {
        return Err("Project must be Git root".into());
    }
    git(root, &["rev-parse", "--verify", "HEAD"])
        .map_err(|_| "Initial Git commit required".to_owned())?;
    crate::runner::queue::check_startup_git(service, root, task)
        .map_err(|error| error.to_string())?;
    if workspace::is_clean(root).map_err(|error| error.to_string())? {
        return Ok(());
    }
    let head = git(root, &["rev-parse", "HEAD"])?;
    let base = service.attempt_base(task.id).map_err(|e| e.to_string())?;
    let own = crate::runner::holds_own_work(task)
        || service.replan_pending(task.id).map_err(|e| e.to_string())?
        || service
            .inherits_delivery_handoff(task.id)
            .map_err(|e| e.to_string())?;
    if !own
        || crate::runner::workspace::retains_work_from(root, base.as_deref(), &head)
            .map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    Err("The retained task and this checkout have different Git baselines".into())
}

fn writable_network(report: &mut Readiness, service: &Service, provider: Option<Provider>) {
    let network = service.agent_network().map_err(|e| e.to_string());
    report.check(
        &format!(
            "Writable workers (execution and repair) · Agent network {} · {}",
            if network.as_ref().is_ok_and(|enabled| *enabled) {
                "On"
            } else {
                "Off"
            },
            provider.map_or("provider unset", |provider| provider.label())
        ),
        network.and_then(|enabled| {
            provider.map_or(Ok(()), |provider| {
                provider
                    .writable_network(enabled)
                    .map_err(|e| e.to_string())
            })
        }),
        "Esc, 9 Config, e Preferences: Agent network On; or m Defaults: Codex execution",
    );
}

/// What blocks running `current` (its displayed state and stored task), or the project
/// when there is no current task.
pub(crate) fn inspect(
    service: &Service,
    current: Option<&Task>,
    active: Option<&situation::Situation>,
) -> Readiness {
    let mut report = Readiness::default();
    if let Some(active) = active {
        report.live = true;
        report.lines.push(format!(
            "{}{}",
            active.label(),
            active
                .detail()
                .map_or(String::new(), |detail| format!(" · {detail}"))
        ));
        return report;
    }
    let Some(task) = current else {
        if let Ok(root) = service.project_root() {
            commit_identity(&mut report, &root);
        }
        // No task yet: report what the project itself still needs.
        match crate::runner::setup::problems(service) {
            Ok(problems) if problems.is_empty() => report
                .lines
                .push("OK · Project setup: checks and model defaults are ready; add a task".into()),
            Ok(problems) => {
                for problem in problems {
                    if problem.item == "Git commit identity" {
                        continue;
                    }
                    let action = if problem.item == "Project check" {
                        "c Checks"
                    } else if problem.item.ends_with(" model") {
                        "d Defaults"
                    } else {
                        &problem.fix
                    };
                    report.check(&problem.item, Err(problem.reason), action);
                }
            }
            Err(error) => report.check("Project setup", Err(error.to_string()), "u Refresh"),
        }
        let provider = service.project_defaults().ok().and_then(|models| {
            models[0]
                .as_ref()
                .and_then(|model| Provider::of(model).ok())
        });
        writable_network(&mut report, service, provider);
        return report;
    };
    let state = task.state();
    let definition = task.definition();
    match service.dependencies(task.id) {
        Ok(dependencies) => {
            for dependency in dependencies
                .into_iter()
                .filter(|dependency| dependency.probe_ready())
            {
                report.check_dependency(dependency);
            }
        }
        Err(error) => return Readiness::refresh_error(&error.to_string()),
    }
    let root = service.project_root();
    report.check_execution_state(task);
    report.check(
        "Project checks",
        if !definition.runs_checks() {
            Ok(())
        } else {
            service
                .checks()
                .map_err(|e| e.to_string())
                .and_then(|checks| {
                    if checks.is_empty() {
                        Err("No enabled check".into())
                    } else {
                        Ok(())
                    }
                })
        },
        "c Checks",
    );
    match (task.ready_revision(), task.pending_revision()) {
        (Some(ready), Some(draft)) if state.allows(TaskAction::Approve) => {
            report.lines.push(format!(
                "Ready revision {} · Revision {} needs approval\nDraft: {}",
                ready.number, draft.number, draft.definition.title
            ))
        }
        (Some(ready), Some(draft)) => {
            let line = if let Some(attempt) = task.attempt_to_replace() {
                format!(
                    "Attempt remains on revision {}. Revision {} is ready.",
                    attempt.revision, ready.number
                )
            } else {
                let effective = task
                    .attempts
                    .last()
                    .filter(|attempt| {
                        matches!(attempt.state.as_str(), "running" | "paused" | "waiting")
                    })
                    .map_or_else(
                        || format!("Ready revision {}", ready.number),
                        |attempt| format!("Attempt continues on revision {}", attempt.revision),
                    );
                format!(
                    "{effective}. Use s Stop to decide revision {}.",
                    draft.number
                )
            };
            report.lines.push(line);
        }
        (_, draft) => report.check(
            "Approval",
            draft.map_or(Ok(()), |draft| {
                Err(format!("Revision {} needs approval", draft.number))
            }),
            if state.allows(TaskAction::Approve) {
                "v Approve / n Reject"
            } else {
                "s Stop to decide the pending revision"
            },
        ),
    }
    report.check(
        "Task",
        if definition.definition.kind.runs_ai() {
            Ok(())
        } else {
            Err("Human work has no AI run".into())
        },
        "D Mark done",
    );
    // Review, validation and remediation come from the project's current defaults.
    let inherited = service
        .inheriting_oversight(&definition.definition)
        .unwrap_or_else(|_| definition.definition.clone());
    for (index, role) in ROLES.iter().enumerate() {
        let model = inherited.models[index].as_ref();
        let valid = match model {
            None => Err("No model selected".into()),
            Some(model) if Provider::of(model).is_err() => Err(format!(
                "Provider {} is not supported; use {}",
                model.provider,
                crate::runner::provider::SUPPORTED
            )),
            Some(model) => service
                .validate_model(role, model)
                .map_err(|error| error.to_string()),
        };
        report.check(
            &format!("{role} model"),
            valid,
            if index == 0 { "m Models" } else { "9 Config" },
        );
    }
    let writable = inherited.models[0]
        .as_ref()
        .and_then(|model| Provider::of(model).ok());
    writable_network(&mut report, service, writable);
    let mut providers: Vec<_> = inherited
        .models
        .iter()
        .flatten()
        .filter_map(|model| Provider::of(model).ok())
        .collect();
    providers.sort_by_key(|provider| provider.name());
    providers.dedup();
    for provider in providers {
        report.check(
            &format!("{} CLI", provider.label()),
            provider.executable().map(|_| ()).map_err(|e| e.to_string()),
            &format!("install/sign in to {}, then Refresh", provider.label()),
        );
    }
    report.check(
        "Read-only sandbox",
        crate::runner::sandbox::available().map_err(|e| e.to_string()),
        "install bubblewrap (bwrap), then Refresh",
    );
    match root {
        Ok(root) => {
            commit_identity(&mut report, &root);
            let common = workspace::Workspace::common_dir(&root)
                .map_err(|error| error.to_string())
                .and_then(|dir| {
                    dir.ok_or_else(|| "Registered folder has no Git checkout".to_owned())
                });
            let action = if common.is_ok() {
                "wait for release"
            } else {
                "inspect Git worktree"
            };
            report.check(
                "Supervisor ownership",
                common
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|path| ownership(path, "ktask-runner.lock", "supervisor")),
                action,
            );
            report.check(
                "Worker ownership",
                common
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|path| ownership(path, "ktask-worker.lock", "worker")),
                action,
            );
            report.check(
                "Workspace baseline",
                baseline(service, &root, task),
                "inspect Git worktree",
            );
        }
        Err(error) => {
            report.check(
                "Supervisor ownership",
                Err(error.to_string()),
                "inspect project path",
            );
            report.check(
                "Worker ownership",
                Err("Project path unavailable".into()),
                "inspect project path",
            );
            report.check(
                "Workspace baseline",
                Err("Project path unavailable".into()),
                "inspect project path",
            );
        }
    }
    report
}
