use super::*;

const VERSION: u32 = 1;
const MAX_ENTRIES: usize = 100;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bundle {
    schema_version: u32,
    entries: Vec<PortableEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PortableEntry {
    id: String,
    advice: Advice,
    provenance: Provenance,
    status: Status,
    sources: Vec<Source>,
}

impl Bundle {
    pub(crate) fn encode(&self) -> Result<String> {
        let mut data = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        data.push('\n');
        require(
            data.len() as u64 <= crate::application::transfer::MAX_BYTES,
            "The export exceeds 4 MiB; select fewer entries",
        )?;
        Ok(data)
    }

    pub(crate) fn decode(data: &[u8]) -> Result<Self> {
        let mut bundle: Self = serde_json::from_slice(data)
            .map_err(|error| Error::Conflict(format!("Invalid knowledge export: {error}")))?;
        require(
            bundle.schema_version == VERSION,
            "Unsupported knowledge export version",
        )?;
        require(
            (1..=MAX_ENTRIES).contains(&bundle.entries.len()),
            "Select 1–100 knowledge entries",
        )?;
        let mut ids = std::collections::BTreeSet::new();
        for item in &mut bundle.entries {
            validate_id(&item.id)?;
            require(
                ids.insert(item.id.clone()),
                "An entry ID appears more than once",
            )?;
            item.advice.validate()?;
            item.provenance.validate()?;
            require(!item.sources.is_empty(), "Every entry needs a source link")?;
            for source in &item.sources {
                source.validate()?;
            }
            ordered(&mut item.sources);
            item.sources.dedup();
        }
        Ok(bundle)
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ImportReport {
    destination: String,
    project_id: i64,
    pub applied: bool,
    pub conflicts: Vec<String>,
    entries: Vec<ImportEntry>,
}

#[derive(Debug, Serialize)]
struct ImportEntry {
    id: String,
    destination_id: String,
    action: &'static str,
    entry: Detail,
}

impl Service {
    pub(crate) fn export_knowledge(&self, ids: &[String]) -> Result<Bundle> {
        require(
            (1..=MAX_ENTRIES).contains(&ids.len()),
            "Select 1–100 knowledge entries",
        )?;
        let tx = self.db.connection().unchecked_transaction()?;
        let mut entries = Vec::new();
        let mut selected = std::collections::BTreeSet::new();
        for id in ids {
            require(selected.insert(id), "An entry ID appears more than once")?;
            let entry = required_entry(&tx, self.project_id, id)?;
            let mut sources = sources(&tx, self.project_id, id)?;
            ordered(&mut sources);
            entries.push(PortableEntry {
                sources,
                id: entry.id,
                advice: entry.advice,
                provenance: entry.provenance,
                status: entry.status,
            });
        }
        tx.commit()?;
        Ok(Bundle {
            schema_version: VERSION,
            entries,
        })
    }

    pub(crate) fn import_knowledge(
        &mut self,
        bundle: Bundle,
        apply: bool,
        keep_both: bool,
    ) -> Result<ImportReport> {
        require(
            matches!(self.actor.kind, ActorKind::Human),
            "Knowledge transfer requires the owner",
        )?;
        let (project, now) = (self.project_id, now_ms());
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let catalog = ensure_catalog(&tx, project, now)?;
        let audit = Audit {
            db: &tx,
            project,
            actor: &self.actor,
            now,
        };
        let mut changes = Vec::new();
        let mut conflicts = Vec::new();
        let mut changed = false;
        for portable in bundle.entries {
            let (id, action) = import_entry(&audit, &catalog, &portable)?;
            if action == "conflicting_edit" {
                conflicts.push(portable.id.clone());
            }
            changed |= action != "identical";
            changes.push((portable.id, id, action));
        }
        let entries = changes
            .into_iter()
            .map(|(id, destination_id, action)| {
                let saved = required_entry(&tx, project, &destination_id)?;
                let entry = detail(&tx, &catalog, saved, true, None)?.expect("unfiltered detail");
                Ok(ImportEntry {
                    id,
                    destination_id,
                    action,
                    entry,
                })
            })
            .collect::<Result<_>>()?;
        let applied = apply && (keep_both || conflicts.is_empty());
        if applied {
            if changed {
                generation_changed(&tx, project)?;
            }
            tx.commit()?;
        }
        Ok(ImportReport {
            destination: catalog.name,
            project_id: project,
            applied,
            conflicts,
            entries,
        })
    }
}

fn ordered(sources: &mut [Source]) {
    sources.sort_by(|a, b| {
        (
            &a.origin,
            a.kind.as_str(),
            &a.locator,
            &a.fingerprint,
            &a.origin_project,
        )
            .cmp(&(
                &b.origin,
                b.kind.as_str(),
                &b.locator,
                &b.fingerprint,
                &b.origin_project,
            ))
    });
}

fn import_entry(
    audit: &Audit<'_>,
    catalog: &Catalog,
    incoming: &PortableEntry,
) -> Result<(String, &'static str)> {
    let db = audit.db;
    let project = audit.project;
    let incoming_digest = digest(&serde_json::to_vec(incoming).map_err(std::io::Error::other)?);
    if let Some(id) = db
        .query_row(
            "SELECT entry_id FROM knowledge_imports WHERE project_id=?1 AND entry_digest=?2",
            params![project, incoming_digest],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok((id, "identical"));
    }
    let existing = entry(db, project, &incoming.id)?;
    if let Some(existing) = &existing
        && existing.advice == incoming.advice
        && existing.provenance == incoming.provenance
    {
        let mut updated = false;
        for source in &incoming.sources {
            updated |= add_source(db, project, &existing.id, source, false)?;
        }
        if updated {
            audit.record(
                &existing.id,
                "sources_imported",
                "Added source links from import",
                None,
            )?;
        }
        return Ok((
            existing.id.clone(),
            if updated { "updated" } else { "identical" },
        ));
    }
    let id = if existing.is_some() {
        incoming_digest[..32].to_owned()
    } else {
        incoming.id.clone()
    };
    let candidate = Entry {
        id: id.clone(),
        advice: incoming.advice.clone(),
        provenance: incoming.provenance.clone(),
        status: if incoming.status == Status::Archived {
            Status::Archived
        } else {
            Status::Proposed
        },
        created_at_ms: audit.now,
        reviewed_at_ms: None,
        source_withheld: false,
        source_review_pending: false,
        reason: match incoming.status {
            Status::Archived => "Archived in the source project",
            Status::Conflicted => "Unresolved in the source project. Verify the claim here.",
            _ => "Imported. Verify applicability and sources in this project.",
        }
        .into(),
    };
    insert(db, project, &candidate, &incoming.sources)?;
    audit.record(&id, "imported", &candidate.reason, None)?;
    if let Some(existing) = &existing
        && candidate.status != Status::Archived
        && existing.status != Status::Archived
        && candidate.advice.overlaps(&existing.advice)
        && candidate.advice.guidance != existing.advice.guidance
    {
        audit.conflict(
            &id,
            &existing.id,
            "Divergent edits of the same entry need resolution",
        )?;
    }
    reconcile_candidate(audit, catalog, &candidate)?;
    db.execute(
        "INSERT INTO knowledge_imports(project_id,entry_digest,entry_id) VALUES (?1,?2,?3)",
        params![project, incoming_digest, id],
    )?;
    Ok((
        id,
        if existing.is_some() {
            "conflicting_edit"
        } else {
            "added"
        },
    ))
}
