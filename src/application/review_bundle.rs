//! A navigation packet, not a transcript dump. Full evidence stays in the archive.
use super::*;
use crate::evidence_path::check_transcript_path;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

const PREVIEW_BYTES: usize = 12 * 1024;

struct ReviewCheck {
    name: String,
    tree: Option<String>,
    passed: bool,
    origin: i64,
    step: i64,
    report: super::check_report::Report,
}

fn record(out: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *out, value).map_err(|e| Error::Conflict(e.to_string()))?;
    out.write_all(b"\n")?;
    Ok(())
}

/// A compact reference for the read-only evidence command.
fn pending_check_output(
    archive: &Path,
    folder: &Path,
    step: i64,
    attempt: i64,
    (start, end): (i64, i64),
    reason: Option<&str>,
) -> Result<Value> {
    let path = folder.join(format!("check-output-{step}.ktask-output"));
    let reference = crate::storage::OutputReference {
        state: archive.to_path_buf(),
        attempt,
        step,
        start,
        end,
    };
    let encoded = serde_json::to_vec(&reference).map_err(std::io::Error::other)?;
    std::fs::write(&path, encoded)?;
    Ok(
        json!({"output_start_exclusive":start,"output_end_inclusive":end,
        "status":"Transcript publication pending","reason":reason,"path":path}),
    )
}

