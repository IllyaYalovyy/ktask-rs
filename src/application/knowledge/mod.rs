//! Project guidance and its sources. Admissions, conflicts and decisions share a
//! transaction, so an interruption never publishes only half a decision.
mod review;
mod sharing;
pub(crate) mod source;
mod transfer;

use super::{Actor, ActorKind, Service, now_ms, require};
use crate::storage::{Error, Result};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use source::{Kind, Observation, Source, Verification};
use std::path::PathBuf;

pub(crate) use review::{Batch, Decision};
pub(crate) use sharing::{Audience, Save, Scope, add_to_prompt, used_ids, used_notice};
pub(crate) use transfer::Bundle;

const DEFAULT_INTERVAL_MS: i64 = 7 * 86_400_000;
const MAX_SEARCH: u32 = 20;
const VISIBLE_SOURCES: usize = 12;

stored_names! {
    #[derive(Deserialize, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum EntryKind { Decision => "decision", Fix => "fix", }
}
stored_names! {
    #[derive(Deserialize, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Status {
        Proposed => "proposed",
        Active => "active",
        Conflicted => "conflicted",
        Archived => "archived",
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Advice {
    pub kind: EntryKind,
    pub topic: String,
    pub title: String,
    pub applicability: String,
    #[serde(default)]
    pub version_scope: String,
    #[serde(default)]
    pub environment_scope: String,
    pub guidance: String,
    pub reusable_because: String,
}

impl Advice {
    const TOPIC_LIMIT: usize = 80;
    const TITLE_LIMIT: usize = 120;
    const APPLICABILITY_LIMIT: usize = 240;
    const SCOPE_LIMIT: usize = 80;
    const GUIDANCE_LIMIT: usize = 900;
    const REUSABLE_LIMIT: usize = 240;

    pub(super) fn validate(&self) -> Result<()> {
        require(
            !self.topic.is_empty()
                && self.topic.len() <= Self::TOPIC_LIMIT
                && self
                    .topic
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
            "Use a stable lowercase topic key (for example sqlite-backup)",
        )?;
        field(&self.title, Self::TITLE_LIMIT, "Title")?;
        field(
            &self.applicability,
            Self::APPLICABILITY_LIMIT,
            "Applicability",
        )?;
        field(&self.guidance, Self::GUIDANCE_LIMIT, "Guidance")?;
        field(
            &self.reusable_because,
            Self::REUSABLE_LIMIT,
            "Reusable value",
        )?;
        for scope in [&self.version_scope, &self.environment_scope] {
            require(
                scope.is_empty()
                    || (scope.len() <= Self::SCOPE_LIMIT
                        && scope.bytes().all(|c| {
                            c.is_ascii_lowercase()
                                || c.is_ascii_digit()
                                || matches!(c, b'.' | b'_' | b'-')
                        })),
                "Use an exact lowercase version or environment label, or omit it for all",
            )?;
        }
        Ok(())
    }

    fn same_scope(&self, other: &Self) -> bool {
        self.applicability == other.applicability && self.same_dimensions(other)
    }

    fn same_dimensions(&self, other: &Self) -> bool {
        self.version_scope == other.version_scope
            && self.environment_scope == other.environment_scope
    }

    fn overlaps(&self, other: &Self) -> bool {
        let dimension = |a: &str, b: &str| a.is_empty() || b.is_empty() || a == b;
        dimension(&self.version_scope, &other.version_scope)
            && dimension(&self.environment_scope, &other.environment_scope)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Provenance {
    original_entry_id: String,
    origin: String,
    project: String,
    author_kind: String,
    author: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Entry {
    id: String,
    advice: Advice,
    provenance: Provenance,
    status: Status,
    created_at_ms: i64,
    reviewed_at_ms: Option<i64>,
    reason: String,
    #[serde(skip)]
    source_withheld: bool,
    #[serde(skip)]
    source_review_pending: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Summary {
    pub(crate) id: String,
    kind: EntryKind,
    topic: String,
    pub(crate) title: String,
    applicability: String,
    version_scope: String,
    environment_scope: String,
    pub(crate) status: Status,
    verification: Verification,
    author: String,
    author_kind: String,
    pub(crate) scope: Scope,
    #[serde(skip_serializing_if = "Option::is_none")]
    audience: Option<sharing::PublishedAudience>,
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Detail {
    #[serde(flatten)]
    entry: Entry,
    verification: Verification,
    sources: Vec<Observation>,
    conflicts: Vec<Conflict>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    history: Vec<History>,
    scope: sharing::Scope,
    #[serde(skip_serializing_if = "Option::is_none")]
    publication: Option<sharing::Publication>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audience: Option<sharing::PublishedAudience>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Conflict {
    id: String,
    status: Status,
    advice: Advice,
    provenance: Provenance,
    sources: Vec<Observation>,
    reason: String,
}

#[derive(Debug, PartialEq, Serialize)]
struct History {
    occurred_at_ms: i64,
    actor_kind: String,
    actor: String,
    action: String,
    reason: String,
    related_id: Option<String>,
    /// SHA-256 of the previous advice serialized as JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_wording_digest: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Schedule {
    interval_ms: i64,
    due_at_ms: Option<i64>,
    last_error: Option<String>,
}

struct Catalog {
    project: i64,
    name: String,
    root: PathBuf,
    origin: String,
    generation: i64,
    review_enabled: bool,
    source_review_only: bool,
}

const ENTRY_COLUMNS: &str = "id,kind,topic,title,applicability,version_scope,environment_scope,
    guidance,reusable_because,origin_id,origin,origin_project,author_kind,author,status,
    created_at_ms,reviewed_at_ms,reason,source_withheld,source_review_pending";

impl Entry {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            advice: Advice {
                kind: row.get(1)?,
                topic: row.get(2)?,
                title: row.get(3)?,
                applicability: row.get(4)?,
                version_scope: row.get(5)?,
                environment_scope: row.get(6)?,
                guidance: row.get(7)?,
                reusable_because: row.get(8)?,
            },
            provenance: Provenance {
                original_entry_id: row.get(9)?,
                origin: row.get(10)?,
                project: row.get(11)?,
                author_kind: row.get(12)?,
                author: row.get(13)?,
            },
            status: row.get(14)?,
            created_at_ms: row.get(15)?,
            reviewed_at_ms: row.get(16)?,
            reason: row.get(17)?,
            source_withheld: row.get(18)?,
            source_review_pending: row.get(19)?,
        })
    }

    fn summary(self, verification: Verification, target: Option<sharing::Target>) -> Summary {
        Summary {
            id: self.id,
            kind: self.advice.kind,
            topic: self.advice.topic,
            title: self.advice.title,
            applicability: self.advice.applicability,
            version_scope: self.advice.version_scope,
            environment_scope: self.advice.environment_scope,
            status: self.status,
            verification,
            author: self.provenance.author,
            author_kind: self.provenance.author_kind,
            scope: Scope::of(target.is_some()),
            audience: target.as_ref().map(sharing::Target::audience),
        }
    }

    fn visible_by_default(&self, verification: Verification) -> bool {
        self.status == Status::Active && verification == Verification::Verified
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn validate_hex(value: &str, lengths: &[usize]) -> Result<()> {
    require(
        lengths.contains(&value.len())
            && value
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "Expected a lowercase hexadecimal ID or fingerprint",
    )
}

pub(crate) fn validate_id(id: &str) -> Result<()> {
    validate_hex(id, &[32])
}

fn field(value: &str, max: usize, label: &str) -> Result<()> {
    require(
        value == value.trim()
            && !value.is_empty()
            && value.chars().count() <= max
            && !value
                .chars()
                .any(|ch| ch.is_control() && ch != '\n' && ch != '\t'),
        &format!(
            "{label} must contain 1–{max} characters without surrounding space or terminal controls"
        ),
    )
}

fn catalog(db: &Connection, project: i64) -> Result<Option<Catalog>> {
    Ok(db
        .query_row(
            "SELECT p.name,p.root_path,c.origin,c.generation,c.interval_ms>0,c.source_review_only
             FROM knowledge_catalogs c
             JOIN projects p ON p.id=c.project_id WHERE c.project_id=?1",
            [project],
            |r| {
                use std::{ffi::OsString, os::unix::ffi::OsStringExt};
                Ok(Catalog {
                    project,
                    name: r.get(0)?,
                    root: PathBuf::from(OsString::from_vec(r.get(1)?)),
                    origin: r.get(2)?,
                    generation: r.get(3)?,
                    review_enabled: r.get(4)?,
                    source_review_only: r.get(5)?,
                })
            },
        )
        .optional()?)
}

// Share one destination catalog lookup, including a missing row, within a read transaction.
struct LocalCatalog {
    project: i64,
    loaded: Option<Option<Catalog>>,
}

impl LocalCatalog {
    fn new(project: i64) -> Self {
        Self {
            project,
            loaded: None,
        }
    }

    fn get(&mut self, db: &Connection) -> Result<Option<&Catalog>> {
        if self.loaded.is_none() {
            self.loaded = Some(catalog(db, self.project)?);
        }
        Ok(self.loaded.as_ref().and_then(Option::as_ref))
    }
}

fn ensure_catalog(db: &Connection, project: i64, now: i64) -> Result<Catalog> {
    db.execute(
        "INSERT INTO knowledge_catalogs(project_id,interval_ms,due_at_ms) VALUES (?1,?2,?3)
         ON CONFLICT(project_id) DO NOTHING",
        params![
            project,
            DEFAULT_INTERVAL_MS,
            now.saturating_add(DEFAULT_INTERVAL_MS)
        ],
    )?;
    catalog(db, project)?.ok_or_else(|| Error::Conflict("Project is no longer registered".into()))
}

fn generation_changed(db: &Connection, project: i64) -> Result<()> {
    db.execute(
        "UPDATE knowledge_catalogs SET generation=generation+1 WHERE project_id=?1",
        [project],
    )?;
    Ok(())
}

fn entry(db: &Connection, project: i64, id: &str) -> Result<Option<Entry>> {
    Ok(db
        .query_row(
            &format!("SELECT {ENTRY_COLUMNS} FROM knowledge_entries WHERE project_id=?1 AND id=?2"),
            params![project, id],
            Entry::read,
        )
        .optional()?)
}

fn required_entry(db: &Connection, project: i64, id: &str) -> Result<Entry> {
    validate_id(id)?;
    entry(db, project, id)?.ok_or_else(|| {
        Error::Conflict(format!(
            "Knowledge entry {id} is unavailable in this project"
        ))
    })
}

struct SourceLink {
    source: Source,
    supports_guidance: bool,
}

impl SourceLink {
    fn observe(&self, db: &Connection, catalog: &Catalog, excerpts: bool) -> Result<Observation> {
        self.source
            .observe(db, catalog, excerpts, self.supports_guidance)
    }
}

fn sources(db: &Connection, project: i64, id: &str) -> Result<Vec<Source>> {
    Ok(select_sources(db, project, id, i64::MAX)?
        .into_iter()
        .map(|link| link.source)
        .collect())
}

fn select_sources(db: &Connection, project: i64, id: &str, limit: i64) -> Result<Vec<SourceLink>> {
    let mut stmt = db.prepare(
        "SELECT origin,origin_project,kind,locator,fingerprint,supports_guidance FROM knowledge_sources
         WHERE project_id=?1 AND entry_id=?2 ORDER BY rowid DESC LIMIT ?3",
    )?;
    Ok(stmt
        .query_map(params![project, id, limit], |r| {
            Ok(SourceLink {
                source: Source {
                    origin: r.get(0)?,
                    origin_project: r.get(1)?,
                    kind: r.get(2)?,
                    locator: r.get(3)?,
                    fingerprint: r.get(4)?,
                },
                supports_guidance: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn observations(
    db: &Connection,
    catalog: &Catalog,
    id: &str,
    excerpts: bool,
) -> Result<Vec<Observation>> {
    select_sources(db, catalog.project, id, i64::MAX)?
        .iter()
        .map(|link| link.observe(db, catalog, excerpts))
        .collect()
}

fn verification(sources: &[Observation], confirmed_only: bool) -> Verification {
    let mut available = sources
        .iter()
        .filter(|s| !confirmed_only || s.supports_guidance);
    if available
        .clone()
        .any(|s| s.verification == Verification::Verified)
    {
        Verification::Verified
    } else if available.any(|s| s.verification == Verification::Changed) {
        Verification::Changed
    } else {
        Verification::Unavailable
    }
}

fn check_sources(
    db: &Connection,
    catalog: &Catalog,
    entry: &Entry,
    confirmed_only: bool,
    checks: Option<&mut SourceChecks>,
) -> Result<(Verification, Vec<Observation>)> {
    let sources = observations(db, catalog, &entry.id, false)?;
    let verified = verification(&sources, confirmed_only);
    if let Some(checks) = checks {
        checks.record(catalog, entry, verified);
    }
    Ok((verified, sources))
}

fn expedite_review(db: &Connection, project: i64, now: i64) -> Result<bool> {
    Ok(db.execute(
        "UPDATE knowledge_catalogs SET due_at_ms=?2
         WHERE project_id=?1 AND interval_ms>0 AND due_at_ms>?2",
        params![project, now],
    )? != 0)
}

// Persist transitions after releasing the read snapshot. The generation guard
// keeps a lookup from requesting review based on a superseded catalog.
#[derive(Default)]
struct SourceChecks(Vec<SourceCheck>);

struct SourceCheck {
    project: i64,
    generation: i64,
    id: String,
    withheld: bool,
}

impl SourceChecks {
    fn record(&mut self, catalog: &Catalog, entry: &Entry, verification: Verification) {
        if entry.status == Status::Active {
            let withheld = !entry.visible_by_default(verification);
            // Skip the write lock when the read snapshot already rules out withholding.
            // source_check_prefilter_matches_persistence checks this against the SQL guard.
            let schedule_allows_recording = !withheld || catalog.review_enabled;
            if withheld != entry.source_withheld && schedule_allows_recording {
                self.0.push(SourceCheck {
                    project: catalog.project,
                    generation: catalog.generation,
                    id: entry.id.clone(),
                    withheld,
                });
            }
        }
    }

    fn persist(self, db: &Connection, report: impl FnOnce(String)) {
        // Lookups have already verified their results. If recording this transition
        // fails, a later lookup can observe and record it again.
        if let Err(error) = self.try_persist(db) {
            report(format!(
                "Could not record knowledge source changes: {error}"
            ));
        }
    }

    fn try_persist(self, db: &Connection) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        let mut urgent = std::collections::BTreeSet::new();
        for check in self.0 {
            let changed = tx.execute(
                "UPDATE knowledge_entries SET source_withheld=?3,source_review_pending=?3
                 WHERE project_id=?1 AND id=?2 AND status='active' AND source_withheld<>?3
                   AND EXISTS (SELECT 1 FROM knowledge_catalogs WHERE project_id=?1
                               AND generation=?4 AND (interval_ms>0 OR NOT ?3))",
                params![check.project, check.id, check.withheld, check.generation],
            )? != 0;
            if changed && check.withheld {
                urgent.insert(check.project);
            }
        }
        let now = now_ms();
        for project in urgent {
            if expedite_review(&tx, project, now)? {
                generation_changed(&tx, project)?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

fn log_source_check_error(message: String) {
    note!("{message}");
}

fn add_source(
    db: &Connection,
    project: i64,
    id: &str,
    source: &Source,
    supports_guidance: bool,
) -> Result<bool> {
    Ok(db.execute(
        "INSERT INTO knowledge_sources(project_id,entry_id,origin,origin_project,kind,locator,fingerprint,supports_guidance)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT DO UPDATE SET supports_guidance=1
         WHERE excluded.supports_guidance=1 AND knowledge_sources.supports_guidance=0",
        params![project,id,source.origin,source.origin_project,source.kind,source.locator,source.fingerprint,supports_guidance],
    )? != 0)
}

fn insert(db: &Connection, project: i64, entry: &Entry, sources: &[Source]) -> Result<()> {
    let a = &entry.advice;
    let p = &entry.provenance;
    db.execute(
        "INSERT INTO knowledge_entries(project_id,id,origin_id,origin,origin_project,author_kind,author,
             kind,topic,title,applicability,version_scope,environment_scope,guidance,reusable_because,
             status,created_at_ms,reason)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
        params![project,entry.id,p.original_entry_id,p.origin,p.project,p.author_kind,p.author,
            a.kind,a.topic,a.title,a.applicability,a.version_scope,a.environment_scope,a.guidance,
            a.reusable_because,entry.status,entry.created_at_ms,entry.reason],
    )?;
    for source in sources {
        add_source(db, project, &entry.id, source, false)?;
    }
    Ok(())
}

struct Audit<'a> {
    db: &'a Connection,
    project: i64,
    actor: &'a Actor,
    now: i64,
}

impl Audit<'_> {
    fn record(&self, id: &str, action: &str, reason: &str, related: Option<&str>) -> Result<()> {
        self.record_with_previous_wording(id, action, reason, related, None)
    }

    fn record_with_previous_wording(
        &self,
        id: &str,
        action: &str,
        reason: &str,
        related: Option<&str>,
        previous_wording_digest: Option<&str>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO knowledge_history(project_id,entry_id,occurred_at_ms,actor_kind,actor,action,
                 reason,related_id,previous_wording_digest)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![self.project,id,self.now,self.actor.kind.as_str(),self.actor.name,action,reason,
                related,previous_wording_digest],
        )?;
        Ok(())
    }

    fn status(&self, id: &str, status: Status, reason: &str, related: Option<&str>) -> Result<()> {
        if self.db.execute(
            "UPDATE knowledge_entries SET status=?3,reason=?4,
                 source_withheld=CASE WHEN status<>?3 THEN 0 ELSE source_withheld END,
                 source_review_pending=CASE WHEN status<>?3 THEN 0 ELSE source_review_pending END
             WHERE project_id=?1 AND id=?2 AND (status<>?3 OR reason<>?4)",
            params![self.project, id, status, reason],
        )? != 0
        {
            self.record(id, status.as_str(), reason, related)?;
            match status {
                Status::Archived => sharing::withdraw(self, id, reason)?,
                Status::Conflicted => sharing::flag(self, id, reason)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn conflict(&self, first: &str, second: &str, reason: &str) -> Result<()> {
        let (first, second) = (first.min(second), first.max(second));
        if self.db.execute(
            "INSERT INTO knowledge_conflicts(project_id,first_id,second_id,reason)
             VALUES (?1,?2,?3,?4) ON CONFLICT DO NOTHING",
            params![self.project, first, second, reason],
        )? != 0
        {
            if self
                .db
                .prepare(
                    "SELECT 1 FROM knowledge_entries
                 WHERE project_id=?1 AND id IN (?2,?3) AND status='active'",
                )?
                .exists(params![self.project, first, second])?
            {
                expedite_review(self.db, self.project, self.now)?;
                self.db.execute(
                    "UPDATE knowledge_catalogs SET source_review_only=0
                     WHERE project_id=?1 AND source_review_only=1",
                    [self.project],
                )?;
            }
            self.status(first, Status::Conflicted, reason, Some(second))?;
            self.status(second, Status::Conflicted, reason, Some(first))?;
        }
        Ok(())
    }

    fn confirm_source(&self, id: &str, source: &Source, reason: &str) -> Result<()> {
        self.db.execute(
            "UPDATE knowledge_entries SET source_withheld=0,source_review_pending=0
             WHERE project_id=?1 AND id=?2 AND source_withheld=1",
            params![self.project, id],
        )?;
        if add_source(self.db, self.project, id, source, true)? {
            self.record(id, "source_confirmed", reason, None)?;
        }
        Ok(())
    }

    fn merge(&self, from: &Entry, into: &Entry, reason: &str) -> Result<()> {
        // Retain each original card and its provenance. Its verified source links are also
        // available from the surviving card, and the history points in both directions.
        for link in select_sources(self.db, self.project, &from.id, i64::MAX)? {
            add_source(
                self.db,
                self.project,
                &into.id,
                &link.source,
                link.supports_guidance,
            )?;
        }
        self.status(&from.id, Status::Archived, reason, Some(&into.id))?;
        self.record(&into.id, "merged", reason, Some(&from.id))?;
        Ok(())
    }
}

fn conflicts(db: &Connection, project: i64, id: &str) -> Result<Vec<(String, String)>> {
    conflict_links(db, project, id, false)
}

fn conflict_links(
    db: &Connection,
    project: i64,
    id: &str,
    include_archived: bool,
) -> Result<Vec<(String, String)>> {
    let mut stmt = db.prepare(
        "SELECT e.id,c.reason FROM knowledge_conflicts c JOIN knowledge_entries e
         ON e.project_id=c.project_id AND e.id=CASE WHEN c.first_id=?2 THEN c.second_id ELSE c.first_id END
         WHERE c.project_id=?1 AND (c.first_id=?2 OR c.second_id=?2) AND (?3 OR e.status<>'archived')
         ORDER BY e.id",
    )?;
    Ok(stmt
        .query_map(params![project, id, include_archived], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn detail(
    db: &Connection,
    catalog: &Catalog,
    entry: Entry,
    all: bool,
    checks: Option<&mut SourceChecks>,
) -> Result<Option<Detail>> {
    if !all && entry.status != Status::Active {
        return Ok(None);
    }
    let (verification, mut sources) =
        check_sources(db, catalog, &entry, entry.status == Status::Active, checks)?;
    if !all && !entry.visible_by_default(verification) {
        return Ok(None);
    }
    if !all {
        sources.sort_by_key(|s| !(s.supports_guidance && s.verification == Verification::Verified));
        sources.truncate(VISIBLE_SOURCES);
    }
    let mut related = Vec::new();
    let mut history = Vec::new();
    if all {
        for (id, reason) in conflict_links(db, catalog.project, &entry.id, true)? {
            let other = required_entry(db, catalog.project, &id)?;
            related.push(Conflict {
                sources: observations(db, catalog, &id, false)?,
                id,
                status: other.status,
                advice: other.advice,
                provenance: other.provenance,
                reason,
            });
        }
        let mut stmt = db.prepare(
            "SELECT occurred_at_ms,actor_kind,actor,action,reason,related_id,previous_wording_digest
             FROM knowledge_history
             WHERE project_id=?1 AND entry_id=?2 ORDER BY seq",
        )?;
        history = stmt
            .query_map(params![catalog.project, entry.id], |r| {
                Ok(History {
                    occurred_at_ms: r.get(0)?,
                    actor_kind: r.get(1)?,
                    actor: r.get(2)?,
                    action: r.get(3)?,
                    reason: r.get(4)?,
                    related_id: r.get(5)?,
                    previous_wording_digest: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
    }
    let target = sharing::active_target(db, catalog.project, &entry)?;
    Ok(Some(Detail {
        scope: Scope::of(target.is_some()),
        audience: target.as_ref().map(sharing::Target::audience),
        publication: if all {
            sharing::publication(db, catalog.project, &entry.id)?
        } else {
            None
        },
        entry,
        verification,
        sources,
        conflicts: related,
        history,
    }))
}

/// Check the stable topic key at admission and collect contradictions. Versions and environments
/// are exact labels. An omitted label covers every value on that dimension.
fn overlaps_for(audit: &Audit<'_>, catalog: &Catalog, candidate: &Entry) -> Result<Option<Entry>> {
    let mut stmt = audit.db.prepare(&format!(
        "SELECT {ENTRY_COLUMNS} FROM knowledge_entries
         WHERE project_id=?1 AND topic=?2 AND id<>?3 AND status<>'archived'
         ORDER BY status='active' DESC,created_at_ms,id"
    ))?;
    let candidates = stmt
        .query_map(
            params![audit.project, candidate.advice.topic, candidate.id],
            Entry::read,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut duplicate = None;
    for other in candidates {
        if !candidate.advice.overlaps(&other.advice) {
            continue;
        }
        // A previously admitted claim must be considered even while its source is
        // unavailable. Otherwise restoring that source could expose two active claims.
        if !matches!(other.status, Status::Active | Status::Conflicted)
            && verification(&observations(audit.db, catalog, &other.id, false)?, false)
                != Verification::Verified
        {
            continue;
        }
        if candidate.advice.guidance != other.advice.guidance {
            audit.conflict(
                &candidate.id,
                &other.id,
                "Overlapping guidance needs an evidence-based resolution",
            )?;
        } else if candidate.advice.kind == other.advice.kind
            && candidate.advice.same_scope(&other.advice)
            && duplicate.is_none()
        {
            duplicate = Some(other);
        }
    }
    Ok(duplicate)
}

fn reconcile_candidate(audit: &Audit<'_>, catalog: &Catalog, candidate: &Entry) -> Result<()> {
    if candidate.status == Status::Archived
        || verification(
            &observations(audit.db, catalog, &candidate.id, false)?,
            false,
        ) != Verification::Verified
    {
        return Ok(());
    }
    let duplicate = overlaps_for(audit, catalog, candidate)?;
    if let Some(duplicate) = duplicate
        && conflicts(audit.db, audit.project, &candidate.id)?.is_empty()
        && conflicts(audit.db, audit.project, &duplicate.id)?.is_empty()
    {
        audit.merge(candidate, &duplicate, "Same guidance and applicability")?;
    }
    Ok(())
}

fn propose(
    audit: &Audit<'_>,
    catalog: &Catalog,
    advice: Advice,
    kind: Kind,
    locator: String,
) -> Result<String> {
    advice.validate()?;
    let source = Source::local(audit.db, catalog, kind, locator)?;
    let id: String = audit
        .db
        .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
    let candidate = Entry {
        provenance: Provenance {
            original_entry_id: id.clone(),
            origin: catalog.origin.clone(),
            project: catalog.name.clone(),
            author_kind: audit.actor.kind.as_str().into(),
            author: audit.actor.name.clone(),
        },
        id,
        advice,
        status: Status::Proposed,
        created_at_ms: audit.now,
        reviewed_at_ms: None,
        source_withheld: false,
        source_review_pending: false,
        reason: "Awaiting project admission".into(),
    };
    candidate.provenance.validate()?;
    source.validate()?;
    insert(audit.db, audit.project, &candidate, &[source])?;
    audit.record(&candidate.id, "proposed", &candidate.reason, None)?;
    reconcile_candidate(audit, catalog, &candidate)?;
    generation_changed(audit.db, audit.project)?;
    Ok(candidate.id)
}

impl Provenance {
    fn validate(&self) -> Result<()> {
        validate_id(&self.original_entry_id)?;
        validate_id(&self.origin)?;
        field(&self.project, 200, "Origin project")?;
        field(&self.author, 200, "Author")?;
        require(
            matches!(self.author_kind.as_str(), "human" | "ai"),
            "Invalid author kind",
        )
    }
}

fn propose_from_discussion(
    db: &Connection,
    project: i64,
    actor: &Actor,
    advice: Advice,
    task: i64,
    message: i64,
) -> Result<String> {
    let now = now_ms();
    let catalog = ensure_catalog(db, project, now)?;
    let locator = format!("{task}/{message}");
    let mut stmt = db.prepare(
        "SELECT entry_id FROM knowledge_sources WHERE project_id=?1 AND origin=?2
         AND kind='discussion' AND locator=?3 ORDER BY rowid",
    )?;
    for candidate in stmt.query_map(params![project, catalog.origin, locator], |r| {
        r.get::<_, String>(0)
    })? {
        let id = candidate?;
        let existing = required_entry(db, project, &id)?;
        if existing.advice == advice
            && existing.provenance.author == actor.name
            && existing.provenance.author_kind == actor.kind.as_str()
        {
            return Ok(id);
        }
    }
    propose(
        &Audit {
            db,
            project,
            actor,
            now,
        },
        &catalog,
        advice,
        Kind::Discussion,
        locator,
    )
}

/// The project's active entries, newest first, one line each: what the planner holds a task
/// against.
pub(super) fn active_lines(db: &Connection, project: i64, limit: usize) -> Result<Vec<String>> {
    Ok(db
        .prepare(
            "SELECT id, title, applicability, guidance FROM knowledge_entries
             WHERE project_id=?1 AND status='active' ORDER BY created_at_ms DESC, id LIMIT ?2",
        )?
        .query_map(params![project, limit as i64], |row| {
            Ok(format!(
                "{} · {} (applies: {}): {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// The title of an active entry of the project.
pub(super) fn active_title(db: &Connection, project: i64, id: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT title FROM knowledge_entries
             WHERE project_id=?1 AND id=?2 AND status='active'",
            params![project, id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Delivered work changed the direction an active entry states: it moves to history.
pub(super) fn supersede(
    db: &Connection,
    project: i64,
    id: &str,
    actor: &Actor,
    reason: &str,
) -> Result<()> {
    if active_title(db, project, id)?.is_none() {
        return Ok(());
    }
    let audit = Audit {
        db,
        project,
        actor,
        now: now_ms(),
    };
    audit.status(id, Status::Archived, reason, None)?;
    generation_changed(db, project)
}

/// The owner said how the project works: ops' wording of it is active at once, with that
/// message as its source. Guidance on the same topic is archived in the same step and named
/// in the history, so [`Service::revert_knowledge`] can restore it. None when this wording
/// is already active.
pub(super) fn adopt(
    db: &Connection,
    project: i64,
    actor: &Actor,
    advice: Advice,
    task: i64,
    message: i64,
) -> Result<Option<String>> {
    advice.validate()?;
    let now = now_ms();
    let catalog = ensure_catalog(db, project, now)?;
    let mut stmt = db.prepare(&format!(
        "SELECT {ENTRY_COLUMNS} FROM knowledge_entries
         WHERE project_id=?1 AND topic=?2 AND status<>'archived' ORDER BY created_at_ms,id"
    ))?;
    let replaced: Vec<Entry> = stmt
        .query_map(params![project, advice.topic], Entry::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|other| advice.overlaps(&other.advice))
        .collect();
    if replaced
        .iter()
        .any(|other| other.status == Status::Active && other.advice.guidance == advice.guidance)
    {
        return Ok(None);
    }
    let source = Source::local(db, &catalog, Kind::Discussion, format!("{task}/{message}"))?;
    let id: String = db.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
    let reason = format!("The owner's message #{message} of task #{task}");
    let entry = Entry {
        provenance: Provenance {
            original_entry_id: id.clone(),
            origin: catalog.origin.clone(),
            project: catalog.name.clone(),
            author_kind: actor.kind.as_str().into(),
            author: actor.name.clone(),
        },
        id: id.clone(),
        advice,
        status: Status::Proposed,
        created_at_ms: now,
        reviewed_at_ms: None,
        source_withheld: false,
        source_review_pending: false,
        reason: reason.clone(),
    };
    entry.provenance.validate()?;
    insert(db, project, &entry, &[])?;
    let audit = Audit {
        db,
        project,
        actor,
        now,
    };
    audit.confirm_source(&id, &source, &reason)?;
    for other in replaced {
        audit.status(&other.id, Status::Archived, &reason, Some(&id))?;
    }
    audit.record(&id, ADOPTED, &reason, None)?;
    audit.status(&id, Status::Active, &reason, None)?;
    generation_changed(db, project)?;
    Ok(Some(id))
}

/// The history action of guidance ops took directly from the owner's words.
const ADOPTED: &str = "adopted";

fn confirm_and_admit(
    audit: &Audit<'_>,
    catalog: &Catalog,
    candidate: &Entry,
    witnesses: Vec<Observation>,
    reason: &str,
) -> Result<()> {
    for witness in witnesses {
        if witness.verification == Verification::Verified {
            audit.confirm_source(&candidate.id, &witness.source, reason)?;
        }
    }
    admit(audit, catalog, candidate, reason)
}

fn admit(audit: &Audit<'_>, catalog: &Catalog, candidate: &Entry, reason: &str) -> Result<()> {
    require(
        candidate.status != Status::Archived,
        "Archived knowledge remains in history",
    )?;
    require(
        verification(
            &observations(audit.db, catalog, &candidate.id, false)?,
            true,
        ) == Verification::Verified,
        "A current project source must be verified before admission",
    )?;
    let duplicate = overlaps_for(audit, catalog, candidate)?;
    if !conflicts(audit.db, audit.project, &candidate.id)?.is_empty() {
        return Ok(());
    }
    if let Some(duplicate) = duplicate
        && duplicate.status == Status::Active
        && candidate.status != Status::Active
    {
        audit.merge(candidate, &duplicate, "Same guidance and applicability")
    } else if candidate.status != Status::Active {
        audit.status(&candidate.id, Status::Active, reason, None)
    } else {
        Ok(())
    }
}

impl Service {
    pub(crate) fn require_knowledge_worker(
        &self,
        task: i64,
        attempt: i64,
        token: &str,
    ) -> Result<()> {
        require_live_worker(self.db.connection(), self.project_id, task, attempt, token)
    }

    pub(crate) fn propose_worker_knowledge(
        &mut self,
        task: i64,
        attempt: i64,
        token: &str,
        advice: Advice,
        locator: &str,
    ) -> Result<String> {
        let Some((source_task, message)) = source::discussion_locator(locator) else {
            return Err(Error::Conflict(
                "Use task/message for discussion evidence".into(),
            ));
        };
        require(
            matches!(self.actor.kind, ActorKind::Ai) && source_task == task,
            "A worker proposal requires a source in this task's discussion",
        )?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live_worker(&tx, self.project_id, task, attempt, token)?;
        let id = propose_from_discussion(&tx, self.project_id, &self.actor, advice, task, message)?;
        tx.commit()?;
        Ok(id)
    }

    pub(crate) fn propose_knowledge(
        &mut self,
        advice: Advice,
        kind: Kind,
        locator: String,
    ) -> Result<String> {
        let (project, now) = (self.project_id, now_ms());
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let catalog = ensure_catalog(&tx, project, now)?;
        let id = propose(
            &Audit {
                db: &tx,
                project,
                actor: &self.actor,
                now,
            },
            &catalog,
            advice,
            kind,
            locator,
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub(crate) fn decide_knowledge(
        &mut self,
        id: &str,
        activate: bool,
        reason: &str,
    ) -> Result<Option<Detail>> {
        field(reason, 400, "Decision reason")?;
        require(
            matches!(self.actor.kind, ActorKind::Human),
            "This decision requires the owner",
        )?;
        let (project, now) = (self.project_id, now_ms());
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let catalog = catalog(&tx, project)?
            .ok_or_else(|| Error::Conflict("Knowledge base is empty".into()))?;
        let candidate = required_entry(&tx, project, id)?;
        let audit = Audit {
            db: &tx,
            project,
            actor: &self.actor,
            now,
        };
        if activate {
            let witnesses = observations(&tx, &catalog, id, false)?;
            confirm_and_admit(&audit, &catalog, &candidate, witnesses, reason)?;
        } else if candidate.status != Status::Archived {
            audit.status(id, Status::Archived, reason, None)?;
        }
        generation_changed(&tx, project)?;
        let result = detail(&tx, &catalog, required_entry(&tx, project, id)?, true, None)?;
        tx.commit()?;
        Ok(result)
    }

    /// Undoes an update ops made from a discussion message: the entry is archived and what
    /// it replaced is active again.
    pub(crate) fn revert_knowledge(&mut self, id: &str, reason: &str) -> Result<Option<Detail>> {
        field(reason, 400, "Decision reason")?;
        require(
            matches!(self.actor.kind, ActorKind::Human),
            "This decision requires the owner",
        )?;
        let (project, now) = (self.project_id, now_ms());
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let catalog = catalog(&tx, project)?
            .ok_or_else(|| Error::Conflict("Knowledge base is empty".into()))?;
        let entry = required_entry(&tx, project, id)?;
        let adopted: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_history
             WHERE project_id=?1 AND entry_id=?2 AND action=?3)",
            params![project, id, ADOPTED],
            |row| row.get(0),
        )?;
        require(
            adopted && entry.status == Status::Active,
            "Only an active update ops made from a discussion can be reverted; archive other entries",
        )?;
        let audit = Audit {
            db: &tx,
            project,
            actor: &self.actor,
            now,
        };
        let replaced: Vec<String> = tx
            .prepare(
                "SELECT entry_id FROM knowledge_history
                 WHERE project_id=?1 AND related_id=?2 AND action='archived' ORDER BY seq",
            )?
            .query_map(params![project, id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        audit.status(id, Status::Archived, reason, None)?;
        for other in replaced {
            audit.status(&other, Status::Active, reason, Some(id))?;
            // Archiving it had withdrawn its publication; that is undone too.
            sharing::restore(&audit, &other, &entry.reason, reason)?;
        }
        generation_changed(&tx, project)?;
        let result = detail(&tx, &catalog, required_entry(&tx, project, id)?, true, None)?;
        tx.commit()?;
        Ok(result)
    }

    pub(crate) fn get_knowledge(&self, id: &str, all: bool) -> Result<Option<Detail>> {
        self.get_knowledge_reporting(id, all, log_source_check_error)
    }

    pub(crate) fn get_knowledge_reporting(
        &self,
        id: &str,
        all: bool,
        report: impl FnOnce(String),
    ) -> Result<Option<Detail>> {
        validate_id(id)?;
        let tx = self.db.connection().unchecked_transaction()?;
        let mut checks = SourceChecks::default();
        let local = match (
            catalog(&tx, self.project_id)?,
            entry(&tx, self.project_id, id)?,
        ) {
            (Some(catalog), Some(entry)) => detail(&tx, &catalog, entry, all, Some(&mut checks))?,
            _ => None,
        };
        let value = if local.is_some() {
            local
        } else {
            sharing::get(&tx, self.project_id, id, &mut checks)?
        };
        tx.commit()?;
        checks.persist(self.db.connection(), report);
        Ok(value)
    }

    pub(crate) fn search_knowledge(
        &self,
        query: &str,
        limit: u32,
        all: bool,
    ) -> Result<Vec<Summary>> {
        require(
            (1..=MAX_SEARCH).contains(&limit),
            "Search limit must be 1–20",
        )?;
        require(query.chars().count() <= 240, "Search query is too long")?;
        let words: Vec<_> = sharing::words(query).take(16).collect();
        search(
            self.db.connection(),
            self.project_id,
            &words,
            limit as usize,
            all,
            true,
        )
    }

    pub(crate) fn project_knowledge_cards(&self) -> Result<(Vec<Summary>, bool)> {
        let limit = MAX_SEARCH as usize;
        let mut cards = search(
            self.db.connection(),
            self.project_id,
            &[],
            limit + 1,
            true,
            false,
        )?;
        let has_more = cards.len() > limit;
        cards.truncate(limit);
        Ok((cards, has_more))
    }
}

fn require_live_worker(
    db: &Connection,
    project: i64,
    task: i64,
    attempt: i64,
    token: &str,
) -> Result<()> {
    let live = db.prepare(
        "SELECT 1 FROM attempts a JOIN current_tasks t ON t.project_id=a.project_id AND t.id=a.task_id
         WHERE a.project_id=?1 AND a.task_id=?2 AND a.id=?3 AND a.execution_token=?4 AND a.state='running'
         AND EXISTS (SELECT 1 FROM attempt_steps s WHERE s.attempt_id=a.id
             AND s.role IN ('execution','remediation') AND s.state='running')",
    )?.exists(params![project,task,attempt,token])?;
    require(live, "Knowledge access requires the current live worker")
}

fn search(
    db: &Connection,
    project: i64,
    words: &[String],
    limit: usize,
    all: bool,
    include_shared: bool,
) -> Result<Vec<Summary>> {
    use std::cmp::Reverse;
    let tx = db.unchecked_transaction()?;
    let mut checks = SourceChecks::default();
    let mut ranked = Vec::new();
    {
        let mut stmt = tx.prepare(&format!(
            "SELECT {ENTRY_COLUMNS} FROM knowledge_entries
             WHERE project_id=?1 AND (?2 OR status='active')"
        ))?;
        for row in stmt.query_map(params![project, all], Entry::read)? {
            let entry = row?;
            let score = relevance(&entry.advice, words);
            if words.is_empty() || score > 0 {
                ranked.push((score, entry, project));
            }
        }
    }
    if include_shared {
        for (origin, id) in sharing::visible_keys(&tx, project, false)? {
            if all && entry(&tx, project, &id)?.is_some() {
                continue;
            }
            let entry = required_entry(&tx, origin, &id)?;
            let score = relevance(&entry.advice, words);
            if words.is_empty() || score > 0 {
                ranked.push((score, entry, origin));
            }
        }
    }
    ranked.sort_unstable_by(|(score_a, a, origin_a), (score_b, b, origin_b)| {
        (
            Reverse(score_a),
            a.status != Status::Conflicted,
            *origin_a != project,
            Reverse(a.created_at_ms),
            &a.id,
        )
            .cmp(&(
                Reverse(score_b),
                b.status != Status::Conflicted,
                *origin_b != project,
                Reverse(b.created_at_ms),
                &b.id,
            ))
    });
    let mut local_catalog = LocalCatalog::new(project);
    let mut matches = Vec::new();
    for (_, entry, origin) in ranked {
        let verified = if origin == project {
            let catalog = local_catalog
                .get(&tx)?
                .ok_or(rusqlite::Error::InvalidQuery)?;
            let (verified, _) = check_sources(
                &tx,
                catalog,
                &entry,
                entry.status == Status::Active,
                Some(&mut checks),
            )?;
            verified
        } else {
            if !sharing::eligible(&tx, &mut local_catalog, origin, &entry, &mut checks)? {
                continue;
            }
            Verification::Verified
        };
        if matches.iter().any(|item: &Summary| item.id == entry.id) {
            continue;
        }
        if all || entry.visible_by_default(verified) {
            let target = sharing::active_target(&tx, origin, &entry)?;
            matches.push(entry.summary(verified, target));
            if matches.len() == limit {
                break;
            }
        }
    }
    tx.commit()?;
    checks.persist(db, log_source_check_error);
    Ok(matches)
}

fn relevance(advice: &Advice, words: &[String]) -> usize {
    if words.is_empty() {
        return 0;
    }
    let title = format!("{} {}", advice.topic, advice.title).to_lowercase();
    let scopes = format!(
        "{} {} {}",
        advice.applicability, advice.version_scope, advice.environment_scope
    )
    .to_lowercase();
    let guidance = advice.guidance.to_lowercase();
    words
        .iter()
        .map(|word| {
            4 * usize::from(title.contains(word))
                + 2 * usize::from(scopes.contains(word))
                + usize::from(guidance.contains(word))
        })
        .sum()
}
