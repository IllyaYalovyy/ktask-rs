//! Owner-facing messages from the current cause. The runner never calls this projection.
use super::{
    Task,
    dependency::{Dependency, LocalProbe, VersionBound},
    progress::Repair,
    situation::{Situation, Wait},
};
use std::path::{Path, PathBuf};

pub(crate) const SETUP_FILE: &str = "ktask-dependencies.json";

#[derive(Clone, PartialEq, Eq)]
enum Cause {
    Dependency(Vec<Unmet>),
    DependencyDecision(String, Option<String>),
    Provider(Wait),
    Repair(Repair),
    RepairRound(String),
}

#[derive(Clone, PartialEq, Eq)]
struct Unmet {
    kind: String,
    item: String,
    version: Option<String>,
    version_bound: VersionBound,
    version_text: Option<String>,
    observed: Option<String>,
}

impl Cause {
    fn of(task: &Task, situation: &Situation, dependencies: &[Dependency]) -> Option<Self> {
        match situation {
            Situation::Dependency => {
                let attempt = waiting_dependency(task);
                let waiting = dependencies
                    .iter()
                    .filter(|dependency| dependency.awaits_resolution(attempt));
                if let Some(report) = attempt
                    .and_then(|_| task.attempts.last())
                    .and_then(|last| last.report.as_deref())
                    && (report.starts_with(super::dependency::INTERRUPTED_RECHECK)
                        || dependencies.iter().any(|dependency| {
                            dependency.state == "waiting"
                                && dependency.necessity_reason.as_deref() == Some(report)
                        }))
                {
                    let version = waiting
                        .clone()
                        .find(|d| d.necessity_reason.as_deref() == Some(report))
                        .or_else(|| waiting.clone().next())
                        .and_then(Dependency::version_text);
                    return Some(Self::DependencyDecision(report.to_owned(), version));
                }
                let unmet: Vec<_> = waiting
                    .map(|dependency| Unmet::of(dependency, dependency.observed.clone()))
                    .collect();
                (!unmet.is_empty()).then_some(Self::Dependency(unmet))
            }
            Situation::Provider(wait) => Some(Self::Provider(*wait)),
            Situation::Executing => {
                let attempt = task.attempts.last()?;
                attempt
                    .repair_rounds
                    .iter()
                    .find(|round| round.active)
                    .map(|round| Self::RepairRound(round.reason()))
                    .or_else(|| attempt.repair.clone().map(Self::Repair))
            }
            _ => None,
        }
    }
}

pub(crate) struct Explanation {
    task: i64,
    cause: Cause,
    pub message: Message,
    pub setup: Option<String>,
}

pub(crate) enum Message {
    Dependency(DependencyMessage),
    DependencyDecision(String),
    Provider(String),
    Repair(String),
}

pub(crate) struct DependencyMessage {
    pub action: String,
    pub setup_item: Option<String>,
    pub additional: usize,
}

pub(crate) const RECHECK_HINT: &str = "Recheck asks the remediator to look again";
pub(crate) const FOLLOW_PROJECT_SETUP: &str = "Follow the project setup directions";

impl Message {
    pub fn summary(&self, recheck: &str) -> String {
        match self {
            Self::Dependency(dependency) => {
                let more = if dependency.additional > 0 {
                    format!(" · +{} in Readiness", dependency.additional)
                } else {
                    String::new()
                };
                format!("{} · {recheck}{more}", dependency.action)
            }
            Self::DependencyDecision(message) => {
                format!("{message} · {RECHECK_HINT}")
            }
            Self::Provider(summary) => summary.clone(),
            Self::Repair(reason) => format!("Repair · {reason}"),
        }
    }
}

impl Explanation {
    pub(crate) fn version_text(&self) -> Option<&str> {
        match &self.cause {
            Cause::Dependency(unmet) => unmet.first()?.version_text.as_deref(),
            Cause::DependencyDecision(_, version) => version.as_deref(),
            _ => None,
        }
    }

    pub fn refresh(
        cached: &mut Option<Self>,
        task: &Task,
        situation: &Situation,
        dependencies: &[Dependency],
        project: impl FnOnce() -> Option<(PathBuf, Option<String>)>,
    ) {
        let Some(cause) = Cause::of(task, situation, dependencies) else {
            *cached = None;
            return;
        };
        if cached
            .as_ref()
            .is_some_and(|old| old.task == task.id && old.cause == cause)
        {
            return;
        }
        let (message, setup) = match &cause {
            Cause::Dependency(unmet) => {
                let instructions = project()
                    .and_then(|(root, baseline)| {
                        read_setup(&root, baseline.as_deref().unwrap_or("HEAD"))
                    })
                    .unwrap_or_default();
                let (message, setup) = dependency_message(unmet, &instructions);
                (Message::Dependency(message), setup)
            }
            Cause::DependencyDecision(message, _) => {
                (Message::DependencyDecision(one_line(message)), None)
            }
            Cause::Provider(wait) => (Message::Provider(wait.detail()), None),
            Cause::Repair(repair) => (Message::Repair(one_line(&repair.why)), None),
            Cause::RepairRound(reason) => (Message::Repair(reason.clone()), None),
        };
        *cached = Some(Self {
            task: task.id,
            cause,
            message,
            setup,
        });
    }
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Unmet {
    fn of(dependency: &Dependency, observed: Option<String>) -> Self {
        let requirement = &dependency.requirement;
        let (version, version_bound) = if dependency.version_dropped {
            (None, VersionBound::Minimum)
        } else {
            (requirement.version.clone(), requirement.version_bound)
        };
        Self {
            kind: requirement.kind.clone(),
            item: requirement.item.clone(),
            version,
            version_bound,
            version_text: dependency.version_text(),
            observed,
        }
    }

    fn label(&self, item: &str) -> String {
        match &self.version {
            Some(version) => format!("{item} {}{version}", self.version_bound.symbol()),
            None => item.to_owned(),
        }
    }

    fn short_item(&self) -> &str {
        Path::new(&self.item)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&self.item)
    }

