//! Everything the owner can edit is a plain file: settings, prompts, workflows, project memory.
//! Defaults are built in. A file exists on disk only once it was edited, so defaults can improve.
use crate::{db::Db, shutdown};
use anyhow::{Context, Result, bail};
use include_dir::{Dir, include_dir};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_yaml_ng::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Path, PathBuf},
};

static DEFAULTS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/defaults");

#[derive(Clone, Debug)]
pub struct Home(pub PathBuf);

impl Home {
    /// `KTASK_MK4_HOME`, or `~/.local/state/ktask-mk4`.
    pub fn open() -> Result<Self> {
        let path = match std::env::var_os("KTASK_MK4_HOME") {
            Some(path) => PathBuf::from(path),
            None => home_dir()?.join(".local/state/ktask-mk4"),
        };
        std::fs::create_dir_all(path.join("projects"))?;
        Ok(Self(path.canonicalize()?))
    }

    /// The folder of every project, by name. Reads none of the projects.
    pub fn folders(&self) -> Result<Vec<PathBuf>> {
        let mut folders = Vec::new();
        for entry in std::fs::read_dir(self.0.join("projects"))? {
            let dir = entry?.path();
            if dir.join("project.yaml").exists() {
                folders.push(dir);
            }
        }
        folders.sort();
        Ok(folders)
    }

    /// Every project. One whose settings cannot be read hides none of the others.
    pub fn projects(&self) -> Result<Projects> {
        let mut found = Projects::default();
        for dir in self.folders()? {
            match self.load(dir) {
                Ok(project) => found.usable.push(project),
                Err(error) => found.unusable.push(format!("{error:#}")),
            }
        }
        Ok(found)
    }

    /// Adds a project whose files `fill` writes into the folder it is given. The project appears
    /// among the others only when it is complete, as open screens look for new ones.
    pub fn new_project<T>(&self, name: &str, fill: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        if name.is_empty() || name.starts_with('.') || name.contains('/') {
            bail!("{name:?} cannot be used as a project name.");
        }
        let dir = self.0.join("projects").join(name);
        if dir.exists() {
            bail!("A project named {name} already exists.");
        }
        let staging = self.0.join(format!("new-{}", std::process::id()));
        std::fs::create_dir_all(&staging)?;
        let added = fill(&staging).and_then(|filled| {
            // Here nobody else can open the database while it is made or upgraded.
            Db::open(&self.load(staging.clone())?)?;
            std::fs::rename(&staging, &dir)?;
            Ok(filled)
        });
        if added.is_err() {
            std::fs::remove_dir_all(&staging)?;
        }
        added
    }

    pub fn project(&self, name: &str) -> Result<Project> {
        let dir = self.0.join("projects").join(name);
        if !dir.join("project.yaml").exists() {
            bail!("There is no project named {name}. See `ktask-mk4 projects`.");
        }
        self.load(dir)
    }

    /// A text for all projects: the owner's edit, or the default if there is one.
    pub fn text(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let edited = read_if_there(&self.0.join(name))?;
        Ok(edited.or_else(|| default_text(name).ok().map(String::into_bytes)))
    }

    /// The project in `dir`, which an import reads before it is in its place.
    pub fn load(&self, dir: PathBuf) -> Result<Project> {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file = dir.join("project.yaml");
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("{} cannot be read", file.display()))?;
        let settings = serde_yaml_ng::from_str(&text)
            .with_context(|| format!("{} is not valid", file.display()))?;
        Ok(Project {
            name,
            dir,
            home: self.clone(),
            settings,
        })
    }
}

#[derive(Default)]
pub struct Projects {
    /// By name.
    pub usable: Vec<Project>,
    /// Why each of the others cannot be opened, naming its file.
    pub unusable: Vec<String>,
}

fn read_if_there(file: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(file) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context(format!("{} cannot be read", file.display())),
    }
}