impl Service {
    fn review_checks(&self, attempt: i64) -> Result<Vec<ReviewCheck>> {
        let db = self.db.connection();
        // A reused baseline certifies the starting tree. Its review evidence may belong to another base.
        let mut checks = db.prepare(
            "SELECT s.check_name,s.source_tree,s.state='succeeded' AND s.exit_code=0,
                    o.attempt_id,o.id,s.check_report FROM attempt_steps s
             JOIN attempt_steps o ON o.id=coalesce(s.reused_from_step_id,s.id)
             WHERE s.id IN (SELECT max(id) FROM attempt_steps
                 WHERE attempt_id=?1 AND project_id=?2 AND role='check' GROUP BY check_name)
               AND (s.workflow_phase IS NOT 'baseline' OR s.reused_from_step_id IS NULL)
               AND s.check_report IS NOT NULL
             ORDER BY s.id",
        )?;
        Ok(checks
            .query_map(params![attempt, self.project_id], |row| {
                Ok(ReviewCheck {
                    name: row.get(0)?,
                    tree: row.get(1)?,
                    passed: row.get::<_, Option<bool>>(2)?.unwrap_or(false),
                    origin: row.get(3)?,
                    step: row.get(4)?,
                    report: super::check_report::Report::decode(row.get(5)?)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Resolve an exact producer-relative reference against the check's own collection.
    pub(super) fn check_artifact(
        &self,
        archive: &Path,
        (origin, step): (i64, i64),
        tree: &str,
        name: &str,
    ) -> Result<Option<(i64, PathBuf)>> {
        let prefix = format!("evidence/attempt-{origin}/step-{step}/*");
        let stored = self.db.connection().query_row(
            "SELECT id,relative_path,size_bytes,unavailable FROM (
               SELECT id,relative_path,size_bytes,
                      pruned_at_ms IS NOT NULL OR pruning_requested_at_ms IS NOT NULL AS unavailable
               FROM artifacts WHERE attempt_id=?1 AND relative_path GLOB ?2 AND name=?3 AND source_tree=?4
               UNION ALL
               SELECT a.id,a.relative_path,a.size_bytes,
                      a.pruned_at_ms IS NOT NULL OR a.pruning_requested_at_ms IS NOT NULL
               FROM artifact_observations o JOIN artifacts a ON a.id=o.artifact_id
               WHERE a.attempt_id=?1 AND o.relative_path GLOB ?2 AND a.name=?3 AND o.source_tree=?4
             ) ORDER BY id DESC LIMIT 1",
            params![origin, prefix, name, tree],
            |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, bool>(3)?)),
        ).optional()?;
        Ok(stored.and_then(|(id, relative, bytes, unavailable)| {
            if unavailable {
                return None;
            }
            let path = super::queries::retained_artifact_path(archive, &relative)?;
            let metadata = path.metadata().ok()?;
            (metadata.is_file() && Some(metadata.len()) == u64::try_from(bytes).ok())
                .then_some((id, path))
        }))
    }

    fn project_review_evidence(&self, attempt: i64, archive: &Path, tree: &str) -> Result<String> {
        let mut text = String::new();
        for check in self.review_checks(attempt)? {
            if check.tree.as_deref() != Some(tree) {
                continue;
            }
            for (suite, instructions) in check.report.review_suites() {
                let status: std::result::Result<String, String> = if !check.passed
                    || !check.report.complete
                    || check.report.blocks()
                {
                    Err("The check did not finish with a complete passing report.".into())
                } else if suite.evidence.as_deref() == Some("none") {
                    Ok("The completed check declared that there is no separate evidence to inspect.".into())
                } else if let Some(name) = suite.review_artifact() {
                    match self.check_artifact(archive, (check.origin, check.step), tree, name)? {
                        Some((id, path)) => Ok(format!(
                            "Retained artifact #{id} ({name:?}) at {}. Page or search it with the evidence command.",
                            path.display()
                        )),
                        None => Err(format!(
                            "The declared artifact {name:?} is missing, pruned or could not be archived. See manifest.jsonl for collection omissions."
                        )),
                    }
                } else {
                    Err(
                        "The suite needs an explicit artifact reference or the value 'none'."
                            .into(),
                    )
                };
                text.push_str(&format!(
                    "Project review evidence for check {:?}, suite {:?} on the current source tree.\n{instructions}\n",
                    check.name, suite.name
                ));
                match status {
                    Ok(available) => text.push_str(&format!("{available}\n")),
                    Err(reason) => text.push_str(&format!(
                        "Unavailable. {reason}\nMissing required review evidence blocks acceptance. Restore the declared evidence from a complete check on this source tree.\n"
                    )),
                }
            }
        }
        Ok(text)
    }

    pub(super) fn review_artifact_outline(&self, attempt: i64) -> Result<String> {
        let archive = self.db.state_file("")?;
        let mut text = String::new();
        for check in self.review_checks(attempt)? {
            let Some(tree) = &check.tree else { continue };
            for (suite, _) in check.report.review_suites() {
                if let Some(name) = suite.review_artifact()
                    && let Some((id, _)) =
                        self.check_artifact(&archive, (check.origin, check.step), tree, name)?
                {
                    let location = if check.origin == attempt {
                        "open Transcripts".into()
                    } else {
                        format!("retained from attempt #{}", check.origin)
                    };
                    text.push_str(&format!(
                        "Check evidence: artifact #{id} · {} ({location})\n",
                        super::visible_controls(name)
                    ));
                }
            }
        }
        Ok(text)
    }

    /// Materialize a read-only snapshot for one model turn. Published logs stay in the
    /// archive and pending check logs refer to their retained output range.
    pub fn review_bundle(
        &self,
        attempt: i64,
        archive: &Path,
        folder: &Path,
        tree: &str,
        context: &str,
        include_project_review: bool,
    ) -> Result<String> {
        let db = self.db.connection();
        let (task, revision, check_runs): (i64, i64, i64) = db.query_row(
            "SELECT a.task_id,a.revision,r.check_runs FROM attempts a
             JOIN task_revisions r ON r.task_id=a.task_id AND r.revision=a.revision
             WHERE a.id=?1 AND a.project_id=?2",
            params![attempt, self.project_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        std::fs::create_dir_all(folder)?;
        std::fs::write(folder.join("workflow.txt"), context)?;
        let mut artifacts = BufWriter::new(File::create(folder.join("artifacts.jsonl"))?);
        let mut statement = db.prepare("SELECT ar.id,ar.attempt_id,ar.name,ar.media_type,ar.size_bytes,ar.checksum_sha256,
            CASE WHEN EXISTS(SELECT 1 FROM artifact_observations WHERE artifact_id=ar.id AND source_tree=?3)
                 THEN ?3 ELSE ar.source_tree END,ar.relative_path,ar.pruned_at_ms
            FROM artifacts ar JOIN attempts a ON a.id=ar.attempt_id WHERE a.project_id=?1 AND a.task_id=?2 ORDER BY ar.id DESC")?;
        let mut artifact_count = 0;
        let mut matching = 0;
        for row in statement.query_map(params![self.project_id, task, tree], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ))
        })? {
            let (id, origin, name, media, bytes, sha, source, relative, pruned) = row?;
            let path = if pruned.is_none() {
                super::queries::retained_artifact_path(archive, &relative)
            } else {
                None
            };
            let same_tree = source.as_deref() == Some(tree);
            artifact_count += 1;
            matching += usize::from(same_tree && path.is_some());
            record(
                &mut artifacts,
                &json!({"id":id,"attempt":origin,"name":name,"media_type":media,
                "bytes":bytes,"sha256":sha,"source_tree":source,"matches_current_tree":same_tree,
                "availability":if pruned.is_some(){"pruned"}else if path.is_some(){"available"}else{"missing"},"path":path}),
            )?;
        }
        artifacts.flush()?;
        let project_review = if include_project_review {
            self.project_review_evidence(attempt, archive, tree)?
        } else {
            String::new()
        };
        // Files a truncated collection did not archive are listed, never silently absent.
        let mut manifest = BufWriter::new(File::create(folder.join("manifest.jsonl"))?);
        let mut statement = db.prepare("SELECT c.attempt_id,m.name,m.size_bytes,m.checksum_sha256,m.omitted FROM evidence_manifest m JOIN evidence_collections c ON c.id=m.collection_id JOIN attempts a ON a.id=c.attempt_id WHERE a.project_id=?1 AND a.task_id=?2 ORDER BY c.id DESC,m.ordinal")?;
        let mut rows = statement.query(params![self.project_id, task])?;
        while let Some(row) = rows.next()? {
            let omitted: Option<String> = row.get(4)?;
            record(
                &mut manifest,
                &json!({"attempt":row.get::<_, i64>(0)?,"name":row.get::<_, String>(1)?,"bytes":row.get::<_, i64>(2)?,
                "sha256":row.get::<_, Option<String>>(3)?,"archived":omitted.is_none(),"not_archived_because":omitted}),
            )?;
        }
        manifest.flush()?;
        let truncated = super::collection::truncated(db, attempt)?
            .map_or_else(String::new, |evidence| {
                format!("{} The list is manifest.jsonl.\n", evidence.fact())
            });
        let mut steps = BufWriter::new(File::create(folder.join("steps.jsonl"))?);
        let mut statement = db.prepare("SELECT s.id,s.attempt_id,s.role,s.state,s.check_name,s.command,s.exit_code,s.source_tree,s.reused_from_step_id,s.report,s.passed_count,s.failed_count,s.ignored_count,p.output_start,p.output_end,p.reason,s.check_report,s.report_required,s.working_directory,s.timeout_ms,s.repeat_check_after_step,s.repeat_check_run
             FROM attempt_steps s JOIN attempts a ON a.id=s.attempt_id LEFT JOIN pending_transcripts p ON p.step_id=s.id AND s.state IN ('succeeded','failed')
             WHERE a.project_id=?1 AND a.task_id=?2 ORDER BY s.id")?;
        let mut latest = BTreeMap::new();
        let mut step_count = 0;
        for row in statement.query_map(params![self.project_id, task], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<i64>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<i64>>(10)?,
                r.get::<_, Option<i64>>(11)?,
                r.get::<_, Option<i64>>(12)?,
                r.get::<_, Option<i64>>(13)?
                    .zip(r.get::<_, Option<i64>>(14)?),
                r.get::<_, Option<String>>(15)?,
                r.get::<_, Option<String>>(16)?
                    .map(super::check_report::Report::decode)
                    .transpose()?,
                r.get::<_, bool>(17)?,
                r.get::<_, Option<String>>(18)?,
                r.get::<_, Option<i64>>(19)?,
                r.get::<_, Option<i64>>(20)?
                    .zip(r.get::<_, Option<i64>>(21)?),
            ))
        })? {
            let (
                id,
                origin,
                role,
                state,
                name,
                command,
                exit,
                source,
                reused,
                report,
                passed,
                failed,
                ignored,
                pending,
                reason,
                check_report,
                report_required,
                directory,
                timeout,
                repeat,
            ) = row?;
            let path = folder.join(format!("step-{id}.txt"));
            if let Some(report) = &report {
                std::fs::write(&path, report)?;
            }
            let mut item = json!({"step":id,"attempt":origin,"role":role,"state":state,"check":name,
                "command":command,"exit_code":exit,"source_tree":source,"matches_current_tree":source.as_deref()==Some(tree),
                "reused_from_step":reused,"counts":{"passed":passed,"failed":failed,"ignored":ignored},
                "report":report.as_ref().map(|_|&path),
                "authority":if role=="execution"{"executor claim, not independent proof"}else if role=="check"{"supervisor result; counts cover the suites declared by the project report when present"}else{"independent assessment of its recorded scope; recheck after changes"}});
            if role == "check" {
                item["check_report"] = json!(check_report);
                item["report_required"] = json!(report_required);
                item["working_directory"] = json!(directory);
                item["timeout_ms"] = json!(timeout);
            }
            if let Some((after_step, run_number)) = repeat {
                item["repeat_check_after_step"] = json!(after_step);
                item["repeat_check_run"] = json!(run_number);
                if exit.is_some() {
                    item["transcript_artifact"] = json!(check_transcript_path(origin, id));
                }
            }
            if let Some(output) = pending {
                item["pending_transcript"] =
                    pending_check_output(archive, folder, id, origin, output, reason.as_deref())?;
            }
            record(&mut steps, &item)?;
            step_count += 1;
            if state != "running" {
                latest.insert((role, name), item);
            }
        }
        steps.flush()?;
        let mut criteria = BufWriter::new(File::create(folder.join("criteria.jsonl"))?);
        let mut statement = db.prepare("SELECT ordinal,description FROM acceptance_criteria WHERE task_id=?1 AND revision=?2 ORDER BY ordinal")?;
        let mut criterion_count = 0;
        for row in statement.query_map(params![task, revision], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            let (ordinal, description) = row?;
            let mut claims=db.prepare("SELECT s.id,s.attempt_id,s.role,r.state,r.evidence FROM criterion_results r JOIN attempt_steps s ON s.id=r.step_id WHERE s.task_id=?1 AND s.revision=?2 AND r.criterion_ordinal=?3 ORDER BY s.id DESC")?;
            let mut latest_claims = BTreeMap::new();
            for row in claims.query_map(params![task, revision, ordinal], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })? {
                let (step, origin, role, state, evidence) = row?;
                if latest_claims.contains_key(&role) {
                    continue;
                }
                let path = folder.join(format!("criterion-{ordinal}-step-{step}.txt"));
                if let Some(evidence) = &evidence {
                    std::fs::write(&path, evidence)?;
                }
                latest_claims.insert(role.clone(),json!({"step":step,"attempt":origin,"role":role,"state":state,"evidence":evidence.as_ref().map(|_|path),"independently_verified":false}));
            }
            record(
                &mut criteria,
                &json!({"ordinal":ordinal,"requirement":description,"latest_assessments":latest_claims,"rule":"Verify the cited source and version; a claim or prior assessment alone cannot satisfy this criterion."}),
            )?;
            criterion_count += 1;
        }
        criteria.flush()?;
        let mut latest_file = BufWriter::new(File::create(folder.join("latest.jsonl"))?);
        let mut preview = String::new();
        let mut shown = 0;
        for item in latest.values() {
            record(&mut latest_file, item)?;
            let line = format!("{}\n", item);
            if preview.len() + line.len() <= PREVIEW_BYTES {
                preview.push_str(&line);
                shown += 1;
            }
        }
        latest_file.flush()?;
        let repeat = if check_runs > 1 {
            format!(
                "This revision requires {check_runs} consecutive fresh full-suite runs. Find each execution and its transcript reference in steps.jsonl by repeat_check_after_step and repeat_check_run, and verify availability in artifacts.jsonl.\n"
            )
        } else {
            String::new()
        };
        Ok(format!(
            "Evidence packet: task #{task}, attempt #{attempt}, revision {revision}, current source tree {tree}.\nRead-only index directory: {}\n{criterion_count} criteria in criteria.jsonl; {} latest role/check records in latest.jsonl ({shown} shown below); {step_count} historical steps in steps.jsonl; {artifact_count} artifacts in artifacts.jsonl ({matching} available with matching tree).\nStart with criteria.jsonl and latest.jsonl. Inspect every criterion's proof and every unresolved critical finding; reports are complete files, not summaries. Earlier findings are hypotheses until checked against the current diff. A missing, pruned, stale or unverified source is NOT proof. Matching tree alone does not prove the check definition matches: retain the supervisor's reuse guards.\nFull review scope, owner answers, the reviewers' findings and authorized repair scope: workflow.txt. Search that file for 'Review scope', 'Recorded answers', 'Reviewers' findings' and 'Repair plan'; do not replay it wholesale. The task criteria and mandatory review bar are unchanged.\nUse the supervisor's evidence command to page/search these files; open required image paths with your image viewer. Do not concatenate archives into context. Actual inspection is mandatory for visual criteria: images in your viewer, recorded terminal screens as text.\n{repeat}{project_review}{truncated}Latest results (not a substitute for source inspection):\n{preview}",
            folder.display(),
            latest.len()
        ))
    }
}
