use super::{Catalog, digest};
use crate::{application::require, runner::workspace::git, storage::Result};
use rusqlite::{Connection, OptionalExtension, params};
use rustix::fs::{Mode, OFlags, openat};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    path::{Component, Path},
};

const MAX_SOURCE_BYTES: u64 = 1024 * 1024;
const MAX_EXCERPT_CHARS: usize = 1200;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    File,
    Commit,
    Discussion,
}

impl Kind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Commit => "commit",
            Self::Discussion => "discussion",
        }
    }

    pub(super) fn read(value: &str) -> rusqlite::Result<Self> {
        match value {
            "file" => Ok(Self::File),
            "commit" => Ok(Self::Commit),
            "discussion" => Ok(Self::Discussion),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    pub(super) origin: String,
    pub(super) origin_project: String,
    pub(super) kind: Kind,
    pub(super) locator: String,
    pub(super) fingerprint: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verification {
    Verified,
    Changed,
    #[serde(rename = "needs_verification")]
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(super) struct Observation {
    #[serde(flatten)]
    pub source: Source,
    pub verification: Verification,
    pub supports_guidance: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    #[serde(skip)]
    pub current_fingerprint: Option<String>,
}

impl Source {
    pub(super) fn validate(&self) -> Result<()> {
        super::validate_id(&self.origin)?;
        super::field(&self.origin_project, 200, "Source project")?;
        super::validate_hex(&self.fingerprint, &[64])?;
        validate_locator(self.kind, &self.locator)
    }

    pub(super) fn local(
        db: &Connection,
        catalog: &Catalog,
        kind: Kind,
        locator: String,
    ) -> Result<Self> {
        validate_locator(kind, &locator)?;
        let mut source = Self {
            origin: catalog.origin.clone(),
            origin_project: catalog.name.clone(),
            kind,
            locator,
            fingerprint: String::new(),
        };
        let found = source.observe(db, catalog, false, false)?;
        source.fingerprint = found.current_fingerprint.ok_or_else(|| {
            crate::storage::Error::Conflict("Source is unavailable in this project".into())
        })?;
        Ok(source)
    }

    pub(super) fn observe(
        &self,
        db: &Connection,
        catalog: &Catalog,
        include_excerpt: bool,
        supports_guidance: bool,
    ) -> Result<Observation> {
        let bytes = match self.kind {
            Kind::File => repository_file(&catalog.root, Path::new(&self.locator)).ok(),
            Kind::Commit => commit(&catalog.root, &self.locator),
            Kind::Discussion if self.origin == catalog.origin => {
                let Some((task, message)) = discussion_locator(&self.locator) else {
                    return Err(rusqlite::Error::InvalidQuery.into());
                };
                db.query_row(
                    "SELECT m.body FROM discussion_messages m JOIN tasks t ON t.id=m.task_id
                     WHERE t.project_id=?1 AND m.task_id=?2 AND m.id=?3",
                    params![catalog.project, task, message],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(String::into_bytes)
            }
            Kind::Discussion => None,
        };
        let fingerprint = bytes.as_deref().map(digest);
        let verification = match &fingerprint {
            Some(hash) if hash == &self.fingerprint => Verification::Verified,
            Some(_) => Verification::Changed,
            None => Verification::Unavailable,
        };
        Ok(Observation {
            source: self.clone(),
            verification,
            supports_guidance,
            excerpt: if include_excerpt {
                bytes.map(|data| {
                    String::from_utf8_lossy(&data)
                        .chars()
                        .take(MAX_EXCERPT_CHARS)
                        .collect()
                })
            } else {
                None
            },
            current_fingerprint: fingerprint,
        })
    }
}

pub(super) fn discussion_locator(locator: &str) -> Option<(i64, i64)> {
    let (task, message) = locator.split_once('/')?;
    let task = task.parse().ok()?;
    let message = message.parse().ok()?;
    (task > 0 && message > 0).then_some((task, message))
}

fn validate_locator(kind: Kind, locator: &str) -> Result<()> {
    super::field(locator, 300, "Source locator")?;
    match kind {
        Kind::File => require(
            Path::new(locator)
                .components()
                .all(|component| matches!(component, Component::Normal(name) if name != ".git")),
            "Use a repository-relative source file without parent traversal or Git metadata",
        ),
        Kind::Commit => super::validate_hex(locator, &[40, 64]),
        Kind::Discussion => require(
            discussion_locator(locator).is_some(),
            "Use task/message for discussion evidence",
        ),
    }
}

fn repository_file(root: &Path, relative: &Path) -> std::io::Result<Vec<u8>> {
    let absolute = root.join(relative);
    let mut directory = File::open("/")?;
    let mut components = absolute.components().skip(1).peekable();
    while let Some(Component::Normal(name)) = components.next() {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let Some(_) = components.peek() else {
            let file = File::from(openat(&directory, name, flags, Mode::empty())?);
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
                break;
            }
            let mut bytes = Vec::new();
            file.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 <= MAX_SOURCE_BYTES {
                return Ok(bytes);
            }
            break;
        };
        directory = File::from(openat(
            &directory,
            name,
            flags | OFlags::DIRECTORY,
            Mode::empty(),
        )?);
    }
    Err(std::io::Error::other(
        "Source is not a bounded regular project file",
    ))
}

fn commit(root: &Path, locator: &str) -> Option<Vec<u8>> {
    let top = git(root, &["rev-parse", "--show-toplevel"]).ok()?;
    if Path::new(&top) != root {
        return None;
    }
    let args = ["--no-replace-objects", "cat-file"];
    let kind = git(root, &[args[0], args[1], "-t", locator]).ok()?;
    let size = git(root, &[args[0], args[1], "-s", locator]).ok()?;
    if kind != "commit" || size.parse::<u64>().ok()? > MAX_SOURCE_BYTES {
        return None;
    }
    git(root, &[args[0], args[1], "commit", locator])
        .ok()
        .map(String::into_bytes)
}