fn remove_if_there(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

pub fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The repository's folder. ktask-mk4 works in it, one task at a time, on a branch per task.
    pub root: PathBuf,
    #[serde(default = "main_branch")]
    pub base: String,
    /// `push` publishes each task to the base branch of origin; `local` commits to that branch
    /// in the folder and pushes nothing.
    pub deliver: Delivery,
    /// No task starts while the disk with `root` is fuller than this; 0 turns that off.
    #[serde(default = "disk_limit", deserialize_with = "percent_or_off")]
    pub disk_limit_percent: u8,
    #[serde(default)]
    pub checks: Checks,
    /// A shell command, run in `root` after each delivered task and when the disk is too full to
    /// begin one, that removes what the builds and checks of tasks leave there.
    #[serde(default)]
    pub cleanup: Option<String>,
    /// Files and folders that a task may change only with the owner's approval.
    #[serde(default)]
    pub protected: Vec<String>,
    /// Tasks from `tasks/` that ktask-mk4 queues again and again: `simplify: every 20 tasks`.
    #[serde(default)]
    pub schedule: BTreeMap<String, Every>,
    #[serde(default)]
    pub models: BTreeMap<String, Model>,
}

/// `every 20 tasks` counts deliveries; `every 30 days` counts days.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(try_from = "String", into = "String")]
pub enum Every {
    Tasks(i64),
    Days(i64),
}

impl TryFrom<String> for Every {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let number = |word: &str| word.parse().ok().filter(|n| *n > 0);
        match words[..] {
            ["every", n, "tasks" | "task"] => number(n).map(Self::Tasks),
            ["every", n, "days" | "day"] => number(n).map(Self::Days),
            _ => None,
        }
        .ok_or(format!(
            "write `every 20 tasks` or `every 30 days`, not `{text}`"
        ))
    }
}

impl From<Every> for String {
    fn from(every: Every) -> Self {
        every.to_string()
    }
}

