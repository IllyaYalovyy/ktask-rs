//! Owner-facing messages from the current cause. The runner never calls this projection.
use super::{
    Task,
    dependency::{Dependency, LocalProbe, VersionBound},
    progress::Repair,
    situation::{Situation, Wait},
};
use std::path::Path;

pub(crate) const SETUP_FILE: &str = "ktask-dependencies.json";

#[derive(Clone, PartialEq, Eq)]
enum Cause {
    Provider(Wait),
    Repair(Repair),
    RepairRound(String),
}

impl Cause {
    fn of(task: &Task, situation: &Situation) -> Option<Self> {
        match situation {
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
}

pub(crate) enum Message {
    Provider(String),
    Repair(String),
}

impl Message {
    pub fn summary(&self) -> String {
        match self {
            Self::Provider(summary) => summary.clone(),
            Self::Repair(reason) => format!("Repair · {reason}"),
        }
    }
}

impl Explanation {
    pub fn refresh(cached: &mut Option<Self>, task: &Task, situation: &Situation) {
        let Some(cause) = Cause::of(task, situation) else {
            *cached = None;
            return;
        };
        if cached
            .as_ref()
            .is_some_and(|old| old.task == task.id && old.cause == cause)
        {
            return;
        }
        let message = match &cause {
            Cause::Provider(wait) => Message::Provider(wait.detail()),
            Cause::Repair(repair) => Message::Repair(one_line(&repair.why)),
            Cause::RepairRound(reason) => Message::Repair(reason.clone()),
        };
        *cached = Some(Self {
            task: task.id,
            cause,
            message,
        });
    }
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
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

fn setup_for(dependency: &Dependency, instructions: &[Setup]) -> Option<String> {
    let requirement = &dependency.requirement;
    LocalProbe::for_kind(&requirement.kind)?;
    let (version, bound) = if dependency.version_dropped {
        (None, VersionBound::Minimum)
    } else {
        (requirement.version.clone(), requirement.version_bound)
    };
    let mut matching = instructions.iter().filter(|entry| {
        entry.kind == requirement.kind
            && entry.item == requirement.item
            && entry.version == version
            && entry.version_bound == bound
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

/// The project's committed setup directions for this prerequisite, if it has any.
pub(crate) fn dependency_setup(
    project: &Path,
    baseline: &str,
    dependency: &Dependency,
) -> Option<String> {
    setup_for(dependency, &read_setup(project, baseline)?)
}
