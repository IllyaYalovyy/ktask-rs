//! Everything the owner can edit is a plain file: settings, prompts, workflows, project memory.
//! Defaults are built in. A file exists on disk only once it was edited, so defaults can improve.
use anyhow::{Context, Result, bail};
use include_dir::{Dir, include_dir};
use serde::{Deserialize, Deserializer, de::Error as _};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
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

    /// Every project. One whose settings cannot be read hides none of the others.
    pub fn projects(&self) -> Result<Projects> {
        let mut found = Projects::default();
        for entry in std::fs::read_dir(self.0.join("projects"))? {
            let dir = entry?.path();
            if dir.join("project.yaml").exists() {
                match self.load(dir) {
                    Ok(project) => found.usable.push(project),
                    Err(error) => found.unusable.push(format!("{error:#}")),
                }
            }
        }
        found.usable.sort_by(|a, b| a.name.cmp(&b.name));
        found.unusable.sort();
        Ok(found)
    }

    /// The folder for a project that does not exist yet.
    pub fn new_project(&self, name: &str) -> Result<PathBuf> {
        if name.is_empty() || name.starts_with('.') || name.contains('/') {
            bail!("{name:?} cannot be used as a project name.");
        }
        let dir = self.0.join("projects").join(name);
        if dir.exists() {
            bail!("A project named {name} already exists.");
        }
        Ok(dir)
    }

    pub fn project(&self, name: &str) -> Result<Project> {
        let dir = self.0.join("projects").join(name);
        if !dir.join("project.yaml").exists() {
            bail!("There is no project named {name}. See `ktask-mk4 projects`.");
        }
        self.load(dir)
    }

    fn load(&self, dir: PathBuf) -> Result<Project> {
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

pub fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

#[derive(Clone, Debug, Deserialize)]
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
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String")]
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

impl std::fmt::Display for Every {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Tasks(n) => write!(f, "every {n} tasks"),
            Self::Days(n) => write!(f, "every {n} days"),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Push,
    Local,
}

#[derive(Clone, Debug, Default, Deserialize)]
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

fn main_branch() -> String {
    "main".into()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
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

#[derive(Clone, Debug, Deserialize)]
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Default,
    Edited,
    Project,
}

impl Project {
    /// Where the work happens: the project's own folder.
    pub fn work(&self) -> PathBuf {
        self.settings.root.clone()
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

    /// The text in effect: the project's own file, then the owner's edit, then the default.
    pub fn read(&self, name: &str) -> Result<String> {
        match self.origin(name) {
            Origin::Default if name == "memory.md" => Ok(crate::lead::EMPTY_MEMORY.into()),
            Origin::Project => Ok(std::fs::read_to_string(self.dir.join(name))?),
            Origin::Edited => Ok(std::fs::read_to_string(self.home.0.join(name))?),
            Origin::Default => default_text(name),
        }
    }

    pub fn origin(&self, name: &str) -> Origin {
        if self.dir.join(name).exists() {
            Origin::Project
        } else if self.home.0.join(name).exists() && !name.starts_with("schemas/") {
            Origin::Edited
        } else {
            Origin::Default
        }
    }

    /// Where an edit goes: only for this project, or for every project.
    pub fn edit_path(&self, name: &str, only_here: bool) -> PathBuf {
        if only_here || matches!(name, "memory.md" | "project.yaml") {
            self.dir.join(name)
        } else {
            self.home.0.join(name)
        }
    }

    /// Stores `text` after checking that ktask-mk4 can still use the file.
    pub fn write(&self, name: &str, text: &str, only_here: bool) -> Result<()> {
        self.check(name, text)?;
        let path = self.edit_path(name, only_here);
        std::fs::create_dir_all(path.parent().context("file has no folder")?)?;
        let temporary = path.with_extension("new");
        std::fs::write(&temporary, text)?;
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

    /// Returns to the default text; a project's own text goes first.
    pub fn reset(&self, name: &str) -> Result<bool> {
        if matches!(name, "memory.md" | "project.yaml") {
            bail!("{name} has no default.");
        }
        let path = match self.origin(name) {
            Origin::Project => self.dir.join(name),
            Origin::Edited => self.home.0.join(name),
            Origin::Default => return Ok(false),
        };
        std::fs::remove_file(path)?;
        Ok(true)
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

    /// Every file the owner can look at, prompts first.
    pub fn editables(&self) -> Vec<Editable> {
        let mut names: Vec<String> = vec!["memory.md".into()];
        for folder in ["prompts", "workflows", "tasks", "schemas"] {
            let mut group = default_names(folder);
            for base in [&self.home.0, &self.dir] {
                let entries = std::fs::read_dir(base.join(folder)).into_iter().flatten();
                for entry in entries.flatten() {
                    group.push(format!("{folder}/{}", entry.file_name().to_string_lossy()));
                }
            }
            group.retain(|name| !name.ends_with(".new"));
            group.sort();
            group.dedup();
            names.extend(group);
        }
        names.extend(["config.yaml".into(), "project.yaml".into()]);
        names
            .into_iter()
            .map(|name| Editable {
                origin: self.origin(&name),
                fixed: name.starts_with("schemas/"),
                name,
            })
            .collect()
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
    let dir = home.new_project(name)?;
    serde_yaml_ng::from_str::<Settings>(settings)?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("project.yaml"), settings)?;
    home.project(name)
}

/// Opens the owner's editor on `text` and returns what they saved.
pub fn edit_text(text: &str, suffix: &str, folder: &Path) -> Result<String> {
    let file = folder.join(format!(".edit-{}{suffix}", std::process::id()));
    std::fs::write(&file, text)?;
    let edited = edit_file(&file).and_then(|()| Ok(std::fs::read_to_string(&file)?));
    std::fs::remove_file(&file).ok();
    edited
}

fn edit_file(file: &Path) -> Result<()> {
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
    let status = std::process::Command::new("sh")
        .args(["-c", &format!("{editor} \"$1\""), "sh"])
        .arg(file)
        .status()?;
    if !status.success() {
        bail!("{editor} ended with an error, so nothing was changed.");
    }
    Ok(())
}

pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}