impl std::fmt::Display for Every {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Tasks(n) => write!(f, "every {n} tasks"),
            Self::Days(n) => write!(f, "every {n} days"),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Push,
    Local,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Checks {
    pub focused: Option<String>,
    pub full: Option<String>,
    /// Runs the tests and writes an lcov report to the file named in $KTASK_MK4_COVERAGE.
    #[serde(default)]
    pub coverage: Option<String>,
}

fn disk_limit() -> u8 {
    75
}

/// A disk is never more than 100% full, so a higher limit would hold nothing back.
fn percent_or_off<'de, D: Deserializer<'de>>(value: D) -> Result<u8, D::Error> {
    let number = i64::deserialize(value)?;
    u8::try_from(number)
        .ok()
        .filter(|percent| *percent <= 100)
        .ok_or_else(|| {
            D::Error::custom(format!(
                "disk_limit_percent must be from 1 to 100, or 0 to turn the check off, not {number}"
            ))
        })
}

fn week() -> u64 {
    7
}

fn quiet() -> f64 {
    5.0
}

fn worth_a_look() -> u64 {
    100
}

fn month() -> i64 {
    30
}

fn long_talk() -> usize {
    1500
}

fn main_branch() -> String {
    "main".into()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub provider: String,
    pub model: String,
    pub effort: Option<String>,
}

impl Model {
    pub fn label(&self) -> String {
        match &self.effort {
            Some(effort) => format!("{}/{} {effort}", self.provider, self.model),
            None => format!("{}/{}", self.provider, self.model),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub models: BTreeMap<String, Model>,
    pub default_workflow: String,
    pub default_complexity: String,
    pub lead_session_tokens: i64,
    pub turn_timeout_minutes: u64,
    pub check_timeout_minutes: u64,
    /// The operator looks at a command that has done almost nothing for so long; 0 turns it off.
    #[serde(default = "quiet")]
    pub stuck_after_minutes: f64,
    /// The operator looks at what a delivered task left beside the project's files once that
    /// takes more space than this.
    #[serde(default = "worth_a_look")]
    pub tidy_above_mb: u64,
    /// The operator summarizes a topic once its messages after the summary hold more words than
    /// this; 0 turns it off.
    #[serde(default = "long_talk")]
    pub summarize_after_words: usize,
    /// The project's coverage command runs after a delivery, at most once in this many days.
    #[serde(default = "week")]
    pub coverage_every_days: u64,
    /// Logs of finished tasks are removed after this many days; 0 keeps them.
    #[serde(default = "month")]
    pub keep_logs_days: i64,
    pub writable: Vec<String>,
    /// Variables that agents and checks get in addition to the owner's environment.
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct Project {
    pub name: String,
    pub dir: PathBuf,
    pub home: Home,
    pub settings: Settings,
}

/// One editable file: where its content comes from and where an edit is stored.
#[derive(Clone, Debug)]
pub struct Editable {
    /// `prompts/review.md`, `workflows/solo.yaml`, `config.yaml`, `memory.md`, `project.yaml`.
    pub name: String,
    pub origin: Origin,
    /// Output schemas are part of what a model receives, but their fields are fixed by the code.
    pub fixed: bool,
    pub prompt_update: PromptUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Default,
    /// For all projects.
    Edited,
    /// For all projects where this one was imported from, and different here.
    Imported,
    Project,
}

/// Whether an override was made from today's built-in prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptUpdate {
    Current,
    Changed,
    Unknown,
    ChangedSinceObserved,
}

impl PromptUpdate {
    pub fn notice(self) -> &'static str {
        match self {
            Self::Current => "",
            Self::Changed => "Built-in prompt changed since this edit",
            Self::Unknown => "Original built-in prompt unknown",
            Self::ChangedSinceObserved => {
                "Built-in prompt changed since tracking began (original unknown)"
            }
        }
    }
}

/// Stored next to the prompt, so each layer keeps its own starting point.
pub fn prompt_base_path(path: &Path) -> PathBuf {
    path.with_extension("md.base")
}

/// The record is optional. An unreadable record is the same as an unknown starting point.
pub fn prompt_base(name: &str, file: Option<&Path>) -> Option<String> {
    if !name.starts_with("prompts/") {
        return None;
    }
    match file {
        Some(file) => std::fs::read_to_string(prompt_base_path(file)).ok(),
        None => default_text(name).ok().map(|text| hash(&text)),
    }
}

/// Today's bundled prompt, even while an edited copy is in use.
pub fn built_in_prompt(name: &str) -> Result<String> {
    if !name.starts_with("prompts/") {
        bail!("There is no built-in prompt named {name}.");
    }
    default_text(name)
}

fn save_prompt_base(path: &Path, base: &str) -> Result<()> {
    let metadata = prompt_base_path(path);
    let temporary = metadata.with_extension(format!("base{}.new", fresh_suffix()));
    let result =
        std::fs::write(&temporary, base).and_then(|()| std::fs::rename(&temporary, metadata));
    let _ = std::fs::remove_file(temporary);
    Ok(result?)
}

/// Older edits have no known original. Remember the first built-in we see beside them,
/// keeping that uncertainty separate from the fingerprint of an actual starting text.
const OBSERVED: &str = "observed:";

/// Recording history is optional, even when the prompt itself is perfectly readable.
fn note_prompt_base(name: &str, file: &Path) {
    if prompt_base(name, Some(file)).is_some() {
        return;
    }
    let Some(current) = prompt_base(name, None) else {
        return;
    };
    let observed = format!("{OBSERVED}{current}");
    // Publish a complete fingerprint without replacing a starting point another process saved.
    let metadata = prompt_base_path(file);
    let temporary = metadata.with_extension(format!("base{}.new", fresh_suffix()));
    if std::fs::write(&temporary, observed).is_ok() {
        let _ = std::fs::hard_link(&temporary, &metadata);
    }
    // A failed write can leave a partially written temporary file too.
    let _ = std::fs::remove_file(temporary);
}

/// The folder of a project with its `Origin::Imported` texts.
pub const IMPORTED: &str = "inherited";

/// A text for all projects, as it counts for one of them.
pub struct Shared {
    pub name: String,
    pub text: Vec<u8>,
    /// The project has a text of its own instead, until that is reset.
    pub overridden: bool,
    pub prompt_base: Option<String>,
}

impl Project {
    /// Where the work happens: the project's own folder.
    pub fn work(&self) -> PathBuf {
        self.settings.root.clone()
    }

