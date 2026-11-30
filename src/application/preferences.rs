//! Typed, project-scoped preferences. A stable lock serializes atomic replacements.
use super::*;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlannerApproval {
    #[default]
    Automatic,
    ReviewRequired,
}
impl PlannerApproval {
    /// The name stored in SQLite and shown by the CLI.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::ReviewRequired => "review_required",
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Automatic, Self::ReviewRequired]
            .into_iter()
            .find(|value| value.name() == name)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Preferences {
    pub version: u64,
    pub mouse: bool,
    pub planner_approval: PlannerApproval,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            version: 0,
            mouse: true,
            planner_approval: PlannerApproval::default(),
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedPreferences {
    version: u64,
    mouse: bool,
    planner_approval: PlannerApproval,
    #[serde(rename = "continuation", default)]
    _legacy_continuation: Option<serde::de::IgnoredAny>,
}

/// Where one project's preferences are saved below the instance's `config` directory.
pub(super) fn path(config: &Path, project: i64) -> PathBuf {
    config.join(format!("project-{project}.json"))
}

/// The saved file, or what the project started with from the user defaults.
pub(super) fn read(db: &Connection, project: i64, config: &Path) -> Result<Preferences> {
    match fs::read(path(config, project)) {
        Ok(data) => {
            let saved: SavedPreferences = serde_json::from_slice(&data)
                .map_err(|e| Error::Conflict(format!("Invalid preferences: {e}")))?;
            Ok(Preferences {
                version: saved.version,
                mouse: saved.mouse,
                planner_approval: saved.planner_approval,
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let approval: String = db.query_row(
                "SELECT initial_planner_approval FROM projects WHERE id=?1",
                [project],
                |r| r.get(0),
            )?;
            Ok(Preferences {
                planner_approval: PlannerApproval::parse(&approval).unwrap_or_default(),
                ..Preferences::default()
            })
        }
        Err(e) => Err(e.into()),
    }
}

/// Replaces the saved preferences if they still equal `expected`, advancing the version.
pub(super) fn save(
    db: &Connection,
    project: i64,
    config: &Path,
    expected: &Preferences,
    value: &Preferences,
) -> Result<Preferences> {
    fs::create_dir_all(config)?;
    let path = path(config, project);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    require(
        read(db, project, config)? == *expected,
        "Preferences changed elsewhere; cancel and reopen this form",
    )?;
    let mut saved = value.clone();
    saved.version = expected
        .version
        .checked_add(1)
        .ok_or_else(|| Error::Conflict("Preference version exhausted".into()))?;
    let mut temp = tempfile::NamedTempFile::new_in(config)?;
    temp.write_all(
        &serde_json::to_vec_pretty(&saved).map_err(|e| Error::Conflict(e.to_string()))?,
    )?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|e| Error::Io(e.error))?;
    File::open(config)?.sync_all()?;
    Ok(saved)
}

impl Service {
    pub fn preferences(&self, config: &Path) -> Result<Preferences> {
        read(self.db.connection(), self.project_id, config)
    }
    pub fn save_preferences(
        &self,
        config: &Path,
        expected: &Preferences,
        value: &Preferences,
    ) -> Result<Preferences> {
        save(
            self.db.connection(),
            self.project_id,
            config,
            expected,
            value,
        )
    }
}
