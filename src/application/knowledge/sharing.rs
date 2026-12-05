//! A publication controls access to an originating entry. Only the owner
//! can widen access. Maintenance can reduce it without editing the private card.
use super::*;
use std::collections::BTreeSet;

const MAX_TURN_GUIDANCE: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Scope {
    #[default]
    Project,
    Instance,
}

impl Scope {
    pub(crate) const LABELS: [&str; 2] = ["This project", "All my projects on this instance"];

    pub(crate) fn of(shared: bool) -> Self {
        if shared {
            Self::Instance
        } else {
            Self::Project
        }
    }

    pub(crate) fn label(self) -> &'static str {
        Self::LABELS[usize::from(self == Self::Instance)]
    }
}

stored_names! {
    #[derive(Serialize, clap::ValueEnum)]
    #[serde(rename_all = "snake_case")]
    pub enum Audience {
        Any => "any",
        Execution => "execution",
        Review => "review",
        Validation => "validation",
        Remediation => "remediation",
        Planning => "planning",
    }
}

stored_names! {
    #[derive(Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PublicationStatus {
        Active => "active",
        Conflicted => "conflicted",
        Withdrawn => "withdrawn",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Publication {
    pub(super) status: PublicationStatus,
    #[serde(flatten)]
    pub(super) target: Target,
    reason: String,
    #[serde(skip)]
    exceptions: BTreeSet<i64>,
    excluded_projects: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Target {
    pub(super) role: Audience,
    pub(super) category: String,
    keywords: String,
}

impl Target {
    fn read(row: &Row<'_>, start: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            role: row.get(start)?,
            category: row.get(start + 1)?,
            keywords: row.get(start + 2)?,
        })
    }

    pub(super) fn audience(&self) -> PublishedAudience {
        PublishedAudience {
            role: self.role,
            category: self.category.clone(),
        }
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub(super) struct PublishedAudience {
    role: Audience,
    category: String,
}

impl Publication {
    pub(super) fn under_review(&self) -> bool {
        self.status != PublicationStatus::Withdrawn
    }

    pub(super) fn active(&self) -> bool {
        self.status == PublicationStatus::Active
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Save {
    pub share: bool,
    pub title: Option<String>,
    pub guidance: Option<String>,
    pub applicability: Option<String>,
    pub reusable_because: Option<String>,
    pub role: Option<Audience>,
    pub category: Option<String>,
    pub keywords: Option<String>,
    pub exceptions: Option<Vec<String>>,
    pub reason: String,
}

impl Save {
    fn apply_wording(&self, advice: &mut Advice) {
        for (new, current) in [
            (&self.title, &mut advice.title),
            (&self.guidance, &mut advice.guidance),
            (&self.applicability, &mut advice.applicability),
            (&self.reusable_because, &mut advice.reusable_because),
        ] {
            if let Some(new) = new {
                current.clone_from(new);
            }
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Preview {
    id: String,
    pub(crate) scope: Scope,
    pub(crate) scope_label: &'static str,
    scope_choices: [&'static str; 2],
    pub(crate) advice: Advice,
    provenance: Provenance,
    publication: Option<Publication>,
    #[serde(skip)]
    pub(crate) current_publication_status: Option<PublicationStatus>,
    pub(crate) overlapping_publications: Vec<String>,
    pub(crate) token: String,
}

pub(super) fn publication(db: &Connection, project: i64, id: &str) -> Result<Option<Publication>> {
    let Some(mut publication) = db
        .query_row(
            "SELECT status,role,category,keywords,reason FROM knowledge_publications
         WHERE project_id=?1 AND entry_id=?2",
            params![project, id],
            |r| {
                Ok(Publication {
                    status: r.get(0)?,
                    target: Target::read(r, 1)?,
                    reason: r.get(4)?,
                    exceptions: BTreeSet::new(),
                    excluded_projects: Vec::new(),
                })
            },
        )
        .optional()?
    else {
        return Ok(None);
    };
    let mut stmt = db.prepare(
        "SELECT p.id,p.name FROM knowledge_publication_exceptions x JOIN projects p
         ON p.id=x.project_id WHERE x.entry_id=?1 ORDER BY p.name",
    )?;
    for row in stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))? {
        let (id, name) = row?;
        publication.exceptions.insert(id);
        publication.excluded_projects.push(name);
    }
    Ok(Some(publication))
}

pub(super) fn publication_status(
    db: &Connection,
    project: i64,
    id: &str,
) -> Result<Option<PublicationStatus>> {
    Ok(db
        .prepare_cached(
            "SELECT status FROM knowledge_publications WHERE project_id=?1 AND entry_id=?2",
        )?
        .query_row(params![project, id], |row| row.get(0))
        .optional()?)
}

pub(super) fn active_target(
    db: &Connection,
    project: i64,
    entry: &Entry,
) -> Result<Option<Target>> {
    if entry.status != Status::Active {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT role,category,keywords FROM knowledge_publications
         WHERE project_id=?1 AND entry_id=?2 AND status='active'",
            params![project, entry.id],
            |r| Target::read(r, 0),
        )
        .optional()?)
}

const VISIBLE_PUBLICATIONS: &str = "FROM knowledge_publications s JOIN knowledge_entries e
    ON e.project_id=s.project_id AND e.id=s.entry_id
    WHERE s.status='active' AND e.status='active'
    AND NOT EXISTS (SELECT 1 FROM knowledge_publication_exceptions x
                    WHERE x.entry_id=s.entry_id AND x.project_id=?1)";

pub(super) fn visible_keys(
    db: &Connection,
    project: i64,
    include_local: bool,
) -> Result<Vec<(i64, String)>> {
    let mut stmt = db.prepare(&format!(
        "SELECT s.project_id,s.entry_id {VISIBLE_PUBLICATIONS} AND (?2 OR s.project_id<>?1)"
    ))?;
    Ok(stmt
        .query_map(params![project, include_local], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn eligible(
    db: &Connection,
    project: i64,
    origin: i64,
    entry: &Entry,
    checks: &mut SourceChecks,
) -> Result<bool> {
    let Some(source) = catalog(db, origin)? else {
        return Ok(false);
    };
    let verified = verification(&observations(db, &source, &entry.id, false)?, true);
    checks.record(&source, entry, verified);
    if !entry.visible_by_default(verified) {
        return Ok(false);
    }
    if origin == project {
        return Ok(true);
    }
    let Some(local) = catalog(db, project)? else {
        return Ok(true);
    };
    let mut stmt = db.prepare(&format!(
        "SELECT {ENTRY_COLUMNS} FROM knowledge_entries
         WHERE project_id=?1 AND (topic=?2 OR id=?3) AND status='active'"
    ))?;
    for row in stmt.query_map(params![project, entry.advice.topic, entry.id], Entry::read)? {
        let local_entry = row?;
        if local_entry.id == entry.id || local_entry.advice.overlaps(&entry.advice) {
            let verified = verification(&observations(db, &local, &local_entry.id, false)?, true);
            checks.record(&local, &local_entry, verified);
            if local_entry.visible_by_default(verified) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn get(
    db: &Connection,
    project: i64,
    id: &str,
    checks: &mut SourceChecks,
) -> Result<Option<Detail>> {
    let publication = db
        .query_row(
            &format!(
                "SELECT s.project_id,s.role,s.category,s.keywords {VISIBLE_PUBLICATIONS}
                      AND s.entry_id=?2 AND s.project_id<>?1"
            ),
            params![project, id],
            |r| Ok((r.get(0)?, Target::read(r, 1)?)),
        )
        .optional()?;
    let Some((origin, audience)) = publication else {
        return Ok(None);
    };
    let mut entry = required_entry(db, origin, id)?;
    if !eligible(db, project, origin, &entry, checks)? {
        return Ok(None);
    }
    entry.reason = "Published by the instance owner".into();
    Ok(Some(Detail {
        entry,
        verification: Verification::Verified,
        scope: Scope::Instance,
        sources: Vec::new(),
        conflicts: Vec::new(),
        history: Vec::new(),
        publication: None,
        audience: Some(audience.audience()),
    }))
}

fn proposed_publication(
    db: &Connection,
    current: Option<Publication>,
    change: &Save,
) -> Result<Publication> {
    let mut target = current.unwrap_or(Publication {
        status: PublicationStatus::Active,
        target: Target {
            role: Audience::Any,
            category: String::new(),
            keywords: String::new(),
        },
        reason: String::new(),
        exceptions: BTreeSet::new(),
        excluded_projects: Vec::new(),
    });
    target.status = PublicationStatus::Active;
    target.reason.clone_from(&change.reason);
    if let Some(role) = change.role {
        target.target.role = role;
    }
    if let Some(category) = &change.category {
        if !category.is_empty() {
            field(category, 80, "Category name")?;
        }
        target.target.category.clone_from(category);
    }
    if let Some(keywords) = &change.keywords {
        require(
            keywords.is_empty() || (keywords.chars().count() <= 160 && words(keywords).count() > 0),
            "Match keywords must contain words and fit in 160 characters",
        )?;
        target.target.keywords = words(keywords).collect::<Vec<_>>().join(" ");
    }
    if let Some(names) = &change.exceptions {
        require(names.len() <= 100, "Select at most 100 project exceptions")?;
        target.exceptions.clear();
        target.excluded_projects.clear();
        for name in names {
            let excluded = db
                .query_row("SELECT id FROM projects WHERE name=?1", [name], |r| {
                    r.get(0)
                })
                .optional()?
                .ok_or_else(|| Error::Conflict(format!("Unknown project {name}")))?;
            if target.exceptions.insert(excluded) {
                target.excluded_projects.push(name.clone());
            }
        }
        target.excluded_projects.sort();
    }
    Ok(target)
}

struct Peer {
    project: i64,
    id: String,
    duplicate: bool,
}

fn overlapping(
    db: &Connection,
    project: i64,
    entry: &Entry,
    target: &Publication,
) -> Result<Vec<Peer>> {
    let mut stmt = db.prepare(
        "SELECT s.project_id,s.entry_id FROM knowledge_publications s JOIN knowledge_entries e
         ON e.project_id=s.project_id AND e.id=s.entry_id
         WHERE (s.project_id<>?1 OR s.entry_id<>?2) AND s.status<>'withdrawn'
         AND e.status='active' AND e.topic=?3 ORDER BY s.entry_id",
    )?;
    let mut matches = Vec::new();
    for row in stmt.query_map(params![project, entry.id, entry.advice.topic], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })? {
        let (origin, id) = row?;
        let other = required_entry(db, origin, &id)?;
        let settings = publication(db, origin, &id)?.ok_or(rusqlite::Error::InvalidQuery)?;
        let same_guidance = entry.advice.guidance == other.advice.guidance;
        let duplicate = same_guidance
            && entry.advice.kind == other.advice.kind
            && entry.advice.same_scope(&other.advice);
        if duplicate
            || (!same_guidance
                && entry.advice.overlaps(&other.advice)
                && target.target.overlaps(&settings.target))
        {
            matches.push(Peer {
                project: origin,
                id,
                duplicate,
            });
        }
    }
    Ok(matches)
}

struct PreparedSave {
    preview: Preview,
    candidate: Entry,
    previous_wording_digest: Option<String>,
    peers: Vec<Peer>,
    witnesses: Vec<Observation>,
}

fn prepare(db: &Connection, catalog: &Catalog, id: &str, change: &Save) -> Result<PreparedSave> {
    field(&change.reason, 400, "Decision reason")?;
    require(
        change.share
            || (change.role.is_none()
                && change.category.is_none()
                && change.keywords.is_none()
                && change.exceptions.is_none()),
        "Select instance scope to set publication targeting",
    )?;
    let mut entry = required_entry(db, catalog.project, id)?;
    let original = entry.advice.clone();
    change.apply_wording(&mut entry.advice);
    let edit = original != entry.advice;
    if change.share || edit {
        require(
            entry.status != Status::Archived,
            "Archived knowledge remains in history",
        )?;
    }
    entry.advice.validate()?;
    let witnesses = observations(db, catalog, id, false)?;
    if change.share || edit || entry.status == Status::Proposed {
        require(
            verification(&witnesses, false) == Verification::Verified,
            "A current project source must be verified before saving guidance",
        )?;
    }
    let current = publication(db, catalog.project, id)?;
    let current_publication_status = current.as_ref().map(|publication| publication.status);
    let target = change
        .share
        .then(|| proposed_publication(db, current, change))
        .transpose()?;
    let peers = target
        .as_ref()
        .map(|target| overlapping(db, catalog.project, &entry, target))
        .transpose()?
        .unwrap_or_default();
    if let Some(peer) = peers.iter().find(|peer| peer.duplicate) {
        return Err(Error::Conflict(format!(
            "Equivalent guidance is already shared as {}",
            peer.id
        )));
    }
    let scope = Scope::of(change.share);
    let mut preview = Preview {
        id: id.into(),
        scope,
        scope_label: scope.label(),
        scope_choices: Scope::LABELS,
        advice: entry.advice.clone(),
        provenance: entry.provenance.clone(),
        publication: target,
        current_publication_status,
        overlapping_publications: peers.iter().map(|peer| peer.id.clone()).collect(),
        token: String::new(),
    };
    let witness_hashes: Vec<_> = witnesses.iter().map(|s| &s.current_fingerprint).collect();
    preview.token = digest(
        &serde_json::to_vec(&(
            catalog.generation,
            catalog.project,
            &preview,
            preview
                .publication
                .as_ref()
                .map(|target| &target.exceptions),
            &witness_hashes,
            &change.reason,
        ))
        .map_err(std::io::Error::other)?,
    );
    Ok(PreparedSave {
        preview,
        candidate: entry,
        previous_wording_digest: edit
            .then(|| serde_json::to_vec(&original).map(|bytes| digest(&bytes)))
            .transpose()
            .map_err(std::io::Error::other)?,
        peers,
        witnesses,
    })
}

impl Service {
    pub(crate) fn preview_knowledge_save(&self, id: &str, change: &Save) -> Result<Preview> {
        require(
            matches!(self.actor.kind, ActorKind::Human),
            "Saving knowledge requires the owner",
        )?;
        let tx = self.db.connection().unchecked_transaction()?;
        let catalog = catalog(&tx, self.project_id)?
            .ok_or_else(|| Error::Conflict("Knowledge base is empty".into()))?;
        let prepared = prepare(&tx, &catalog, id, change)?;
        tx.commit()?;
        Ok(prepared.preview)
    }

    pub(crate) fn save_knowledge(
        &mut self,
        id: &str,
        change: &Save,
        token: &str,
    ) -> Result<Option<Detail>> {
        require(
            matches!(self.actor.kind, ActorKind::Human),
            "Saving knowledge requires the owner",
        )?;
        let project = self.project_id;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let catalog = catalog(&tx, project)?
            .ok_or_else(|| Error::Conflict("Knowledge base is empty".into()))?;
        let PreparedSave {
            preview,
            candidate,
            previous_wording_digest,
            peers,
            witnesses,
        } = prepare(&tx, &catalog, id, change)?;
        require(
            preview.token == token,
            "Knowledge changed or preview differs. Preview again before saving",
        )?;
        let audit = Audit {
            db: &tx,
            project,
            actor: &self.actor,
            now: now_ms(),
        };
        if let Some(previous) = &previous_wording_digest {
            let advice = &candidate.advice;
            tx.execute(
                "UPDATE knowledge_entries SET guidance=?3,applicability=?4,title=?5,reusable_because=?6
                 WHERE project_id=?1 AND id=?2",
                params![project,id,advice.guidance,advice.applicability,advice.title,advice.reusable_because],
            )?;
            audit.record_with_previous_wording(
                id,
                "edited",
                &change.reason,
                None,
                Some(previous),
            )?;
        }
        let entry = if change.share
            || previous_wording_digest.is_some()
            || candidate.status == Status::Proposed
        {
            confirm_and_admit(&audit, &catalog, &candidate, witnesses, &change.reason)?;
            required_entry(&tx, project, id)?
        } else {
            candidate
        };
        if let Some(target) = preview.publication {
            require(
                entry.status == Status::Active,
                "Resolve project admission before sharing this entry",
            )?;
            put_publication(&audit, id, target, &peers)?;
        } else {
            withdraw(&audit, id, &change.reason)?;
        }
        generation_changed(&tx, project)?;
        let result = detail(&tx, &catalog, entry, true, None)?;
        tx.commit()?;
        Ok(result)
    }
}

fn put_publication(audit: &Audit<'_>, id: &str, target: Publication, peers: &[Peer]) -> Result<()> {
    audit.db.execute(
        "INSERT INTO knowledge_publications(project_id,entry_id,status,role,category,keywords,reason)
         VALUES (?1,?2,'active',?3,?4,?5,?6)
         ON CONFLICT(entry_id) DO UPDATE SET status='active',role=excluded.role,category=excluded.category,
             keywords=excluded.keywords,reason=excluded.reason WHERE project_id=excluded.project_id",
        params![audit.project,id,target.target.role,target.target.category,target.target.keywords,target.reason],
    )?;
    require(
        publication(audit.db, audit.project, id)?.is_some(),
        "Another project already shares this entry ID",
    )?;
    audit.db.execute(
        "DELETE FROM knowledge_publication_exceptions WHERE entry_id=?1",
        [id],
    )?;
    for project in target.exceptions {
        audit.db.execute(
            "INSERT INTO knowledge_publication_exceptions VALUES (?1,?2)",
            params![id, project],
        )?;
    }
    audit.record(id, "shared", &target.reason, None)?;
    if !peers.is_empty() {
        let reason = "Overlapping shared claims need an owner resolution";
        flag(audit, id, reason)?;
        for peer in peers {
            let other_audit = Audit {
                project: peer.project,
                ..*audit
            };
            flag(&other_audit, &peer.id, reason)?;
            generation_changed(audit.db, peer.project)?;
        }
    }
    Ok(())
}

pub(super) fn flag(audit: &Audit<'_>, id: &str, reason: &str) -> Result<()> {
    set_restriction(
        audit,
        id,
        PublicationStatus::Conflicted,
        "sharing_conflicted",
        reason,
    )
}

pub(super) fn withdraw(audit: &Audit<'_>, id: &str, reason: &str) -> Result<()> {
    set_restriction(
        audit,
        id,
        PublicationStatus::Withdrawn,
        "sharing_withdrawn",
        reason,
    )
}

pub(super) fn narrow(audit: &Audit<'_>, id: &str, reason: &str) -> Result<()> {
    set_restriction(
        audit,
        id,
        PublicationStatus::Withdrawn,
        "sharing_narrowed_to_project",
        reason,
    )
}

fn set_restriction(
    audit: &Audit<'_>,
    id: &str,
    stored: PublicationStatus,
    action: &str,
    reason: &str,
) -> Result<()> {
    if audit.db.execute(
        "UPDATE knowledge_publications SET status=?3,reason=?4
         WHERE project_id=?1 AND entry_id=?2 AND (status='active' OR (?3='withdrawn' AND status='conflicted'))",
        params![audit.project,id,stored,reason],
    )? > 0 {
        audit.record(id, action, reason, None)?;
    }
    Ok(())
}

pub(super) fn words(value: &str) -> impl Iterator<Item = String> {
    value
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

pub(crate) struct TurnGuidance {
    id: String,
    title: String,
    applicability: String,
    version_scope: String,
    environment_scope: String,
    guidance: String,
}

struct TaskContext {
    words: BTreeSet<String>,
    labels: BTreeSet<String>,
}

impl TaskContext {
    fn new(context: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let mut task = Self {
            words: BTreeSet::new(),
            labels: BTreeSet::new(),
        };
        for part in context {
            let text = part.as_ref();
            task.words.extend(words(text));
            task.labels.extend(
                text.split(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '.' | '-' | '_'))
                    .filter(|label| !label.is_empty())
                    .flat_map(|label| {
                        [
                            label.to_lowercase(),
                            label.trim_end_matches('.').to_lowercase(),
                        ]
                    }),
            );
        }
        task
    }
}

impl Service {
    pub(crate) fn shared_guidance(
        &self,
        role: Audience,
        category: &str,
        context: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Vec<TurnGuidance>> {
        let context = TaskContext::new(context);
        let tx = self.db.connection().unchecked_transaction()?;
        let mut checks = SourceChecks::default();
        let mut ranked = Vec::new();
        for (origin, id) in visible_keys(&tx, self.project_id, true)? {
            let entry = required_entry(&tx, origin, &id)?;
            let target =
                active_target(&tx, origin, &entry)?.ok_or(rusqlite::Error::InvalidQuery)?;
            if let Some(score) = target.score(&entry.advice, role, category, &context) {
                ranked.push((score, entry, origin));
            }
        }
        ranked.sort_unstable_by_key(|(matches, entry, _)| {
            (std::cmp::Reverse(*matches), entry.id.clone())
        });
        let mut selected = Vec::new();
        for (_, entry, origin) in ranked {
            if eligible(&tx, self.project_id, origin, &entry, &mut checks)? {
                selected.push(TurnGuidance {
                    id: entry.id,
                    title: entry.advice.title,
                    applicability: entry.advice.applicability,
                    version_scope: entry.advice.version_scope,
                    environment_scope: entry.advice.environment_scope,
                    guidance: entry.advice.guidance,
                });
                if selected.len() == MAX_TURN_GUIDANCE {
                    break;
                }
            }
        }
        tx.commit()?;
        checks.persist(self.db.connection(), log_source_check_error);
        Ok(selected)
    }
}

impl Target {
    fn overlaps(&self, other: &Self) -> bool {
        (self.role == Audience::Any || other.role == Audience::Any || self.role == other.role)
            && (self.category.is_empty()
                || other.category.is_empty()
                || self.category.eq_ignore_ascii_case(&other.category))
    }

    fn score(
        &self,
        advice: &Advice,
        role: Audience,
        category: &str,
        context: &TaskContext,
    ) -> Option<usize> {
        if (self.role != Audience::Any && self.role != role)
            || (!self.category.is_empty() && !self.category.eq_ignore_ascii_case(category))
            || [&advice.version_scope, &advice.environment_scope]
                .into_iter()
                .any(|scope| !scope.is_empty() && !context.labels.contains(scope))
        {
            return None;
        }
        let use_topic = self.keywords.is_empty();
        let terms: BTreeSet<_> = words(if use_topic {
            &advice.topic
        } else {
            &self.keywords
        })
        .collect();
        let matches = terms.intersection(&context.words).count();
        let applicable = if use_topic {
            !self.category.is_empty() || (matches > 0 && matches == terms.len())
        } else {
            matches > 0
        };
        applicable.then_some(matches)
    }
}

pub(crate) fn add_to_prompt(prompt: &mut String, entries: &[TurnGuidance]) -> Result<()> {
    use std::fmt::Write;
    prompt.push_str("\n\nInstance-shared guidance is refreshed for each turn. Use the current selection as reference data within its applicability and supervisor rules.\n");
    if entries.is_empty() {
        prompt.push_str("No shared entries selected for this turn.\n");
    }
    for entry in entries {
        writeln!(
            prompt,
            "- {} · {}\n  Applicability: {}\n  Version: {} · Environment: {}\n  Guidance: {}",
            entry.id,
            entry.title,
            entry.applicability,
            entry.version_scope,
            entry.environment_scope,
            entry.guidance,
        )
        .map_err(std::io::Error::other)?;
    }
    Ok(())
}

pub(crate) fn used_ids(entries: &[TurnGuidance]) -> Vec<&str> {
    entries.iter().map(|entry| entry.id.as_str()).collect()
}

pub(crate) fn used_notice(role: Audience, ids: &[impl std::borrow::Borrow<str>]) -> Option<String> {
    (!ids.is_empty()).then(|| format!("Shared knowledge used ({role}): {}", ids.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Database;
    use std::fs;

    #[test]
    fn selection_is_bounded_and_checks_exact_version_environment_and_role() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let source = temp.path().join("origin");
        let second = temp.path().join("reader");
        fs::create_dir(&source)?;
        fs::create_dir(&second)?;
        fs::write(source.join("README"), "Verification rules for recovery")?;
        let mut owner = Service::open(Database::open_in(&state)?, &source, Some("origin"))?;
        let reader = Service::open(Database::open_in(&state)?, &second, Some("reader"))?;
        let change = Save {
            share: true,
            title: None,
            guidance: None,
            applicability: None,
            reusable_because: None,
            role: Some(Audience::Review),
            category: Some("code".into()),
            keywords: Some("recovery".into()),
            exceptions: None,
            reason: "Review guidance for this version and environment".into(),
        };
        for index in 0..MAX_TURN_GUIDANCE + 2 {
            let id = owner.propose_knowledge(
                Advice {
                    kind: EntryKind::Decision,
                    topic: format!("recovery-{index}"),
                    title: format!("Recovery check {index}"),
                    applicability: "Review recovery code".into(),
                    version_scope: "v2.0".into(),
                    environment_scope: "prod-eu".into(),
                    guidance: format!("Verify recovery step {index}"),
                    reusable_because: "Each restart uses this recovery path".into(),
                },
                Kind::File,
                "README".into(),
            )?;
            let token = owner.preview_knowledge_save(&id, &change)?.token;
            owner.save_knowledge(&id, &change, &token)?;
        }
        let correct = ["Review Recovery in prod-eu for V2.0."];
        let entries = reader.shared_guidance(Audience::Review, "code", correct)?;
        assert_eq!(entries.len(), MAX_TURN_GUIDANCE);
        let distinct = used_ids(&entries).into_iter().collect::<BTreeSet<_>>();
        assert_eq!(distinct.len(), MAX_TURN_GUIDANCE);
        for mismatch in [
            "Review recovery in prod-us with eu notes for v2.0",
            "Review recovery in prod-eu for v2.1 and issue 0",
        ] {
            assert!(
                reader
                    .shared_guidance(Audience::Review, "code", [mismatch])?
                    .is_empty()
            );
        }
        assert!(
            reader
                .shared_guidance(Audience::Execution, "code", correct)?
                .is_empty()
        );
        assert!(
            reader
                .shared_guidance(Audience::Review, "documents", correct)?
                .is_empty()
        );
        Ok(())
    }
}
