use super::*;
use std::collections::{BTreeMap, BTreeSet};

const REVIEW_LIMIT: usize = 12;
const PRIORITY_LIMIT: usize = REVIEW_LIMIT / 2;
const OLDER_LIMIT: usize = REVIEW_LIMIT / 4;
const PROBE_LIMIT: usize = 2 * REVIEW_LIMIT;
const RETRY_MS: i64 = 60 * 60 * 1000;

#[derive(Clone, Debug, Serialize)]
struct Candidate {
    #[serde(flatten)]
    entry: Entry,
    sources: Vec<Observation>,
    conflicts: Vec<(String, String)>,
    sources_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    publication: Option<sharing::Publication>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Batch {
    #[serde(skip)]
    catalog_generation: i64,
    #[serde(skip)]
    root: PathBuf,
    #[serde(skip)]
    due_at_ms: i64,
    #[serde(skip)]
    probed: Vec<String>,
    candidates: Vec<Candidate>,
}

impl Batch {
    pub(crate) fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    id: String,
    action: Action,
    related_id: Option<String>,
    source_index: Option<usize>,
    reason: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Keep,
    KeepShared,
    Activate,
    Archive,
    Merge,
    Conflict,
    NarrowShared,
    WithdrawShared,
    ConflictShared,
}

impl Service {
    pub(crate) fn knowledge_schedule(&self) -> Result<Schedule> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT interval_ms,CASE WHEN interval_ms>0 THEN due_at_ms END,last_error
             FROM knowledge_catalogs WHERE project_id=?1",
                [self.project_id],
                |r| {
                    Ok(Schedule {
                        interval_ms: r.get(0)?,
                        due_at_ms: r.get(1)?,
                        last_error: r.get(2)?,
                    })
                },
            )
            .optional()?
            .unwrap_or(Schedule {
                interval_ms: DEFAULT_INTERVAL_MS,
                due_at_ms: None,
                last_error: None,
            }))
    }

    pub(crate) fn set_knowledge_schedule(
        &mut self,
        interval_ms: i64,
        now: i64,
    ) -> Result<Schedule> {
        require(
            matches!(self.actor.kind, ActorKind::Human),
            "The schedule belongs to the owner",
        )?;
        require(
            (0..=365 * 86_400_000).contains(&interval_ms),
            "Review interval must be 0–365 days",
        )?;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_catalog(&tx, self.project_id, now)?;
        let changed = tx.execute(
            "UPDATE knowledge_catalogs SET interval_ms=?2,due_at_ms=?3,source_review_only=0,
                 generation=generation+1,last_error=NULL
             WHERE project_id=?1 AND interval_ms<>?2",
            params![
                self.project_id,
                interval_ms,
                now.saturating_add(interval_ms)
            ],
        )?;
        if changed != 0 && interval_ms == 0 {
            tx.execute(
                "UPDATE knowledge_entries SET source_withheld=0,source_review_pending=0
                 WHERE project_id=?1 AND source_withheld=1",
                [self.project_id],
            )?;
        }
        tx.commit()?;
        self.knowledge_schedule()
    }

    pub(crate) fn prepare_knowledge_review(&self, now: i64) -> Result<Option<Batch>> {
        let tx = self.db.connection().unchecked_transaction()?;
        let Some(catalog) = catalog(&tx, self.project_id)? else {
            return Ok(None);
        };
        let Some(due) = self
            .knowledge_schedule()?
            .due_at_ms
            .filter(|due| *due <= now)
        else {
            return Ok(None);
        };
        let (mut candidates, probed) = if catalog.source_review_only {
            source_review_batch(&tx, &catalog)?
        } else {
            let (mut pool, probed) = review_pool(&tx, &catalog)?;
            let chosen = choose(&tx, &catalog, &mut pool)?;
            let candidates = chosen
                .iter()
                .map(|id| pool.remove(id).ok_or(rusqlite::Error::InvalidQuery))
                .collect::<rusqlite::Result<_>>()?;
            (candidates, probed)
        };
        for candidate in &mut candidates {
            // Keep the prompt compact while retaining stable source indices for citations.
            let mut excerpts = 0;
            for status in [Verification::Verified, Verification::Changed] {
                for source in candidate
                    .sources
                    .iter_mut()
                    .filter(|s| s.verification == status)
                {
                    excerpts += 1;
                    if excerpts > 2 {
                        source.excerpt = None;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(Some(Batch {
            catalog_generation: catalog.generation,
            root: catalog.root,
            due_at_ms: due,
            probed,
            candidates,
        }))
    }

    pub(crate) fn finish_knowledge_review(
        &mut self,
        batch: &Batch,
        model: &crate::application::ModelConfig,
        decisions: Vec<Decision>,
        now: i64,
    ) -> Result<bool> {
        let actor = Actor {
            kind: ActorKind::Ai,
            name: format!("planner {}", model.identifier()),
        };
        self.complete_knowledge_review(batch, &actor, &decisions, now)
    }

    pub(crate) fn skip_empty_knowledge_review(&mut self, batch: &Batch, now: i64) -> Result<bool> {
        require(batch.is_empty(), "Only empty reviews can skip planning")?;
        self.complete_knowledge_review(batch, &Actor::default(), &[], now)
    }

    fn complete_knowledge_review(
        &mut self,
        batch: &Batch,
        actor: &Actor,
        decisions: &[Decision],
        now: i64,
    ) -> Result<bool> {
        let project = self.project_id;
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(catalog) = matching_catalog(&tx, project, batch)? else {
            return Ok(false);
        };
        let verified = validate_decisions(&tx, &catalog, batch, decisions)?;
        let audit = Audit {
            db: &tx,
            project,
            actor,
            now,
        };
        apply_decisions(&audit, &catalog, &verified)?;
        for id in &batch.probed {
            tx.execute(
                "UPDATE knowledge_entries SET source_checked_at_ms=?3 WHERE project_id=?1 AND id=?2",
                params![project,id,now],
            )?;
        }
        // Requests made after preparation belong to the next batch.
        for candidate in &batch.candidates {
            tx.execute(
                "UPDATE knowledge_entries SET reviewed_at_ms=?3,
                     source_review_pending=source_review_pending AND NOT ?4
                 WHERE project_id=?1 AND id=?2",
                params![
                    project,
                    candidate.entry.id,
                    now,
                    candidate.entry.source_review_pending
                ],
            )?;
        }
        let pending = tx
            .prepare(
                "SELECT 1 FROM knowledge_entries WHERE project_id=?1 AND source_review_pending=1",
            )?
            .exists([project])?;
        tx.execute(
            "UPDATE knowledge_catalogs SET due_at_ms=CASE WHEN ?3 THEN ?2 ELSE ?2+interval_ms END,
                 source_review_only=?3,last_error=NULL,generation=generation+1
             WHERE project_id=?1",
            params![project, now, pending],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn defer_knowledge_review(
        &self,
        batch: &Batch,
        error: &Error,
        now: i64,
    ) -> Result<()> {
        self.db.connection().execute(
            "UPDATE knowledge_catalogs SET last_error=?4,due_at_ms=?5+min(interval_ms,?6),
               generation=generation+1
             WHERE project_id=?1 AND generation=?2 AND due_at_ms=?3 AND interval_ms>0",
            params![
                self.project_id,
                batch.catalog_generation,
                batch.due_at_ms,
                error.to_string().chars().take(400).collect::<String>(),
                now,
                RETRY_MS
            ],
        )?;
        Ok(())
    }
}

fn matching_catalog(db: &Connection, project: i64, batch: &Batch) -> Result<Option<Catalog>> {
    let Some(catalog) = catalog(db, project)? else {
        return Ok(None);
    };
    let matches = catalog.generation == batch.catalog_generation
        && catalog.root == batch.root
        && db.prepare(
            "SELECT 1 FROM knowledge_catalogs WHERE project_id=?1 AND due_at_ms=?2 AND interval_ms>0",
        )?.exists(params![project,batch.due_at_ms])?;
    Ok(matches.then_some(catalog))
}

fn source_review_batch(
    db: &Connection,
    catalog: &Catalog,
) -> Result<(Vec<Candidate>, Vec<String>)> {
    let mut stmt = db.prepare(
        "SELECT id FROM knowledge_entries WHERE project_id=?1 AND source_review_pending=1
         ORDER BY reviewed_at_ms NULLS FIRST,created_at_ms,id LIMIT ?2",
    )?;
    let ids = stmt
        .query_map(params![catalog.project, REVIEW_LIMIT as i64], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let candidates = ids
        .iter()
        .map(|id| read_candidate(db, catalog, id))
        .collect::<Result<_>>()?;
    Ok((candidates, ids))
}

fn review_pool(
    db: &Connection,
    catalog: &Catalog,
) -> Result<(BTreeMap<String, Candidate>, Vec<String>)> {
    let project = catalog.project;
    let select = |filter: &str, order: &str, limit: usize| -> Result<Vec<String>> {
        Ok(db
            .prepare(&format!(
                "SELECT id FROM knowledge_entries WHERE project_id=?1 AND ({filter})
             ORDER BY {order},created_at_ms,id LIMIT ?2"
            ))?
            .query_map(params![project, limit as i64], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let probed = select(
        "status<>'archived'",
        "source_checked_at_ms NULLS FIRST",
        PROBE_LIMIT,
    )?;
    let oldest = select(
        "status='active'",
        "source_review_pending DESC,source_withheld DESC,reviewed_at_ms NULLS FIRST",
        REVIEW_LIMIT,
    )?;
    let urgent = select(
        "status IN ('proposed','conflicted')",
        "reviewed_at_ms NULLS FIRST",
        REVIEW_LIMIT,
    )?;
    let mut pool = BTreeMap::new();
    for id in probed
        .iter()
        .cloned()
        .chain(oldest)
        .chain(urgent)
        .collect::<BTreeSet<_>>()
    {
        pool.insert(id.clone(), read_candidate(db, catalog, &id)?);
    }
    Ok((pool, probed))
}

fn read_candidate(db: &Connection, catalog: &Catalog, id: &str) -> Result<Candidate> {
    let links = conflicts(db, catalog.project, id)?;
    let (sources, sources_truncated) = review_sources(db, catalog, id, true)?;
    Ok(Candidate {
        entry: required_entry(db, catalog.project, id)?,
        sources,
        conflicts: links.into_iter().take(REVIEW_LIMIT).collect(),
        sources_truncated,
        publication: sharing::publication(db, catalog.project, id)?,
    })
}

fn review_sources(
    db: &Connection,
    catalog: &Catalog,
    id: &str,
    excerpts: bool,
) -> Result<(Vec<Observation>, bool)> {
    let direct = select_sources(db, catalog.project, id, (VISIBLE_SOURCES + 1) as i64)?;
    let truncated = direct.len() > VISIBLE_SOURCES;
    let visible = direct
        .iter()
        .take(VISIBLE_SOURCES)
        .map(|source| source.observe(db, catalog, excerpts))
        .collect::<Result<_>>()?;
    Ok((visible, truncated))
}

fn choose(
    db: &Connection,
    catalog: &Catalog,
    pool: &mut BTreeMap<String, Candidate>,
) -> Result<Vec<String>> {
    let mut order: Vec<_> = pool.values().collect();
    order.sort_by_key(|candidate| {
        (
            candidate.entry.reviewed_at_ms,
            candidate.entry.created_at_ms,
            &candidate.entry.id,
        )
    });
    let id = |candidate: &&Candidate| candidate.entry.id.clone();
    let mut changed: Vec<_> = order
        .iter()
        .filter(|candidate| {
            candidate.entry.status == Status::Active
                && (candidate.entry.source_review_pending
                    || candidate
                        .sources
                        .iter()
                        .any(|source| source_changed(source, &candidate.sources)))
        })
        .collect();
    changed.sort_by_key(|candidate| {
        (
            !candidate.entry.source_review_pending,
            !candidate.entry.source_withheld,
        )
    });
    let mut chosen: Vec<_> = changed
        .into_iter()
        .take(PRIORITY_LIMIT / 2)
        .map(id)
        .collect();
    chosen.extend(
        order
            .iter()
            .filter(|candidate| {
                matches!(
                    candidate.entry.status,
                    Status::Proposed | Status::Conflicted
                )
            })
            .take(PRIORITY_LIMIT / 2)
            .map(id),
    );
    let urgent = chosen.clone();
    let older: Vec<_> = order
        .iter()
        .filter(|candidate| {
            candidate.entry.status == Status::Active && !chosen.contains(&candidate.entry.id)
        })
        .take(OLDER_LIMIT)
        .map(id)
        .collect();
    chosen.extend(older);

    // Give the planner both sides of a conflict without taking the reserved active slots.
    for id in urgent {
        if chosen.len() == REVIEW_LIMIT {
            break;
        }
        if let Some(link) = pool[&id]
            .conflicts
            .iter()
            .find(|(id, _)| !chosen.contains(id))
        {
            chosen.push(link.0.clone());
        }
    }
    for candidate in order {
        if chosen.len() == REVIEW_LIMIT {
            break;
        }
        if !chosen.contains(&candidate.entry.id) {
            chosen.push(candidate.entry.id.clone());
        }
    }
    for id in &chosen {
        if !pool.contains_key(id) {
            pool.insert(id.clone(), read_candidate(db, catalog, id)?);
        }
    }
    Ok(chosen)
}

fn source_changed(source: &Observation, entry_sources: &[Observation]) -> bool {
    source.supports_guidance
        && source.verification != Verification::Verified
        && !entry_sources.iter().any(|current| {
            current.supports_guidance
                && current.verification == Verification::Verified
                && current.source.kind == source.source.kind
                && current.source.locator == source.source.locator
        })
}

struct Verified<'a> {
    decision: &'a Decision,
    subject: &'a Candidate,
    related: Option<&'a Candidate>,
    cited: Option<&'a Observation>,
}

fn validate_decisions<'a>(
    db: &Connection,
    catalog: &Catalog,
    batch: &'a Batch,
    decisions: &'a [Decision],
) -> Result<Vec<Verified<'a>>> {
    require(
        decisions.len() <= batch.candidates.len(),
        "The planner exceeded the review batch",
    )?;
    let by_id: BTreeMap<_, _> = batch
        .candidates
        .iter()
        .map(|c| (c.entry.id.as_str(), c))
        .collect();
    let mut seen = BTreeSet::new();
    let find = |id: &str| {
        by_id
            .get(id)
            .copied()
            .ok_or_else(|| Error::Conflict("Decision names an entry outside this review".into()))
    };
    let mut result = Vec::new();
    for decision in decisions {
        field(&decision.reason, 400, "Review reason")?;
        require(seen.insert(&decision.id), "Use one decision per entry")?;
        let subject = find(&decision.id)?;
        let related = decision.related_id.as_deref().map(find).transpose()?;
        require(
            decision.related_id.as_ref() != Some(&decision.id),
            "A review cannot link an entry to itself",
        )?;
        let cited = citation(decision, subject, related)?;
        result.push(Verified {
            decision,
            subject,
            related,
            cited,
        });
    }
    // Check every source included in the decision input again before any writes.
    for candidate in &batch.candidates {
        require(
            sharing::publication(db, catalog.project, &candidate.entry.id)?
                == candidate.publication,
            "Publication changed during knowledge review",
        )?;
        let (current, _) = review_sources(db, catalog, &candidate.entry.id, false)?;
        require(
            current
                .iter()
                .map(|s| (&s.source, &s.current_fingerprint))
                .eq(candidate
                    .sources
                    .iter()
                    .map(|s| (&s.source, &s.current_fingerprint))),
            "Project sources changed during review",
        )?;
    }
    require(
        result
            .iter()
            .filter(|v| v.decision.action == Action::Merge)
            .all(|v| {
                v.related.is_some_and(|r| {
                    result.iter().all(|d| {
                        d.subject.entry.id != r.entry.id
                            || matches!(
                                d.decision.action,
                                Action::Keep | Action::KeepShared | Action::Activate
                            )
                    })
                })
            }),
        "Merge into a surviving entry",
    )?;
    Ok(result)
}

fn citation<'a>(
    decision: &Decision,
    subject: &'a Candidate,
    related: Option<&'a Candidate>,
) -> Result<Option<&'a Observation>> {
    let owner = if decision.action == Action::Archive {
        related.unwrap_or(subject)
    } else {
        subject
    };
    let cited = decision
        .source_index
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| owner.sources.get(index))
        .filter(|source| source.excerpt.is_some());
    require(
        decision.source_index.is_none() || cited.is_some(),
        "A cited source must be in the review with current evidence",
    )?;
    match decision.action {
        Action::Keep | Action::Activate => require(
            related.is_none() && cited.is_some(),
            "Verification requires its own current source",
        )?,
        Action::KeepShared => require(
            related.is_none()
                && cited.is_some()
                && subject.entry.status == Status::Active
                && subject
                    .publication
                    .as_ref()
                    .is_some_and(sharing::Publication::active),
            "Keeping shared guidance requires current evidence and an active publication",
        )?,
        Action::Merge => {
            require(
                subject.entry.status != Status::Active
                    || related.is_some_and(|r| r.entry.status == Status::Active),
                "An active entry can merge only into another active entry",
            )?;
            require(
                cited.is_some_and(|s| s.verification == Verification::Verified)
                    && related.is_some_and(|r| {
                        verification(&r.sources, false) == Verification::Verified
                            && subject.entry.advice.same_dimensions(&r.entry.advice)
                            && subject.entry.advice.kind == r.entry.advice.kind
                    }),
                "Merging requires verified sources and the same applicability",
            )?;
        }
        Action::Conflict => require(
            related.is_some_and(|r| subject.entry.advice.overlaps(&r.entry.advice)),
            "Conflicts require two entries with overlapping applicability",
        )?,
        Action::Archive => {
            require(cited.is_some(), "Archiving requires current evidence")?;
            if let Some(related) = related {
                require(
                    subject
                        .conflicts
                        .iter()
                        .any(|(id, _)| *id == related.entry.id),
                    "Only a linked conflicting claim can supply evidence for resolution",
                )?;
            }
        }
        Action::NarrowShared | Action::WithdrawShared | Action::ConflictShared => require(
            subject
                .publication
                .as_ref()
                .is_some_and(sharing::Publication::under_review)
                && related.is_none()
                && cited.is_some(),
            "Restricting shared guidance requires a publication and its own current evidence",
        )?,
    }
    Ok(cited)
}

fn apply_decisions(audit: &Audit<'_>, catalog: &Catalog, decisions: &[Verified<'_>]) -> Result<()> {
    // Withdraw the claims first. Admission below examines the final remaining conflicts.
    for item in decisions
        .iter()
        .filter(|item| item.decision.action == Action::Archive)
    {
        audit.status(
            &item.subject.entry.id,
            Status::Archived,
            &review_reason(item),
            item.related.map(|r| r.entry.id.as_str()),
        )?;
    }
    for item in decisions
        .iter()
        .filter(|item| item.decision.action == Action::Conflict)
    {
        let related = &item
            .related
            .expect("review conflict has a related entry")
            .entry;
        if required_entry(audit.db, audit.project, &related.id)?.status != Status::Archived {
            audit.conflict(&item.subject.entry.id, &related.id, &review_reason(item))?;
        }
    }
    for item in decisions {
        let id = &item.subject.entry.id;
        let reason = review_reason(item);
        match item.decision.action {
            Action::NarrowShared => sharing::narrow(audit, id, &reason)?,
            Action::WithdrawShared => sharing::withdraw(audit, id, &reason)?,
            Action::ConflictShared => sharing::flag(audit, id, &reason)?,
            _ => {}
        }
    }
    let mut merged = BTreeMap::new();
    for item in decisions {
        let entry = &item.subject.entry;
        let reason = review_reason(item);
        match item.decision.action {
            Action::Merge => {
                let destination = item.related.expect("review merge has a surviving entry");
                narrow_if_reconfirming(audit, catalog, destination, &reason)?;
                let into = &destination.entry;
                let conflict_ids = conflicts(audit.db, audit.project, &entry.id)?;
                for (other, reason) in conflict_ids {
                    if other != into.id {
                        audit.conflict(&into.id, &other, &reason)?;
                    }
                }
                audit.merge(entry, into, &reason)?;
                let witness = item.cited.expect("a merge cites evidence");
                audit.confirm_source(&into.id, &witness.source, &reason)?;
                merged.insert(&into.id, reason);
            }
            Action::Keep | Action::KeepShared | Action::Activate => {
                if item.decision.action != Action::KeepShared {
                    narrow_if_reconfirming(audit, catalog, item.subject, &reason)?;
                }
                let cited = item.cited.expect("verification cites evidence");
                let mut source = cited.source.clone();
                if cited.verification == Verification::Changed {
                    source.origin = catalog.origin.clone();
                    source.origin_project = catalog.name.clone();
                    source.fingerprint = cited
                        .current_fingerprint
                        .clone()
                        .expect("changed source has a fingerprint");
                }
                audit.confirm_source(&entry.id, &source, &reason)?;
            }
            _ => {}
        }
    }
    for (id, reason) in merged {
        let ever_admitted = audit.db.prepare(
            "SELECT 1 FROM knowledge_history WHERE project_id=?1 AND entry_id=?2 AND action='active'",
        )?.exists(params![audit.project,id])?;
        if ever_admitted {
            let entry = required_entry(audit.db, audit.project, id)?;
            admit(audit, catalog, &entry, &reason)?;
        }
    }
    for item in decisions {
        if matches!(
            item.decision.action,
            Action::Keep | Action::KeepShared | Action::Activate
        ) {
            let entry = required_entry(audit.db, audit.project, &item.subject.entry.id)?;
            if item.decision.action == Action::Activate || entry.status == Status::Active {
                admit(audit, catalog, &entry, &review_reason(item))?;
            }
        }
    }
    Ok(())
}

fn narrow_if_reconfirming(
    audit: &Audit<'_>,
    catalog: &Catalog,
    candidate: &Candidate,
    reason: &str,
) -> Result<()> {
    if candidate
        .publication
        .as_ref()
        .is_some_and(sharing::Publication::active)
        && verification(
            &observations(audit.db, catalog, &candidate.entry.id, false)?,
            true,
        ) != Verification::Verified
    {
        sharing::narrow(audit, &candidate.entry.id, reason)?;
    }
    Ok(())
}

fn review_reason(item: &Verified<'_>) -> String {
    match item.cited {
        Some(citation) => format!(
            "{} · {} {} ({})",
            item.decision.reason,
            citation.source.kind,
            citation.source.locator,
            citation.current_fingerprint.as_deref().unwrap_or_default(),
        ),
        None => item.decision.reason.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{application::ModelConfig, storage::Database};
    use std::{fs, path::Path};

    fn record(
        service: &mut Service,
        topic: &str,
        guidance: &str,
        source: &str,
        version: &str,
    ) -> Result<String> {
        service.propose_knowledge(
            Advice {
                kind: EntryKind::Fix,
                topic: topic.into(),
                title: topic.into(),
                applicability: "Local checkpoint files".into(),
                version_scope: version.into(),
                environment_scope: "linux".into(),
                guidance: guidance.into(),
                reusable_because: "Checkpoint writes can be interrupted in any task".into(),
            },
            Kind::File,
            source.into(),
        )
    }

    fn open(state: &Path, root: &Path) -> Result<Service> {
        Service::open(Database::open_in(state)?, root, Some("knowledge"))
    }

    fn write_review_sources(root: &Path) -> Result<()> {
        for (name, body) in [
            ("safe", "Write checkpoints with atomic rename."),
            ("dup", "Always use an atomic rename for a checkpoint."),
            (
                "obsolete",
                "Use a sidecar journal before moving a checkpoint.",
            ),
            ("conflict-a", "Enable verification before restart."),
            ("conflict-b", "Disable verification before restart."),
            ("variant", "Use config version 2 for recovery."),
            (
                "older",
                "Write out a manifest before publishing an archive.",
            ),
            (
                "proven",
                "The primary docs are authoritative. Set debug off.",
            ),
            ("wrong", "Old debug notes incorrectly say to turn debug on."),
        ] {
            fs::write(root.join(name), body)?;
        }
        Ok(())
    }

    fn review_decision(
        id: &str,
        action: Action,
        related_id: Option<&String>,
        reason: &str,
    ) -> Decision {
        Decision {
            id: id.into(),
            action,
            related_id: related_id.cloned(),
            source_index: Some(1),
            reason: reason.into(),
        }
    }

    fn detail(service: &Service, id: &str) -> Result<Detail> {
        Ok(service
            .get_knowledge(id, true)?
            .expect("fixture entry exists"))
    }

    fn assert_active_guidance(service: &Service, expected: [&str; 4]) -> Result<()> {
        let rows = service.search_knowledge("", 20, false)?;
        let active: BTreeSet<_> = rows.iter().map(|summary| summary.id.as_str()).collect();
        assert_eq!(active, BTreeSet::from(expected));
        Ok(())
    }

    #[test]
    fn active_merge_into_proposal_leaves_guidance_visible_and_can_retry() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        write_review_sources(&root)?;
        let mut service = open(&state, &root)?;
        service.set_knowledge_schedule(1000, 10_000)?;
        let active = record(&mut service, "atomic", "Use atomic rename", "safe", "")?;
        service.decide_knowledge(&active, true, "Safe after interruption")?;
        let proposal = record(&mut service, "checkpoints", "Use atomic rename", "dup", "")?;
        let batch = service.prepare_knowledge_review(11_000)?.unwrap();
        let merge = |from, to| [review_decision(from, Action::Merge, Some(to), "Same rule")];
        let actor = Actor::default();
        let error = service
            .complete_knowledge_review(&batch, &actor, &merge(&active, &proposal), 11_000)
            .unwrap_err();
        assert!(error.to_string().contains("only into another active entry"));
        drop(service);

        let mut service = open(&state, &root)?;
        assert_eq!(service.knowledge_schedule()?.due_at_ms, Some(11_000));
        assert!(service.get_knowledge(&active, false)?.is_some());
        assert_eq!(detail(&service, &proposal)?.entry.status, Status::Proposed);
        assert!(service.complete_knowledge_review(
            &batch,
            &actor,
            &merge(&proposal, &active),
            11_000
        )?);
        assert!(!service.complete_knowledge_review(
            &batch,
            &actor,
            &merge(&proposal, &active),
            11_000
        )?);
        assert_eq!(detail(&service, &proposal)?.entry.status, Status::Archived);
        assert_eq!(
            service
                .get_knowledge(&active, false)?
                .unwrap()
                .sources
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn lookup_during_review_keeps_the_batch_and_schedules_the_withheld_entry() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        write_review_sources(&root)?;
        crate::application::set_test_clock(Some(10_000));
        let mut planner = open(&state, &root)?;
        let withheld = record(
            &mut planner,
            "journal",
            "Use a sidecar journal",
            "obsolete",
            "",
        )?;
        planner.decide_knowledge(&withheld, true, "Verified journal guidance")?;
        planner.set_knowledge_schedule(1000, 10_000)?;
        let model = ModelConfig {
            provider: "codex".into(),
            model: "planning".into(),
            effort: None,
        };
        let first = planner.prepare_knowledge_review(11_000)?.unwrap();
        assert!(planner.finish_knowledge_review(&first, &model, Vec::new(), 11_000)?);

        let proposal = record(&mut planner, "atomic", "Use atomic rename", "safe", "")?;
        for index in 1..REVIEW_LIMIT {
            let topic = format!("checkpoint-{index}");
            let id = record(&mut planner, &topic, "Use atomic rename", "safe", "")?;
            planner.decide_knowledge(&id, true, "Verified checkpoint guidance")?;
        }
        let batch = planner.prepare_knowledge_review(12_000)?.unwrap();
        assert_eq!(batch.candidates.len(), REVIEW_LIMIT);
        assert!(batch.candidates.iter().all(|c| c.entry.id != withheld));

        let reader = open(&state, &root)?;
        fs::write(root.join("obsolete"), "The sidecar journal was removed.")?;
        crate::application::set_test_clock(Some(12_001));
        assert!(reader.get_knowledge(&withheld, false)?.is_none());
        assert_eq!(reader.knowledge_schedule()?.due_at_ms, Some(12_000));

        let activate = review_decision(&proposal, Action::Activate, None, "Current evidence");
        assert!(planner.finish_knowledge_review(&batch, &model, vec![activate], 12_002)?);
        assert_eq!(detail(&reader, &proposal)?.entry.status, Status::Active);
        assert_eq!(
            detail(&reader, &withheld)?.entry.reviewed_at_ms,
            Some(11_000)
        );
        drop(reader);
        drop(planner);

        let mut planner = open(&state, &root)?;
        assert!(!planner.finish_knowledge_review(&batch, &model, Vec::new(), 12_002)?);
        let follow_up = planner.prepare_knowledge_review(12_002)?.unwrap();
        assert_eq!(follow_up.candidates.len(), 1);
        assert_eq!(follow_up.candidates[0].entry.id, withheld);
        assert!(planner.finish_knowledge_review(&follow_up, &model, Vec::new(), 12_002)?);
        assert_eq!(
            detail(&planner, &withheld)?.entry.reviewed_at_ms,
            Some(12_002)
        );
        assert!(planner.get_knowledge(&withheld, false)?.is_none());
        assert_eq!(planner.knowledge_schedule()?.due_at_ms, Some(13_002));
        Ok(())
    }

    #[test]
    fn source_check_prefilter_matches_persistence() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        fs::write(root.join("safe"), "Use atomic rename.")?;
        let mut service = open(&temp.path().join("state"), &root)?;
        let id = record(&mut service, "atomic", "Use atomic rename", "safe", "")?;
        service.decide_knowledge(&id, true, "Safe after interruption")?;

        for (interval, can_withhold) in [(0, false), (DEFAULT_INTERVAL_MS, true)] {
            service.set_knowledge_schedule(interval, now_ms())?;
            let db = service.db.connection();
            let project = service.project_id;
            for (observed, withheld, expected) in [
                (Verification::Changed, true, can_withhold),
                (Verification::Verified, false, true),
            ] {
                db.execute(
                    "UPDATE knowledge_entries SET source_withheld=?3,source_review_pending=?3
                     WHERE project_id=?1 AND id=?2",
                    params![project, id, !withheld],
                )?;
                let snapshot = catalog(db, project)?.unwrap();
                let before = required_entry(db, project, &id)?;
                let mut queued = SourceChecks::default();
                queued.record(&snapshot, &before, observed);

                // Send every transition to SQL independently of the pre-filter.
                SourceChecks(vec![SourceCheck {
                    project,
                    generation: snapshot.generation,
                    id: id.clone(),
                    withheld,
                }])
                .try_persist(db)?;
                let after = required_entry(db, project, &id)?;
                let persisted = after.source_withheld != before.source_withheld;
                assert_eq!(
                    !queued.0.is_empty(),
                    persisted,
                    "interval {interval}, {observed:?}"
                );
                assert_eq!(persisted, expected, "interval {interval}, {observed:?}");
                assert_eq!(after.source_review_pending, after.source_withheld);
            }
        }
        Ok(())
    }

    #[test]
    fn lookup_accelerates_review_once_per_detected_source_loss() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        write_review_sources(&root)?;
        crate::application::set_test_clock(Some(10_000));
        let mut service = open(&state, &root)?;
        let id = record(&mut service, "atomic", "Use atomic rename", "safe", "")?;
        service.decide_knowledge(&id, true, "Safe after interruption")?;
        let periodic = service.knowledge_schedule()?.due_at_ms.unwrap();
        let proof = root.join("safe");
        let original = fs::read(&proof)?;
        fs::write(&proof, "Use atomic rename after syncing the file.")?;
        // A clock moved back during review lets a lookup advance even a prepared batch's due time.
        let stale = service.prepare_knowledge_review(periodic)?.unwrap();
        assert!(service.get_knowledge(&id, false)?.is_none());
        let withheld = required_entry(service.db.connection(), service.project_id, &id)?;
        assert!(withheld.source_withheld && withheld.source_review_pending);
        let due = service.knowledge_schedule()?.due_at_ms.unwrap();
        assert!(due < periodic);
        let current = service.prepare_knowledge_review(due)?.unwrap();
        assert_eq!(current.catalog_generation, stale.catalog_generation + 1);
        assert!(!service.complete_knowledge_review(&stale, &Actor::default(), &[], due)?);
        assert!(service.prepare_knowledge_review(due - 1)?.is_none());
        drop(service);

        let mut service = open(&state, &root)?;
        assert_eq!(service.knowledge_schedule()?.due_at_ms, Some(due));
        let batch = service.prepare_knowledge_review(due)?.unwrap();
        assert_eq!(batch.candidates[0].entry.id, id);
        assert!(service.complete_knowledge_review(&batch, &Actor::default(), &[], due)?);
        assert!(service.search_knowledge("atomic", 20, false)?.is_empty());
        assert_eq!(
            service.knowledge_schedule()?.due_at_ms,
            Some(due + DEFAULT_INTERVAL_MS)
        );

        fs::write(&proof, original)?;
        assert!(service.get_knowledge(&id, false)?.is_some());
        let restored = required_entry(service.db.connection(), service.project_id, &id)?;
        assert!(!restored.source_withheld && !restored.source_review_pending);
        service.set_knowledge_schedule(0, due)?;
        fs::write(&proof, "Use atomic rename after syncing the file.")?;

        let mut writer = Database::open_in(&state)?;
        let lock = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let db = service.db.connection();
        db.busy_timeout(std::time::Duration::ZERO)?;
        assert!(
            service
                .get_knowledge_reporting(&id, false, |error| panic!("{error}"))?
                .is_none()
        );
        lock.rollback()?;
        let disabled = required_entry(db, service.project_id, &id)?;
        assert!(!disabled.source_withheld && !disabled.source_review_pending);
        assert!(service.knowledge_schedule()?.due_at_ms.is_none());
        service.set_knowledge_schedule(DEFAULT_INTERVAL_MS, due)?;
        assert!(service.search_knowledge("atomic", 20, false)?.is_empty());
        assert!(service.knowledge_schedule()?.due_at_ms.unwrap() < due + DEFAULT_INTERVAL_MS);
        Ok(())
    }

    #[test]
    fn search_reads_the_local_catalog_once_for_shared_and_local_matches() -> Result<()> {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let scratch =
            crate::scratch::Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let state = scratch.path().join("state");
        let root = scratch.path().join("origin");
        let second = scratch.path().join("reader");
        fs::create_dir(&root)?;
        fs::create_dir(&second)?;
        for dir in [&root, &second] {
            fs::write(dir.join("README"), "Recovery rules for checkpoint files")?;
        }
        let mut owner = open(&state, &root)?;
        let mut reader = Service::open(Database::open_in(&state)?, &second, Some("reader"))?;
        let shared_high = record(
            &mut owner,
            "checkpoint-recovery",
            "Verify recovery",
            "README",
            "",
        )?;
        let shared_low = record(&mut owner, "recovery", "Record recovery", "README", "")?;
        let publish = Save {
            share: true,
            title: None,
            guidance: None,
            applicability: None,
            reusable_because: None,
            role: None,
            category: None,
            keywords: None,
            exceptions: None,
            reason: "Both rules apply to other projects".into(),
        };
        for id in [&shared_high, &shared_low] {
            let token = owner.preview_knowledge_save(id, &publish)?.token;
            owner.save_knowledge(id, &publish, &token)?;
        }

        assert!(catalog(reader.db.connection(), reader.project_id)?.is_none());
        let reads = Arc::new(AtomicUsize::new(0));
        reader.db.connection_mut().trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some({
                let reads = Arc::clone(&reads);
                let project_filter = format!("WHERE c.project_id={}", reader.project_id);
                move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(statement, _) = event
                        && statement.sql().contains("FROM knowledge_catalogs c")
                        && statement
                            .expanded_sql()
                            .is_some_and(|sql| sql.ends_with(&project_filter))
                    {
                        reads.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }),
        )?;
        let shared = reader.search_knowledge("checkpoint", 20, false)?;
        assert_eq!(
            shared.into_iter().map(|entry| entry.id).collect::<Vec<_>>(),
            [shared_high.clone(), shared_low.clone()]
        );
        assert_eq!(reads.load(Ordering::Relaxed), 1);

        let local_high = record(
            &mut reader,
            "checkpoint-writes",
            "Write atomically",
            "README",
            "",
        )?;
        let local_low = record(
            &mut reader,
            "journal",
            "Journal each checkpoint",
            "README",
            "",
        )?;
        for id in [&local_high, &local_low] {
            reader.decide_knowledge(id, true, "Verified from the project documentation")?;
        }
        reads.store(0, Ordering::Relaxed);
        let mixed = reader.search_knowledge("checkpoint", 20, false)?;
        assert_eq!(
            mixed.into_iter().map(|entry| entry.id).collect::<Vec<_>>(),
            [local_high, shared_high, local_low, shared_low]
        );
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn knowledge_lookups_keep_results_when_source_updates_are_locked() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let root = temp.path().join("project");
        let second = temp.path().join("reader");
        fs::create_dir(&root)?;
        fs::create_dir(&second)?;
        write_review_sources(&root)?;
        let mut owner = open(&state, &root)?;
        let reader = Service::open(Database::open_in(&state)?, &second, Some("reader"))?;
        let changed = record(&mut owner, "atomic", "Use atomic rename", "safe", "")?;
        let verified = record(
            &mut owner,
            "journal",
            "Use a sidecar journal",
            "obsolete",
            "",
        )?;
        let publish = Save {
            share: true,
            title: None,
            guidance: None,
            applicability: None,
            reusable_because: None,
            role: Some(Audience::Execution),
            category: Some("code".into()),
            keywords: None,
            exceptions: None,
            reason: "Both rules apply to other projects".into(),
        };
        for id in [&changed, &verified] {
            let token = owner.preview_knowledge_save(id, &publish)?.token;
            owner.save_knowledge(id, &publish, &token)?;
        }
        let periodic = owner.knowledge_schedule()?.due_at_ms.unwrap();
        let db = owner.db.connection();
        let generation = catalog(db, owner.project_id)?.unwrap().generation;
        fs::write(
            root.join("safe"),
            "Use atomic rename after syncing the file.",
        )?;

        db.busy_timeout(std::time::Duration::ZERO)?;
        reader
            .db
            .connection()
            .busy_timeout(std::time::Duration::ZERO)?;
        let mut writer = Database::open_in(&state)?;
        let lock = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        assert_eq!(
            detail(&owner, &changed)?.verification,
            Verification::Changed
        );
        assert!(owner.get_knowledge(&changed, false)?.is_none());
        let results = owner.search_knowledge("", 20, false)?;
        assert_eq!(
            results.iter().map(|r| &r.id).collect::<Vec<_>>(),
            [&verified]
        );
        let every = owner.search_knowledge("", 20, true)?;
        assert!(every.iter().any(|entry| entry.id == changed));
        let guidance =
            reader.shared_guidance(Audience::Execution, "code", ["atomic journal linux"])?;
        assert_eq!(used_ids(&guidance), [verified.as_str()]);
        assert!(!required_entry(db, owner.project_id, &changed)?.source_withheld);
        assert_eq!(owner.knowledge_schedule()?.due_at_ms, Some(periodic));
        assert_eq!(
            catalog(db, owner.project_id)?.unwrap().generation,
            generation
        );

        lock.rollback()?;
        assert!(owner.get_knowledge(&changed, false)?.is_none());
        assert!(required_entry(db, owner.project_id, &changed)?.source_withheld);
        assert!(owner.knowledge_schedule()?.due_at_ms.unwrap() < periodic);
        assert_eq!(
            catalog(db, owner.project_id)?.unwrap().generation,
            generation + 1
        );
        assert!(owner.get_knowledge(&changed, false)?.is_none());
        assert_eq!(
            catalog(db, owner.project_id)?.unwrap().generation,
            generation + 1
        );
        Ok(())
    }

    #[test]
    fn verified_conflict_persists_an_early_review_with_both_claims() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        write_review_sources(&root)?;
        let mut service = open(&state, &root)?;
        let original = record(&mut service, "atomic", "Use atomic rename", "safe", "")?;
        service.decide_knowledge(&original, true, "Safe after interruption")?;
        let periodic = service.knowledge_schedule()?.due_at_ms.unwrap();
        let proposal = record(
            &mut service,
            "atomic",
            "Always rename checkpoints",
            "dup",
            "",
        )?;
        let due = service.knowledge_schedule()?.due_at_ms.unwrap();
        assert!(due < periodic);
        drop(service);

        let service = open(&state, &root)?;
        assert!(service.get_knowledge(&original, false)?.is_none());
        let batch = service.prepare_knowledge_review(due)?.unwrap();
        let ids: BTreeSet<_> = batch.candidates.iter().map(|c| &c.entry.id).collect();
        assert_eq!(ids, BTreeSet::from([&original, &proposal]));
        Ok(())
    }

    #[test]
    fn interrupted_sharing_review_cannot_override_a_new_owner_decision() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let root = temp.path().join("project");
        let second = temp.path().join("second");
        fs::create_dir(&root)?;
        fs::create_dir(&second)?;
        write_review_sources(&root)?;
        let mut source = open(&state, &root)?;
        let reader = Service::open(Database::open_in(&state)?, &second, Some("second"))?;
        let id = record(&mut source, "atomic", "Use atomic rename", "safe", "")?;
        source.set_knowledge_schedule(1000, 10_000)?;
        let publish = Save {
            share: true,
            title: None,
            guidance: None,
            applicability: None,
            reusable_because: None,
            role: None,
            category: None,
            keywords: None,
            exceptions: None,
            reason: "Checkpoint guidance also applies to the instance".into(),
        };
        let token = source.preview_knowledge_save(&id, &publish)?.token;
        source.save_knowledge(&id, &publish, &token)?;
        assert!(reader.get_knowledge(&id, false)?.is_some());
        let before = source.get_knowledge(&id, true)?.unwrap().entry.advice;
        let previous_digest = digest(&serde_json::to_vec(&before).map_err(std::io::Error::other)?);
        let abandoned = source
            .prepare_knowledge_review(11_000)?
            .expect("review due");
        drop(source);

        let mut source = open(&state, &root)?;
        let edit = Save {
            guidance: Some("Rename a completed checkpoint atomically".into()),
            ..publish.clone()
        };
        let token = source.preview_knowledge_save(&id, &edit)?.token;
        source.save_knowledge(&id, &edit, &token)?;
        drop(source);
        let mut source = open(&state, &root)?;
        assert!(source.save_knowledge(&id, &edit, &token).is_err());
        let local = source.get_knowledge(&id, true)?.unwrap();
        let edits: Vec<_> = local
            .history
            .iter()
            .filter(|row| row.action == "edited")
            .collect();
        assert_eq!(edits.len(), 1);
        assert_eq!(
            edits[0].previous_wording_digest.as_deref(),
            Some(previous_digest.as_str())
        );
        assert_eq!(edits[0].reason, edit.reason);
        assert!(reader.get_knowledge(&id, true)?.unwrap().history.is_empty());
        let model = ModelConfig {
            provider: "codex".into(),
            model: "planning".into(),
            effort: None,
        };
        let decision =
            || review_decision(&id, Action::ConflictShared, None, "The scope is unresolved");
        assert!(!source.finish_knowledge_review(&abandoned, &model, vec![decision()], 11_000)?);
        assert_eq!(
            reader
                .get_knowledge(&id, false)?
                .unwrap()
                .entry
                .advice
                .guidance,
            "Rename a completed checkpoint atomically"
        );

        let fresh = source
            .prepare_knowledge_review(11_000)?
            .expect("fresh review due");
        assert!(source.finish_knowledge_review(&fresh, &model, vec![decision()], 11_000)?);
        assert!(reader.get_knowledge(&id, true)?.is_none());
        assert!(source.get_knowledge(&id, false)?.is_some());
        assert!(!source.finish_knowledge_review(&fresh, &model, vec![decision()], 11_000)?);
        Ok(())
    }

    #[test]
    fn controlled_clock_reopens_due_review_and_applies_each_evidence_decision_once() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        write_review_sources(&root)?;
        let mut service = open(&state, &root)?;
        service.set_knowledge_schedule(1000, 10_000)?;
        let main = record(&mut service, "atomic", "Use atomic rename", "safe", "")?;
        service.decide_knowledge(&main, true, "Source supports the checkpoint rule")?;
        let duplicate = record(
            &mut service,
            "atomic",
            "Rename checkpoints atomically",
            "dup",
            "",
        )?;
        let obsolete = record(
            &mut service,
            "sidecar",
            "Use a sidecar journal",
            "obsolete",
            "",
        )?;
        service.decide_knowledge(&obsolete, true, "Previous journal design")?;
        let a = record(
            &mut service,
            "verify",
            "Enable verification",
            "conflict-a",
            "1",
        )?;
        service.decide_knowledge(&a, true, "First source")?;
        let b = record(
            &mut service,
            "verify",
            "Disable verification",
            "conflict-b",
            "1",
        )?;
        let variant = record(
            &mut service,
            "verify",
            "Use config version 2",
            "variant",
            "2",
        )?;
        service.decide_knowledge(&variant, true, "Applies to v2 only")?;
        let old = record(
            &mut service,
            "manifest",
            "Write an archive manifest",
            "older",
            "",
        )?;
        service.decide_knowledge(&old, true, "Applies to every archive")?;
        let winner = record(&mut service, "debug", "Disable debug", "proven", "")?;
        let loser = record(&mut service, "debug", "Enable debug", "wrong", "")?;
        service.db.connection().execute(
            "UPDATE knowledge_entries SET reviewed_at_ms=42,source_checked_at_ms=42 WHERE id=?1",
            [&old],
        )?;
        fs::write(
            root.join("obsolete"),
            "The checkpoint sidecar has been removed.",
        )?;
        assert!(
            service.get_knowledge(&obsolete, false)?.is_none(),
            "changed evidence is immediately suppressed"
        );
        assert!(service.prepare_knowledge_review(10_999)?.is_none());
        let abandoned = service.prepare_knowledge_review(11_000)?.unwrap();
        drop(service);

        let mut service = open(&state, &root)?;
        assert_eq!(service.knowledge_schedule()?.due_at_ms, Some(11_000));
        let batch = service.prepare_knowledge_review(11_000)?.unwrap();
        let actions = || {
            vec![
                review_decision(
                    &duplicate,
                    Action::Merge,
                    Some(&main),
                    "Both current sources prescribe an atomic rename",
                ),
                review_decision(
                    &obsolete,
                    Action::Archive,
                    None,
                    "Current source confirms the sidecar was removed",
                ),
                review_decision(
                    &a,
                    Action::Conflict,
                    Some(&b),
                    "The two v1 verification sources give equally applicable opposing rules",
                ),
                review_decision(
                    &old,
                    Action::Keep,
                    None,
                    "The archive still needs its manifest",
                ),
                review_decision(
                    &loser,
                    Action::Archive,
                    Some(&winner),
                    "The primary current documentation contradicts the old notes",
                ),
                review_decision(
                    &winner,
                    Action::Activate,
                    None,
                    "Authoritative local instructions keep debug off",
                ),
            ]
        };
        let model = ModelConfig {
            provider: "codex".into(),
            model: "planning".into(),
            effort: None,
        };

        // A provider response from before a source update cannot publish any decisions.
        fs::write(
            root.join("older"),
            "The archive must still contain its original manifest.",
        )?;
        assert!(
            service
                .finish_knowledge_review(&abandoned, &model, actions(), 11_000)
                .is_err()
        );
        assert_eq!(service.knowledge_schedule()?.due_at_ms, Some(11_000));
        assert_eq!(
            service
                .get_knowledge(&duplicate, true)?
                .unwrap()
                .entry
                .status,
            Status::Conflicted
        );
        fs::write(
            root.join("older"),
            "Write out a manifest before publishing an archive.",
        )?;

        assert!(service.finish_knowledge_review(&batch, &model, actions(), 11_000)?);
        assert_active_guidance(&service, [&main, &variant, &old, &winner])?;
        let saved = detail(&service, &main)?;
        assert_eq!(saved.sources.len(), 2);
        assert!(
            saved
                .history
                .iter()
                .any(|h| h.related_id.as_deref() == Some(&duplicate) && h.action == "merged")
        );
        let archived = detail(&service, &obsolete)?;
        assert_eq!(archived.entry.status, Status::Archived);
        assert!(archived.entry.reason.contains("sidecar was removed"));
        let conflict = detail(&service, &a)?;
        assert_eq!(conflict.entry.status, Status::Conflicted);
        assert_eq!(conflict.conflicts[0].id, b);
        assert_eq!(conflict.conflicts[0].advice.version_scope, "1");
        assert_eq!(
            conflict.conflicts[0].sources[0].source.locator,
            "conflict-b"
        );
        assert_eq!(detail(&service, &old)?.entry.reviewed_at_ms, Some(11_000));
        assert_eq!(detail(&service, &loser)?.entry.status, Status::Archived);
        assert_eq!(service.knowledge_schedule()?.due_at_ms, Some(12_000));

        drop(service);
        let mut service = open(&state, &root)?;
        assert!(!service.finish_knowledge_review(&batch, &model, actions(), 11_000)?);
        assert_eq!(detail(&service, &main)?, saved);
        assert_eq!(detail(&service, &obsolete)?, archived);
        assert!(service.prepare_knowledge_review(11_999)?.is_none());
        let again = service.prepare_knowledge_review(12_000)?.unwrap();
        assert!(service.finish_knowledge_review(
            &again,
            &model,
            vec![review_decision(
                &a,
                Action::Conflict,
                Some(&b),
                "The two v1 verification sources give equally applicable opposing rules"
            ),],
            12_000
        )?);
        assert_eq!(detail(&service, &a)?.history, conflict.history);
        Ok(())
    }

    #[test]
    fn merging_a_proposal_preserves_its_link_without_confirming_its_evidence() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        fs::write(root.join("proof"), "Rename a checkpoint atomically")?;
        fs::write(root.join("unrelated"), "Unrelated local configuration")?;
        let mut service = open(&temp.path().join("state"), &root)?;
        let first = record(&mut service, "atomic", "Rename atomically", "proof", "")?;
        service.decide_knowledge(&first, true, "Supports atomic rename")?;
        let duplicate = record(&mut service, "atomic", "Rename atomically", "unrelated", "")?;
        assert_eq!(
            service
                .get_knowledge(&duplicate, true)?
                .unwrap()
                .entry
                .status,
            Status::Archived
        );
        let merged = service.get_knowledge(&first, true)?.unwrap();
        assert_eq!(merged.sources.len(), 2);
        let added_source = merged
            .sources
            .iter()
            .find(|source| source.source.locator == "unrelated")
            .unwrap();
        assert!(!added_source.supports_guidance);
        fs::remove_file(root.join("proof"))?;
        assert!(service.search_knowledge("atomic", 20, false)?.is_empty());
        assert!(service.get_knowledge(&first, false)?.is_none());
        Ok(())
    }

    #[test]
    fn restoring_a_source_cannot_reopen_conflicting_default_guidance() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        fs::write(root.join("original"), "Keep the original setting")?;
        fs::write(root.join("alternative"), "Use the alternative setting")?;
        let mut service = open(&temp.path().join("state"), &root)?;
        let first = record(&mut service, "settings", "Keep original", "original", "")?;
        service.decide_knowledge(&first, true, "Original source")?;
        fs::remove_file(root.join("original"))?;
        assert!(service.search_knowledge("settings", 20, false)?.is_empty());
        let second = record(
            &mut service,
            "settings",
            "Use alternative",
            "alternative",
            "",
        )?;
        fs::write(root.join("original"), "Keep the original setting")?;
        assert!(service.search_knowledge("settings", 20, false)?.is_empty());
        let conflict = service.get_knowledge(&second, true)?.unwrap();
        assert_eq!(conflict.entry.status, Status::Conflicted);
        assert_eq!(conflict.conflicts[0].id, first);
        Ok(())
    }

    #[test]
    fn bounded_review_rotates_sources_and_reserves_room_for_older_entries() -> Result<()> {
        let temp = tempfile::tempdir_in(std::env::temp_dir())?;
        let state = temp.path().join("state");
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        fs::write(root.join("source"), "Current instructions")?;
        let mut service = open(&state, &root)?;
        service.set_knowledge_schedule(1000, 10_000)?;
        let older = record(
            &mut service,
            "very-old",
            "Older active guidance",
            "source",
            "",
        )?;
        service.decide_knowledge(&older, true, "Repeated recovery advice")?;
        service.db.connection().execute(
            "UPDATE knowledge_entries SET created_at_ms=1,reviewed_at_ms=10,source_checked_at_ms=10 WHERE id=?1",
            [&older],
        )?;
        let mut ids = Vec::new();
        for index in 0..30 {
            ids.push(record(
                &mut service,
                &format!("case-{index}"),
                "New decision",
                "source",
                "",
            )?);
        }
        let model = ModelConfig {
            provider: "codex".into(),
            model: "planning".into(),
            effort: None,
        };
        let mut seen = BTreeSet::new();
        for now in (11_000..=15_000).step_by(1000) {
            let batch = service.prepare_knowledge_review(now)?.unwrap();
            assert_eq!(batch.candidates.len(), REVIEW_LIMIT);
            assert_eq!(batch.probed.len(), PROBE_LIMIT);
            seen.extend(batch.candidates.iter().map(|c| c.entry.id.clone()));
            service.finish_knowledge_review(&batch, &model, Vec::new(), now)?;
        }
        assert!(seen.contains(&older));
        assert!(ids.iter().all(|id| seen.contains(id)));
        Ok(())
    }
}