    fn action(&self) -> String {
        if LocalProbe::for_kind(&self.kind).is_none() {
            return format!(
                "{} {} has no local probe",
                self.kind,
                self.label(&self.item)
            );
        }
        let observed = self.observed.as_deref().unwrap_or_default();
        let item = self.short_item();
        let name = self.label(item);
        if observed.starts_with("PROVIDER_DENIED|") {
            format!("Make {name} accessible to the worker")
        } else if observed.starts_with("MISSING_LICENSE:") {
            format!("Set up the license at {name}")
        } else if observed.starts_with("ABSENT_HARDWARE:") {
            format!("Make device {name} available")
        } else if observed.starts_with("TRANSIENT:") {
            format!("Verify access to {name}")
        } else if self.kind == "capability" {
            format!("Make {name} accessible")
        } else if self.item.starts_with('/') {
            format!("Make {name} executable")
        } else {
            format!("Make {name} executable on PATH")
        }
    }
}

fn dependency_message(
    unmet: &[Unmet],
    instructions: &[Setup],
) -> (DependencyMessage, Option<String>) {
    let first = &unmet[0];
    let (action, setup_item) = match setup_for(first, instructions) {
        Some(setup) => {
            let item = first.short_item();
            let step = if setup.contains(['\n', '\t']) {
                FOLLOW_PROJECT_SETUP
            } else {
                setup.as_str()
            };
            (
                format!("{} · {step}", first.label(item)),
                Some(item.to_owned()),
            )
        }
        None => (first.action(), None),
    };
    let setup = unmet
        .iter()
        .filter_map(|dependency| {
            setup_for(dependency, instructions).map(|setup| {
                format!(
                    "{} · {}\n{setup}",
                    dependency.version_text.as_ref().map_or_else(
                        || dependency.item.clone(),
                        |version| format!("{} {version}", dependency.item),
                    ),
                    SETUP_FILE
                )
            })
        })
        .collect::<Vec<_>>();
    (
        DependencyMessage {
            action,
            setup_item,
            additional: unmet.len() - 1,
        },
        (!setup.is_empty()).then(|| setup.join("\n\n")),
    )
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    kind: String,
    item: String,
    version: Option<String>,
    #[serde(default)]
    version_bound: VersionBound,
    setup: Option<String>,
    install_script: Option<String>,
}

fn setup_for(dependency: &Unmet, instructions: &[Setup]) -> Option<String> {
    LocalProbe::for_kind(&dependency.kind)?;
    if dependency.observed.as_deref().is_some_and(|observed| {
        observed.starts_with("PROVIDER_DENIED|") || observed.starts_with("TRANSIENT:")
    }) {
        return None;
    }
    let mut matching = instructions.iter().filter(|entry| {
        entry.kind == dependency.kind
            && entry.item == dependency.item
            && entry.version == dependency.version
            && entry.version_bound == dependency.version_bound
    });
    let entry = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let text = entry.setup.as_deref().map(str::trim).filter(|setup| {
        !setup.is_empty()
            && !setup
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    });
    let script = entry
        .install_script
        .as_deref()
        .filter(|path| {
            !path.is_empty()
                && !path.chars().any(char::is_control)
                && !Path::new(path).is_absolute()
                && Path::new(path).file_name().is_some()
                && Path::new(path).components().all(|part| {
                    matches!(
                        part,
                        std::path::Component::CurDir | std::path::Component::Normal(_)
                    )
                })
        })
        .map(|path| format!("Install script {path}"));
    let setup = text
        .into_iter()
        .map(str::to_owned)
        .chain(script)
        .collect::<Vec<_>>();
    (!setup.is_empty()).then(|| setup.join("\n"))
}

fn read_setup(project: &Path, baseline: &str) -> Option<Vec<Setup>> {
    use crate::runner::workspace::git;
    // Pin the blob before checking its size. A worker's current edits cannot provide setup text.
    let source = format!("{baseline}:{SETUP_FILE}");
    let blob = git(
        project,
        &["rev-parse", "--verify", "--end-of-options", &source],
    )
    .ok()?;
    let size = git(project, &["cat-file", "-s", &blob])
        .ok()?
        .parse::<usize>()
        .ok()?;
    if size > 64 * 1024 {
        return None;
    }
    let contents = git(project, &["cat-file", "blob", &blob]).ok()?;
    serde_json::from_str(&contents).ok()
}

pub(crate) fn dependency_setup(
    project: &Path,
    baseline: &str,
    dependency: &Dependency,
) -> Option<String> {
    let unmet = Unmet::of(dependency, None);
    setup_for(&unmet, &read_setup(project, baseline)?)
}

pub(crate) fn setup_source(
    service: &super::Service,
    task: &Task,
) -> Option<(PathBuf, Option<String>)> {
    let baseline = if waiting_dependency(task).is_some() {
        service.attempt_base(task.id).ok()?
    } else {
        None
    };
    Some((service.project_root().ok()?, baseline))
}

fn waiting_dependency(task: &Task) -> Option<i64> {
    task.attempts
        .last()
        .filter(|attempt| {
            attempt.state == "waiting" && attempt.wait_reason.as_deref() == Some("dependency")
        })
        .map(|attempt| attempt.id)
}