    /// Fails when the project's own folder was moved or removed, with what the owner can do.
    pub fn folder(&self) -> Result<()> {
        let root = &self.settings.root;
        if !root.is_dir() {
            bail!(
                "The project's folder {} is not there. Put it back, or correct root in project.yaml",
                root.display()
            );
        }
        Ok(())
    }

    pub fn artifacts(&self) -> PathBuf {
        self.dir.join("artifacts")
    }

    /// The disk limit as project.yaml says now, so that a change counts at the next start.
    /// `None` when the owner turned it off.
    pub fn disk_limit(&self) -> Result<Option<u8>> {
        let settings = self.home.project(&self.name)?.settings;
        Ok(Some(settings.disk_limit_percent).filter(|limit| *limit > 0))
    }

    /// The cleanup command as project.yaml says now, so that one set while the queue runs counts.
    pub fn cleanup(&self) -> Result<Option<String>> {
        Ok(self.home.project(&self.name)?.settings.cleanup)
    }

    /// The coverage command as project.yaml says now, so that a change ends the notice about a
    /// failed measurement.
    pub fn coverage(&self) -> Result<Option<String>> {
        Ok(self.home.project(&self.name)?.settings.checks.coverage)
    }

    /// The text in effect.
    pub fn read(&self, name: &str) -> Result<String> {
        match self.file(name) {
            Some((_, file)) => {
                let text = std::fs::read_to_string(&file)?;
                note_prompt_base(name, &file);
                Ok(text)
            }
            None if name == "memory.md" => Ok(crate::lead::EMPTY_MEMORY.into()),
            None => default_text(name),
        }
    }

    pub fn origin(&self, name: &str) -> Origin {
        self.file(name)
            .map_or(Origin::Default, |(origin, _)| origin)
    }

    /// The file in effect: the project's own, then the one it was imported with, then the
    /// owner's edit for all projects. Without any, the default counts.
    fn file(&self, name: &str) -> Option<(Origin, PathBuf)> {
        [
            (Origin::Project, self.dir.join(name)),
            (Origin::Imported, self.dir.join(IMPORTED).join(name)),
            (Origin::Edited, self.home.0.join(name)),
        ]
        .into_iter()
        .filter(|(origin, _)| *origin != Origin::Edited || !name.starts_with("schemas/"))
        .find(|(_, file)| file.exists())
    }

    /// Where an edit goes: only for this project, or for every project.
    pub fn edit_path(&self, name: &str, only_here: bool) -> PathBuf {
        if only_here || matches!(name, "memory.md" | "project.yaml") {
            self.dir.join(name)
        } else {
            self.home.0.join(name)
        }
    }

    /// The starting point of the text opened in the editor, before the owner changes it.
    pub fn edit_base(&self, name: &str) -> Option<String> {
        let source = self.file(name);
        prompt_base(name, source.as_ref().map(|(_, path)| path.as_path()))
    }

    /// Stores `text` after checking that ktask-mk4 can still use the file.
    pub fn write(&self, name: &str, text: &str, only_here: bool, base: Option<&str>) -> Result<()> {
        self.check(name, text)?;
        let path = self.edit_path(name, only_here);
        std::fs::create_dir_all(path.parent().context("file has no folder")?)?;
        let temporary = path.with_extension("new");
        std::fs::write(&temporary, text)?;
        if name.starts_with("prompts/") {
            let metadata = prompt_base_path(&path);
            match base {
                Some(base) => save_prompt_base(&path, base)?,
                None => remove_if_there(&metadata)?,
            }
        }
        std::fs::rename(temporary, path)?;
        Ok(())
    }

    fn check(&self, name: &str, text: &str) -> Result<()> {
        if name.starts_with("schemas/") {
            bail!(
                "The fields of an answer are fixed by ktask-mk4. Change the prompt that explains them."
            );
        } else if name.starts_with("prompts/") {
            crate::prompt::check(name, text)?;
        } else if name.starts_with("workflows/") {
            crate::workflow::Workflow::parse(text)?;
        } else if name == "config.yaml" {
            parse_config(text)?;
        } else if name == "project.yaml" {
            for template in serde_yaml_ng::from_str::<Settings>(text)?.schedule.keys() {
                self.read(&format!("tasks/{template}.md"))?;
            }
        } else if name.starts_with("tasks/") {
            crate::text::from_document(
                text,
                &mut crate::db::Task {
                    complexity: "M".into(),
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    }

    /// The owner has taken today's built-in prompt into the copy in effect.
    pub fn taken_in(&self, name: &str) -> Result<String> {
        let current = hash(&built_in_prompt(name)?);
        let (origin, path) = self
            .file(name)
            .context("The built-in prompt is already in use.")?;
        save_prompt_base(&path, &current)?;
        Ok(match origin {
            Origin::Edited => "Your edit for all projects is marked up to date.",
            _ => "This project's copy is marked up to date.",
        }
        .into())
    }

    /// Gives up the file in effect. Says which text counts now and whom another reset concerns.
    pub fn reset(&self, name: &str) -> Result<String> {
        if matches!(name, "memory.md" | "project.yaml") {
            bail!("{name} has no default.");
        }
        match self.file(name) {
            Some((_, file)) => {
                std::fs::remove_file(&file)?;
                if name.starts_with("prompts/") {
                    remove_if_there(&prompt_base_path(&file))?;
                }
            }
            // Nothing to give up, but a mistyped name is refused.
            None => drop(default_text(name)?),
        }
        Ok(match self.origin(name) {
            Origin::Imported => format!(
                "{name} is back to the text this project was imported with. Another reset gives that up, for this project only."
            ),
            Origin::Edited => format!(
                "{name} is back to your text for all projects. Another reset removes it for all of them."
            ),
            _ if default_text(name).is_err() => format!("{name} is removed. It has no default."),
            _ => format!("{name} is back to its default."),
        })
    }

    pub fn config(&self) -> Result<Config> {
        let mut config = parse_config(&self.read("config.yaml")?)?;
        config.models.extend(self.settings.models.clone());
        Ok(config)
    }

    pub fn workflow(&self, name: &str) -> Result<crate::workflow::Workflow> {
        crate::workflow::Workflow::parse(&self.read(&format!("workflows/{name}.yaml"))?)
            .with_context(|| format!("The workflow {name} is not usable"))
    }

    /// Every text that steers the work, or would after a reset of the project's own.
    pub fn shared(&self) -> Result<Vec<Shared>> {
        let imported = self.dir.join(IMPORTED);
        let mut names = texts_in(&self.home.0)?;
        names.extend(texts_in(&imported)?);
        names.extend(TEXTS.iter().flat_map(|(folder, _)| default_names(folder)));
        names.push("config.yaml".into());
        names.sort();
        names.dedup();
        let mut found = Vec::new();
        for name in names {
            let file = self.dir.join(&name);
            let overridden = file
                .try_exists()
                .with_context(|| format!("{} cannot be read", file.display()))?;
            let inherited = imported.join(&name);
            let edited = self.home.0.join(&name);
            let (text, source) = match read_if_there(&inherited)? {
                None => (self.home.text(&name)?, edited.exists().then_some(edited)),
                text => (text, Some(inherited)),
            };
            if let Some(text) = text {
                found.push(Shared {
                    prompt_base: prompt_base(&name, source.as_deref()),
                    name,
                    text,
                    overridden,
                });
            }
        }
        Ok(found)
    }

    /// Every file the owner can look at, prompts first.
    pub fn editables(&self) -> Result<Vec<Editable>> {
        let mut names: Vec<String> = vec!["memory.md".into()];
        for (folder, kind) in TEXTS.into_iter().chain([("schemas", "json")]) {
            let mut group = default_names(folder);
            for base in [&self.home.0, &self.dir.join(IMPORTED), &self.dir] {
                names_in(base, folder, kind, &mut group)?;
            }
            group.sort();
            group.dedup();
            names.extend(group);
        }
        names.extend(["config.yaml".into(), "project.yaml".into()]);
        Ok(names
            .into_iter()
            .map(|name| {
                let source = self.file(&name);
                let origin = source
                    .as_ref()
                    .map_or(Origin::Default, |(origin, _)| *origin);
                if let Some((_, path)) = &source {
                    note_prompt_base(&name, path);
                }
                let prompt_update = match (source, prompt_base(&name, None)) {
                    (Some((_, path)), Some(current)) => match prompt_base(&name, Some(&path)) {
                        Some(base) => match base.strip_prefix(OBSERVED) {
                            Some(seen) if seen != current => PromptUpdate::ChangedSinceObserved,
                            Some(_) => PromptUpdate::Unknown,
                            None if base != current => PromptUpdate::Changed,
                            None => PromptUpdate::Current,
                        },
                        None => PromptUpdate::Unknown,
                    },
                    _ => PromptUpdate::Current,
                };
                Editable {
                    origin,
                    fixed: name.starts_with("schemas/"),
                    name,
                    prompt_update,
                }
            })
            .collect())
    }
}

fn parse_config(text: &str) -> Result<Config> {
    let mut config: Config = serde_yaml_ng::from_str(text).context("config.yaml is not valid")?;
    if !config.models.contains_key("operator") {
        // Settings edited before there was an operator go on working.
        let defaults: Config = serde_yaml_ng::from_str(&default_text("config.yaml")?)?;
        let operator = defaults.models["operator"].clone();
        config.models.insert("operator".into(), operator);
    }
    for role in ["lead", "reviewer", "operator", "S", "M", "L", "XL"] {
        let model = config
            .models
            .get(role)
            .with_context(|| format!("config.yaml has no model for {role}"))?;
        crate::agent::Provider::parse(&model.provider)?;
    }
    Ok(config)
}

/// The files whose omitted settings get a value from the program.
pub const SETTINGS: [&str; 2] = ["config.yaml", "project.yaml"];

/// Every value that ktask-mk4 reads from one of `SETTINGS`, also for what the text omits.
pub fn effective(name: &str, text: &str) -> Result<Value> {
    Ok(match name {
        "config.yaml" => serde_yaml_ng::to_value(parse_config(text)?)?,
        _ => serde_yaml_ng::to_value(serde_yaml_ng::from_str::<Settings>(text)?)?,
    })
}

/// The folders of texts that the owner can edit, and what their files end with.
const TEXTS: [(&str, &str); 3] = [("prompts", "md"), ("workflows", "yaml"), ("tasks", "md")];

/// Adds the names of the files in `folder` and the folders below it. Only a folder that is not
/// there counts as empty: whatever cannot be looked at is an error.
fn names_in(base: &Path, folder: &str, kind: &str, names: &mut Vec<String>) -> Result<()> {
    let dir = base.join(folder);
    let unreadable = || format!("{} cannot be read", dir.display());
    let entries = match std::fs::read_dir(&dir) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries.with_context(unreadable)?,
    };
    for entry in entries {
        let name = entry.with_context(unreadable)?.file_name();
        let name = format!("{folder}/{}", name.to_string_lossy());
        let path = base.join(&name);
        let is_folder = match path.metadata() {
            // A link to nothing, or removed meanwhile.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            data => data.with_context(unreadable)?.is_dir(),
        };
        if is_folder {
            names_in(base, &name, kind, names)?;
        } else if path.extension().is_some_and(|end| end == kind) {
            names.push(name);
        }
    }
    Ok(())
}

/// The names of the texts that are files in `base`.
pub fn texts_in(base: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for (folder, kind) in TEXTS {
        names_in(base, folder, kind, &mut names)?;
    }
    if base.join("config.yaml").try_exists()? {
        names.push("config.yaml".into());
    }
    Ok(names)
}

/// The files ktask-mk4 brings along in `folder`.
pub fn default_names(folder: &str) -> Vec<String> {
    DEFAULTS
        .get_dir(folder)
        .into_iter()
        .flat_map(|dir| dir.files())
        .map(|file| file.path().to_string_lossy().into_owned())
        .collect()
}

pub fn default_text(name: &str) -> Result<String> {
    DEFAULTS
        .get_file(name)
        .and_then(|file| file.contents_utf8())
        .map(str::to_owned)
        .with_context(|| format!("There is no file named {name}."))
}

pub fn hash(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// Registers a folder as a project.
pub fn add_project(home: &Home, name: &str, settings: &str) -> Result<Project> {
    serde_yaml_ng::from_str::<Settings>(settings)?;
    home.new_project(name, |dir| {
        Ok(std::fs::write(dir.join("project.yaml"), settings)?)
    })?;
    home.project(name)
}

/// The `suffix` for a document the editor has never been opened on, such as a new task's
/// form: a name of its own, so that the editor starts at the top instead of where it
/// remembers leaving an earlier file of the same name, as Vim does.
pub fn fresh_suffix() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    format!("-{}.md", now.unwrap_or_default().as_nanos())
}

/// The `suffix` for an existing task's document: the same name every time that task is
/// edited and another for each other task, so that the editor returns the owner to their
/// place in that task and not to where they left a different one. It begins with a dot,
/// where the suffix of a settings file (`-<file name>`) and of a new task's form
/// (`fresh_suffix`) begin with a dash, so that no file's name can ever be a task's.
pub fn task_suffix(id: i64) -> String {
    format!(".task-{id}.md")
}

/// Opens the owner's editor on `text` and returns what they saved.
pub fn edit_text(text: &str, suffix: &str, project: &Project) -> Result<String> {
    let name = format!(".edit-{}{suffix}", std::process::id());
    let file = project.dir.join(name);
    std::fs::write(&file, text)?;
    let edited = edit_file(&project.home, &file);
    let edited = edited.and_then(|()| Ok(std::fs::read_to_string(&file)?));
    // After a shutdown it is all that is left of the owner's words.
    if edited.is_ok() || !shutdown::asked(&project.home) {
        std::fs::remove_file(&file).ok();
    }
    edited
}

fn edit_file(home: &Home, file: &Path) -> Result<()> {
    let editor = ["VISUAL", "EDITOR"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
        .or_else(|| {
            ["nano", "vim", "vi"]
                .iter()
                .find(|e| on_path(e))
                .map(|e| e.to_string())
        })
        .context("No editor found. Set EDITOR.")?;
    let mut child = std::process::Command::new("sh")
        .args(["-c", &format!("{editor} \"$1\""), "sh"])
        .arg(file)
        .spawn()?;
    let status = shutdown::wait_for(home, &mut child).with_context(|| {
        format!(
            "The editor was closed. Your text as you last saved it is in {}. What you had not saved is beside it, if your editor keeps such copies",
            file.display()
        )
    })?;
    if !status.success() {
        bail!("{editor} ended with an error, so nothing was changed.");
    }
    Ok(())
}

pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}
