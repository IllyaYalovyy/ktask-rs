use super::*;
use super::{
    execution::{REMEDIATOR_SCOPE, REMEDIATOR_STEP},
    output_text::{CHUNK_BYTES, read_output_range, visible_controls},
};
use rusqlite::Connection;
use std::io::{Read, Seek};

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub id: i64,
    pub task_id: Option<i64>,
    pub attempt_id: Option<i64>,
    pub occurred_at_ms: i64,
    pub kind: String,
    pub level: String,
    pub message: String,
    #[serde(skip)]
    pub(crate) workflow_key: Option<String>,
}

impl Event {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let kind: String = row.get(4)?;
        let message: String = row.get(6)?;
        Ok(Self {
            id: row.get(0)?,
            task_id: row.get(1)?,
            attempt_id: row.get(2)?,
            occurred_at_ms: row.get(3)?,
            message: if kind == "workflow.progress" {
                super::progress::display_label(&message).into_owned()
            } else {
                message
            },
            kind,
            level: row.get(5)?,
            workflow_key: row.get(7)?,
        })
    }
}

fn task_columns() -> String {
    format!(
        "{TASK_COLUMNS}, {}, escalation, {}",
        remediated_column(),
        super::interventions::effort_columns("task_id=t.id")
    )
}
const TASK_COLUMNS: &str = "id, row_version, lifecycle, status, order_key, resolution_reason,
    attempts_used, resolved_by_kind || ': ' || resolved_by, origin_task_id, origin_attempt_id,
    counted_from, closed_at_ms, stop_after_completion, discussion_messages, new_discussion_messages";
/// Whether task `t` was remediated: a turn of the writable remediator (not a read-only
/// diagnosis, which also uses the remediation role) completed with a decision, in any
/// attempt. A turn that failed or was interrupted decided nothing.
pub(super) fn remediated_column() -> String {
    format!(
        "EXISTS(SELECT 1 FROM attempt_steps s JOIN ai_sessions ai ON ai.id=s.session_id
         WHERE s.task_id=t.id AND {REMEDIATOR_STEP} AND s.state='succeeded')"
    )
}
pub(super) const TASK_ORDER: &str = "CASE WHEN closed_at_ms IS NULL THEN 0 ELSE 1 END, CASE WHEN attempt_state = 'running' THEN 0 ELSE 1 END, closed_at_ms DESC, CASE WHEN closed_at_ms IS NOT NULL THEN id END DESC, order_key";
pub struct WaitingResume {
    pub resume_at_ms: Option<i64>,
}
pub struct ProjectTiming {
    pub attempts: i64,
    pub failed: i64,
    pub active_ms: i64,
    pub waiting_ms: i64,
}
fn task_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        version: r.get(1)?,
        lifecycle: r.get(2)?,
        status: r.get(3)?,
        order_key: r.get(4)?,
        origin_task_id: r.get(8)?,
        origin_attempt_id: r.get(9)?,
        follow_ups: Vec::new(),
        resolution_reason: r.get(5)?,
        attempts_used: r.get(6)?,
        resolved_by: r.get(7)?,
        lifecycle_events: Vec::new(),
        dependency_history: Vec::new(),
        ops_summaries: Vec::new(),
        causes: Vec::new(),
        revisions: Vec::new(),
        attempts: Vec::new(),
        counted_from: r.get(10)?,
        closed_at_ms: r.get(11)?,
        brief: None,
        stop_after_completion: r.get(12)?,
        discussion: discussion::Counts {
            total: r.get(13)?,
            new: r.get(14)?,
        },
        remediated: r.get(15)?,
        escalation: r.get(16)?,
        owner: super::interventions::OwnerEffort {
            interventions: r.get(17)?,
            owner_wait_ms: r.get(18)?,
        },
    })
}
fn complete_task(db: &Connection, mut task: Task) -> Result<Task> {
    task.revisions = revisions(db, task.id)?;
    require(
        !task.revisions.is_empty(),
        "Stored task has no revision; database needs repair",
    )?;
    task.attempts = attempts(db, task.id, true, None)?;
    task.apply_summaries(super::ops::summaries(db, task.id)?);
    task.causes = super::cause::of_task(db, task.id)?;
    task.brief = super::brief::latest(db, task.id)?;
    task.follow_ups = follow_ups(db, task.id)?;
    task.lifecycle_events = lifecycle_events(db, task.id)?;
    task.dependency_history = dependency_history(db, task.id)?;
    Ok(task)
}

fn dependency_history(db: &Connection, task: i64) -> Result<Vec<Event>> {
    let mut stmt = db.prepare_cached(
        "SELECT id,task_id,attempt_id,occurred_at_ms,kind,level,message,workflow_key FROM events
         WHERE task_id=?1 AND kind IN ('dependency.requested','dependency.confirmed','dependency.owner_action','dependency.remediator_failed',
             'dependency.declined','dependency.dismissed','dependency.repeated') ORDER BY id",
    )?;
    Ok(stmt
        .query_map([task], Event::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}
fn lifecycle_events(db: &Connection, task: i64) -> Result<Vec<LifecycleEvent>> {
    let mut stmt = db.prepare_cached("SELECT action,outcome,actor_kind || ': ' || actor,reason,occurred_at_ms FROM task_lifecycle_events WHERE task_id=?1 ORDER BY id")?;
    let mut entries = stmt
        .query_map([task], |r| {
            Ok(LifecycleEvent {
                action: r.get(0)?,
                outcome: r.get(1)?,
                actor: r.get(2)?,
                reason: r.get(3)?,
                occurred_at_ms: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if entries.is_empty() {
        let old = db.query_row("SELECT lifecycle,coalesce(resolved_by_kind,'system') || ': ' || coalesce(resolved_by,'unknown'),coalesce(resolution_reason,'Resolved'),closed_at_ms FROM tasks WHERE id=?1 AND lifecycle IN ('succeeded','succeeded_override','failed_skipped','superseded','cancelled')", [task], |r| Ok(LifecycleEvent {action:"closed".into(),outcome:Some(r.get(0)?),actor:r.get(1)?,reason:r.get(2)?,occurred_at_ms:r.get(3)?})).optional()?;
        entries.extend(old);
    }
    Ok(entries)
}
fn follow_ups(db: &Connection, task: i64) -> Result<Vec<(i64, String)>> {
    let mut stmt = db.prepare_cached("SELECT id, coalesce(title, (SELECT title FROM task_revisions WHERE task_id=t.id ORDER BY revision DESC LIMIT 1)) FROM task_details t WHERE origin_task_id=?1 AND lifecycle<>'deleted' ORDER BY order_key")?;
    Ok(stmt
        .query_map([task], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

impl Service {
    pub fn project_usage(&self) -> Result<super::usage_report::UsageTotals> {
        super::usage_report::project(self.db.connection(), Some(self.project_id))
    }
    pub fn delivered_by_model(&self) -> Result<Vec<super::usage_report::DeliveredByModel>> {
        super::usage_report::delivered_by_model(self.db.connection(), self.project_id)
    }
    pub fn project_timing(&self) -> Result<ProjectTiming> {
        let db = self.db.connection();
        let mut timing = ProjectTiming {
            attempts: 0,
            failed: 0,
            active_ms: 0,
            waiting_ms: 0,
        };
        let mut stmt = db.prepare("SELECT id,state,active_ms FROM attempts WHERE project_id=?1")?;
        for row in stmt.query_map([self.project_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })? {
            let (id, state, active) = row?;
            timing.attempts += 1;
            timing.failed += i64::from(matches!(state.as_str(), "failed" | "interrupted"));
            timing.active_ms = timing.active_ms.saturating_add(active);
            timing.waiting_ms = timing.waiting_ms.saturating_add(waiting_time(db, id)?);
        }
        Ok(timing)
    }
    const OUTPUT_ROWS: usize = 80;

    pub fn output_watermark(&self, attempt: i64) -> Result<i64> {
        Ok(self.db.connection().query_row(
            "SELECT coalesce(max(sequence),0) FROM attempt_output WHERE attempt_id=?1",
            [attempt],
            |r| r.get(0),
        )?)
    }

    /// A pruning receipt remains readable even when the last output row has gone.
    pub(crate) fn has_output_evidence(&self, attempt: i64) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM attempt_output WHERE attempt_id=?1)
                OR EXISTS(SELECT 1 FROM output_pruning WHERE attempt_id=?1)
                OR EXISTS(SELECT 1 FROM output_pruning_progress
                          WHERE attempt_id=?1 AND removed_records>0)",
            [attempt],
            |r| r.get(0),
        )?)
    }

    pub fn output_page_count_at(&self, attempt: i64, watermark: i64) -> Result<usize> {
        let count: i64 = self.db.connection().query_row(
            "SELECT count(*) FROM attempt_output WHERE attempt_id=?1 AND sequence<=?2",
            params![attempt, watermark],
            |r| r.get(0),
        )?;
        Ok((count.max(1) as usize).div_ceil(Self::OUTPUT_ROWS))
    }

    pub fn output_chunk_count_at(
        &self,
        attempt: i64,
        page: usize,
        watermark: i64,
    ) -> Result<usize> {
        let mut statement = self.db.connection().prepare(
            "SELECT length(CAST(content AS BLOB)),coalesce(substr(CAST(content AS BLOB),-4),x'') FROM attempt_output WHERE attempt_id=?1 AND sequence<=?4 ORDER BY sequence DESC LIMIT ?2 OFFSET ?3",
        )?;
        let rows = statement.query_map(
            params![
                attempt,
                Self::OUTPUT_ROWS as i64,
                page.saturating_mul(Self::OUTPUT_ROWS) as i64,
                watermark
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?;
        let mut chunks = 1;
        for row in rows {
            let (length, tail) = row?;
            // A final codepoint may extend past the byte boundary while still
            // belonging to the preceding chunk. Only its first byte counts.
            if let Some(last_start) = tail.iter().rposition(|byte| byte & 0xc0 != 0x80) {
                let position = length as usize - tail.len() + last_start;
                chunks = chunks.max(position / CHUNK_BYTES + 1);
            }
        }
        Ok(chunks)
    }

    pub fn artifact_count(&self, attempt: i64) -> Result<usize> {
        let count: i64 = self.db.connection().query_row(
            "SELECT count(*) FROM artifacts WHERE attempt_id=?1",
            [attempt],
            |r| r.get(0),
        )?;
        Ok(count as usize)
    }

    pub fn transcript_page_count(
        &self,
        attempt: i64,
        artifact: usize,
        root: &std::path::Path,
    ) -> Result<usize> {
        let path: Option<String> = self.db.connection().query_row("SELECT relative_path FROM artifacts WHERE attempt_id=?1 ORDER BY id LIMIT 1 OFFSET ?2", params![attempt,artifact as i64], |r| r.get(0)).optional()?;
        let Some(path) = path else {
            return Ok(1);
        };
        let Some(path) = retained_artifact_path(root, &path) else {
            return Ok(1);
        };
        let Ok(metadata) = std::fs::metadata(path) else {
            return Ok(1);
        };
        Ok(metadata.len().max(1).div_ceil(8192) as usize)
    }
    /// Read one bounded page for the TUI. This path never changes attempt state.
    pub fn browse_output_at(
        &self,
        attempt: i64,
        page: usize,
        chunk: usize,
        selected_match: Option<(i64, &str)>,
        watermark: i64,
    ) -> Result<String> {
        let db = self.db.connection();
        let total: i64 = db.query_row(
            "SELECT count(*) FROM attempt_output WHERE attempt_id=?1 AND sequence<=?2",
            params![attempt, watermark],
            |r| r.get(0),
        )?;
        let offset = page.saturating_mul(Self::OUTPUT_ROWS);
        let mut stmt = db.prepare(
            "SELECT sequence,stream,length(CAST(content AS BLOB)) FROM attempt_output WHERE attempt_id=?1 AND sequence<=?4 ORDER BY sequence DESC LIMIT ?3 OFFSET ?2"
        )?;
        let rows = stmt
            .query_map(
                params![attempt, offset as i64, Self::OUTPUT_ROWS as i64, watermark],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let chunks = self.output_chunk_count_at(attempt, page, watermark)?;
        let mut text = format!(
            "Output page {} / {} · chunk {} / {} · {} records · newest first · snapshot #{watermark}\n",
            page + 1,
            (total.max(1) as usize).div_ceil(Self::OUTPUT_ROWS),
            chunk + 1,
            chunks,
            total
        );
        let (pruned, partial_bytes, partial_records): (bool, i64, i64) = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM output_pruning WHERE attempt_id=?1),coalesce((SELECT size_bytes FROM output_pruning_progress WHERE attempt_id=?1),0),coalesce((SELECT removed_records FROM output_pruning_progress WHERE attempt_id=?1),0)",
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if partial_records > 0 {
            text.push_str(&format!("PARTIALLY PRUNED: {partial_bytes} stored output bytes were removed by retention; remaining records are shown.\n"));
        } else if rows.is_empty() {
            text.push_str(if pruned {
                "PRUNED: stored output was removed by retention.\n"
            } else {
                "No output records on this page.\n"
            });
        }
        let byte_offset = chunk.saturating_mul(CHUNK_BYTES);
        // A match can straddle a chunk boundary. Only inspect bounded context at
        // its landing chunk; never scan or load the entire output record here.
        if let Some((sequence, needle)) = selected_match.filter(|(sequence, needle)| {
            !needle.is_empty() && rows.iter().any(|row| row.0 == *sequence)
        }) {
            let context = read_output_range(
                db,
                attempt,
                sequence,
                byte_offset,
                CHUNK_BYTES.saturating_add(needle.len().min(4096)),
            )?;
            if let Some(at) = context
                .content
                .to_ascii_lowercase()
                .find(&needle.to_ascii_lowercase())
                && context.start + at < byte_offset.saturating_add(CHUNK_BYTES)
                && context.start + at + needle.len() > byte_offset.saturating_add(CHUNK_BYTES)
            {
                let excerpt = visible_controls(&context.content[at..at + needle.len()]);
                text.push_str(&format!("\nMatch in #{sequence}: {excerpt}\n"));
            }
        }
        for (sequence, stream, length) in rows {
            let slice = read_output_range(db, attempt, sequence, byte_offset, CHUNK_BYTES)?;
            let content = visible_controls(&slice.content);
            if chunk > 0 && content.is_empty() {
                continue;
            }
            let continuation = if chunk > 0 { "[continued] " } else { "" };
            text.push_str(&format!("\n#{sequence} [{stream}] {continuation}{content}"));
            if length as usize > slice.start.saturating_add(slice.content.len()) {
                text.push_str("\n[continues in next chunk]");
            }
        }
        Ok(text)
    }

    /// Structured results are kept independent of the raw output tail.
    pub fn browse_results(&self, attempt: i64) -> Result<String> {
        let db = self.db.connection();
        let mut text = String::from("Role steps, findings and acceptance results\n");
        let mut stmt = db.prepare("SELECT s.id,s.ordinal,s.role,s.state,coalesce(s.check_name,c.name,''),coalesce(s.report,''),s.command,s.exit_code,s.passed_count,s.failed_count,s.ignored_count,s.provider,s.model,(SELECT lens FROM lens_reviews WHERE step_id=s.id),s.check_report FROM attempt_steps s LEFT JOIN project_checks c ON c.id=s.project_check_id WHERE s.attempt_id=?1 ORDER BY s.ordinal")?;
        let steps = stmt
            .query_map([attempt], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<i64>>(9)?,
                    r.get::<_, Option<i64>>(10)?,
                    r.get::<_, Option<String>>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, Option<String>>(13)?,
                    r.get::<_, Option<String>>(14)?
                        .map(super::check_report::Report::decode)
                        .transpose()?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if steps.is_empty() {
            text.push_str("No role steps recorded.\n");
        }
        for (
            id,
            ordinal,
            role,
            state,
            check,
            report,
            command,
            exit,
            passed,
            failed,
            ignored,
            provider,
            model,
            lens,
            check_report,
        ) in steps
        {
            text.push_str(&format!(
                "\nStep {ordinal} · {role}{}{}{} · {state}\n",
                lens.map_or_else(String::new, |lens| format!(" ({lens} lens)")),
                if check.is_empty() {
                    String::new()
                } else {
                    format!(" · {check}")
                },
                model
                    .as_deref()
                    .map(|model| format!(
                        " · {}/{}",
                        provider.as_deref().unwrap_or("unknown"),
                        model
                    ))
                    .unwrap_or_default()
            ));
            if !report.is_empty() {
                let label = match role.as_str() {
                    "execution" if state == "succeeded" => "Worker claim (unverified)",
                    "execution" => "Execution failure",
                    "check" => "Supervisor check result",
                    "review" => "Review verdict",
                    "validation" => "Validation verdict",
                    _ => "Report",
                };
                text.push_str(&format!("{label}: {report}\n"));
            }
            if let Some(check_report) = check_report {
                for detail in check_report.details_after(&check, &report) {
                    text.push_str(&detail);
                    text.push('\n');
                }
            }
            if let Some(command) = command {
                text.push_str(&format!("Command: {command}\n"));
            }
            if let Some(exit) = exit {
                text.push_str(&format!("Exit code: {exit}\n"));
            }
            if let (Some(passed), Some(failed), Some(ignored)) = (passed, failed, ignored) {
                text.push_str(&format!(
                    "Check counts: {passed} passed, {failed} failed, {ignored} ignored\n"
                ));
            }
            let mut criteria = db.prepare("SELECT criterion_ordinal,state,evidence FROM criterion_results WHERE step_id=?1 ORDER BY criterion_ordinal")?;
            for row in criteria.query_map([id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })? {
                let (number, state, evidence) = row?;
                text.push_str(&format!(
                    "Criterion {number} · {state}: {}\n",
                    evidence.unwrap_or_else(|| "No evidence recorded".into())
                ));
            }
        }
        Ok(text)
    }

    /// Short index for History. Reports stay in their individual step views.
    pub fn browse_step_outline(&self, attempt: i64) -> Result<String> {
        let db = self.db.connection();
        let mut text = self.review_artifact_outline(attempt)?;
        let has_reviews = self.step_group_count(attempt, true)? > 0;
        let has_failures = self.step_group_count(attempt, false)? > 0;
        text.push_str(match (has_reviews, has_failures) {
            (true, true) => "Recorded steps (select Reviews or Failures for findings)\n",
            (true, false) => "Recorded steps (select Reviews for findings)\n",
            (false, true) => "Recorded steps (select Failures for findings)\n",
            (false, false) => "Recorded steps\n",
        });
        let mut stmt = db.prepare(
            "SELECT s.ordinal,s.role,s.state,coalesce(s.failed_count,0),s.report,s.provider,s.model,
                    s.check_name,l.lens,s.reused_from_step_id,source.attempt_id
             FROM attempt_steps s LEFT JOIN lens_reviews l ON l.step_id=s.id
             LEFT JOIN attempt_steps source ON source.id=s.reused_from_step_id
             WHERE s.attempt_id=?1 ORDER BY s.ordinal",
        )?;
        let mut count = 0;
        for row in stmt.query_map([attempt], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<i64>>(9)?
                    .zip(r.get::<_, Option<i64>>(10)?),
            ))
        })? {
            let (ordinal, role, state, failed, report, provider, model, check_name, lens, reused) =
                row?;
            text.push_str(&format!(
                "Step {ordinal} · {role}{} · {state}{}{}\n",
                lens.as_deref()
                    .map_or_else(String::new, |lens| format!(" ({lens} lens)")),
                model
                    .as_deref()
                    .map(|model| format!(
                        " · {}/{}",
                        provider.as_deref().unwrap_or("unknown"),
                        model
                    ))
                    .unwrap_or_default(),
                if failed > 0 {
                    format!(" · {failed} failed")
                } else {
                    String::new()
                }
            ));
            match role.as_str() {
                "execution" if state == "succeeded" => text.push_str(&format!(
                    "Worker claim (unverified): {}\n",
                    report.as_deref().unwrap_or("No claim recorded")
                )),
                "check" => {
                    let name = check_name.as_deref().unwrap_or("unknown");
                    if let Some((step, attempt)) = reused {
                        text.push_str(&format!(
                            "Supervisor check {name} · reused step #{step} (attempt #{attempt})\n"
                        ));
                    } else {
                        text.push_str(&format!(
                            "Supervisor check {name} · {state}: {}\n",
                            report.as_deref().unwrap_or("No result recorded")
                        ));
                    }
                }
                "review" | "validation" => {
                    let section = if role == "review" {
                        "Reviews"
                    } else {
                        "Results"
                    };
                    text.push_str(&format!(
                        "{role} verdict · {state} (open {section} for findings)\n"
                    ));
                }
                _ => {}
            }
            count += 1;
        }
        let accepted: bool = db.query_row("SELECT state='succeeded' AND EXISTS(SELECT 1 FROM attempt_steps WHERE attempt_id=?1 AND role='validation' AND state='succeeded') FROM attempts WHERE id=?1", [attempt], |r| r.get(0))?;
        if accepted {
            text.push_str("Accepted: validation passed\n");
        }
        if count == 0 {
            text.push_str("No steps recorded.\n");
        }
        let mut files = db.prepare("SELECT id,name,media_type,size_bytes,checksum_sha256,source_tree,pruned_at_ms IS NOT NULL FROM artifacts WHERE attempt_id=?1 ORDER BY id")?;
        let rows = files.query_map([attempt], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, bool>(6)?,
            ))
        })?;
        text.push_str(match self.artifact_count(attempt)? {
            0 => "\nArtifacts\n",
            1 => "\nArtifacts (open text in Transcripts)\n",
            _ => "\nArtifacts (open text in Transcripts; ,/. selects file)\n",
        });
        let mut any = false;
        for row in rows {
            let (id, name, media, size, checksum, tree, pruned) = row?;
            text.push_str(&format!(
                "#{id} {name} · {media} · {size} bytes{}\n  sha256 {} · tree {}\n",
                if pruned { " · PRUNED" } else { "" },
                checksum.as_deref().unwrap_or("unrecorded"),
                tree.as_deref().unwrap_or("unrecorded")
            ));
            any = true;
        }
        if !any {
            text.push_str("No artifacts recorded.\n");
        }
        if let Some(evidence) = super::collection::truncated(db, attempt)? {
            text.push_str(&format!("{}\n{}\n", evidence.label(), evidence.note));
        }
        Ok(text)
    }

    pub fn step_group_count(&self, attempt: i64, reviews: bool) -> Result<usize> {
        let filter = step_group_filter(reviews);
        let sql = format!("SELECT count(*) FROM attempt_steps WHERE attempt_id=?1 AND {filter}");
        let count: i64 = self
            .db
            .connection()
            .query_row(&sql, [attempt], |r| r.get(0))?;
        Ok(count as usize)
    }

    pub fn browse_step_group(&self, attempt: i64, reviews: bool, index: usize) -> Result<String> {
        let db = self.db.connection();
        let filter = step_group_filter(reviews);
        let sql = format!(
            "SELECT id,ordinal,role || coalesce(' (' || (SELECT lens FROM lens_reviews WHERE step_id=attempt_steps.id) || ' lens)',''),state,coalesce(report,''),coalesce(command,''),exit_code,coalesce(failed_count,0) FROM attempt_steps WHERE attempt_id=?1 AND {filter} ORDER BY ordinal"
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt
            .query_map([attempt], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let label = if reviews {
            "Reviews"
        } else {
            "Failures and requested fixes"
        };
        if rows.is_empty() {
            return Ok(format!("{label}\nNo matching steps recorded."));
        }
        let selected = index.min(rows.len() - 1);
        let (id, ordinal, role, state, report, command, exit, failed) = &rows[selected];
        let mut text = format!(
            "{label} · {} / {}\nStep {ordinal} · {role} · {state}\n",
            selected + 1,
            rows.len()
        );
        if !command.is_empty() {
            text.push_str(&format!("Command: {command}\n"));
        }
        if let Some(exit) = exit {
            text.push_str(&format!("Exit code: {exit}\n"));
        }
        if *failed > 0 {
            text.push_str(&format!("Failed checks: {failed}\n"));
        }
        text.push_str(if report.trim().is_empty() {
            "No report recorded.\n"
        } else {
            report
        });
        text.push('\n');
        let mut criteria = db.prepare("SELECT criterion_ordinal,state,evidence FROM criterion_results WHERE step_id=?1 ORDER BY criterion_ordinal")?;
        for row in criteria.query_map([id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })? {
            let (number, state, evidence) = row?;
            text.push_str(&format!(
                "Criterion {number} · {state}: {}\n",
                evidence.unwrap_or_else(|| "No evidence recorded".into())
            ));
        }
        text.push_str("\nOther steps: ");
        text.push_str(
            &rows
                .iter()
                .enumerate()
                .map(|(i, (_, ordinal, role, state, ..))| {
                    format!(
                        "{}{} {role} {state}",
                        if i == selected { "*" } else { "" },
                        ordinal
                    )
                })
                .collect::<Vec<_>>()
                .join(" · "),
        );
        Ok(text)
    }

    pub fn browse_transcript(
        &self,
        attempt: i64,
        artifact: usize,
        page: usize,
        root: &std::path::Path,
    ) -> Result<String> {
        let db = self.db.connection();
        let mut stmt = db.prepare("SELECT name,relative_path,size_bytes,pruned_at_ms,pruning_requested_at_ms,media_type FROM artifacts WHERE attempt_id=?1 ORDER BY id")?;
        let artifacts = stmt
            .query_map([attempt], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut text = format!(
            "Supervisor check transcripts · {} artifact(s)\n",
            artifacts.len()
        );
        if artifacts.is_empty() {
            text.push_str("No transcript artifact recorded.\n");
            return Ok(text);
        }
        let index = artifact.min(artifacts.len() - 1);
        let (name, relative, size, pruned, pending, media_type) = &artifacts[index];
        text.push_str(&format!(
            "Artifact {} / {} · {name} · {size} bytes\n",
            index + 1,
            artifacts.len(),
        ));
        if pruned.is_some() {
            text.push_str("PRUNED: transcript content is no longer retained.\n");
            return Ok(text);
        }
        if !matches!(media_type.as_str(), "text/plain" | "application/json") {
            text.push_str("Binary artifact; open the retained file with a suitable viewer.\n");
            return Ok(text);
        }
        let Some(path) = retained_artifact_path(root, relative) else {
            text.push_str(if pending.is_some() {
                "PENDING CLEANUP: transcript file is absent; retry Storage cleanup.\n"
            } else {
                "MISSING: transcript file or safe path is absent.\n"
            });
            return Ok(text);
        };
        let Ok(mut file) = std::fs::File::open(&path) else {
            text.push_str("MISSING: transcript file is absent.\n");
            return Ok(text);
        };
        let actual = file.metadata()?.len();
        let start = utf8_boundary(&mut file, (page as u64).saturating_mul(8192).min(actual))?;
        let end = utf8_boundary(
            &mut file,
            ((page as u64).saturating_add(1))
                .saturating_mul(8192)
                .min(actual),
        )?;
        text.push_str(&format!(
            "Chunk {} / {}{}\n",
            page + 1,
            actual.max(1).div_ceil(8192),
            if actual != *size as u64 {
                " · SIZE MISMATCH"
            } else {
                ""
            }
        ));
        file.seek(std::io::SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(end.saturating_sub(start))
            .read_to_end(&mut bytes)?;
        if bytes.is_empty() {
            text.push_str("No content in this chunk.\n");
        }
        text.push_str(&String::from_utf8_lossy(&bytes));
        Ok(text)
    }

    pub fn open_text_artifact(&self, id: i64) -> Result<(super::Artifact, String)> {
        let db = self.db.connection();
        let row: Option<(super::Artifact, String)> = db.query_row(
            "SELECT f.id,f.name,f.media_type,f.size_bytes,f.checksum_sha256,f.source_tree,f.pruned_at_ms IS NOT NULL,f.relative_path FROM artifacts f JOIN attempts a ON a.id=f.attempt_id WHERE f.id=?1 AND a.project_id=?2",
            params![id, self.project_id],
            |r| Ok((super::Artifact { id:r.get(0)?, name:r.get(1)?, media_type:r.get(2)?, size_bytes:r.get(3)?, checksum_sha256:r.get(4)?, source_tree:r.get(5)?, pruned:r.get(6)? }, r.get(7)?)),
        ).optional()?;
        let (artifact, relative) = row.ok_or_else(|| {
            Error::Conflict(format!("Artifact #{id} does not exist in this project"))
        })?;
        require(!artifact.pruned, "Artifact was pruned by Storage retention")?;
        require(
            matches!(
                artifact.media_type.as_str(),
                "text/plain" | "application/json"
            ),
            "Artifact is binary; only text artifacts can be opened by the CLI",
        )?;
        let root = self.db.state_file("")?;
        let path = retained_artifact_path(&root, &relative)
            .ok_or_else(|| Error::Conflict("Artifact file is missing or unsafe".into()))?;
        let bytes = std::fs::read(path)?;
        require(
            bytes.len() as i64 == artifact.size_bytes,
            "Artifact size differs from its record",
        )?;
        let content = String::from_utf8(bytes)
            .map_err(|_| Error::Conflict("Artifact is not valid UTF-8".into()))?;
        Ok((artifact, content))
    }

    pub fn artifact_manifest(&self, attempt: i64, _root: &std::path::Path) -> Result<String> {
        let count: i64 = self.db.connection().query_row(
            "SELECT count(*) FROM artifacts WHERE attempt_id=?1",
            [attempt],
            |r| r.get(0),
        )?;
        let truncated = super::collection::truncated(self.db.connection(), attempt)?
            .map_or_else(String::new, |evidence| format!("\n{}", evidence.fact()));
        Ok(format!(
            "\nAttempt #{attempt}: {count} archived artifacts. Consult the evidence packet index by criterion and source tree.{truncated}"
        ))
    }
    /// Persisted waiting-attempt timing, read without changing the attempt or its guards.
    pub fn waiting_resume(&self, task: i64) -> Result<Option<WaitingResume>> {
        self.db
            .connection()
            .query_row(
                "SELECT a.resume_at_ms
             FROM attempts a JOIN current_tasks t ON t.latest_attempt_id=a.id
             WHERE t.project_id=?1 AND t.id=?2 AND a.state='waiting'",
                params![self.project_id, task],
                |row| {
                    Ok(WaitingResume {
                        resume_at_ms: row.get(0)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }
    /// Launch diagnostics are durable even when preflight stops before an attempt exists.
    pub fn record_launch_result(&mut self, task: i64, message: &str) -> Result<()> {
        record_launch_result(self.db.connection(), self.project_id, task, message)
    }

    pub(crate) fn record_startup_steps(&mut self, steps: &[(i64, String)]) -> Result<()> {
        if steps.is_empty() {
            return Ok(());
        }
        let task = self.current_id()?;
        let tx = self.db.connection_mut().transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO events(project_id,task_id,occurred_at_ms,kind,level,message)
                 VALUES (?1,?2,?3,'startup.step','info',?4)",
            )?;
            for (time, message) in steps {
                insert.execute(params![self.project_id, task, time, message])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn latest_launch_issue(&self, task: i64) -> Result<Option<String>> {
        latest_launch_issue(self.db.connection(), self.project_id, task)
    }
    pub fn failure_decisions(&self, task: i64) -> Result<String> {
        let mut evidence = String::new();
        let mut stmt = self.db.connection().prepare(
            "SELECT message FROM events WHERE project_id=?1 AND task_id=?2 AND kind IN ('remediation.repair','remediation.ask','observer.assessed','observer.repair_approved') ORDER BY id DESC LIMIT 10",
        )?;
        for message in stmt.query_map(params![self.project_id, task], |row| {
            row.get::<_, String>(0)
        })? {
            evidence.push_str(&format!("\nInteractive failure judgment:\n{}", message?));
        }
        Ok(evidence)
    }
    /// The remediator uses the structured review bundle, never raw output tails.
    pub fn attempt_evidence(
        &self,
        attempt: i64,
        _artifact_root: &std::path::Path,
    ) -> Result<String> {
        let (state, report): (String, Option<String>) = self.db.connection().query_row(
            "SELECT state,coalesce(report,outcome) FROM attempts WHERE id=?1 AND project_id=?2",
            params![attempt, self.project_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(format!(
            "Attempt #{attempt}: {state}. Last outcome (claim, see step reports for evidence): {}",
            report.unwrap_or_default()
        ))
    }
    /// Any task of this project, finished or not; never another project's task.
    pub fn task(&mut self, id: i64) -> Result<Option<Task>> {
        let tx = self.db.connection_mut().transaction()?;
        let task = tx
            .query_row(
                &format!(
                    "SELECT {} FROM task_details t WHERE project_id = ?1 AND id = ?3",
                    task_columns()
                ),
                params![self.project_id, REMEDIATOR_SCOPE, id],
                task_row,
            )
            .optional()?;
        let task = task.map(|task| complete_task(&tx, task)).transpose()?;
        tx.commit()?;
        Ok(task)
    }
    /// A pending task and its definitions, without attempt history or output.
    pub(crate) fn pending_for_readiness(&mut self, id: i64) -> Result<Option<Task>> {
        let tx = self.db.connection_mut().transaction()?;
        let task = tx
            .query_row(
                &format!(
                    "SELECT {} FROM current_tasks t WHERE project_id = ?1 AND id = ?3 AND status = 'ready'",
                    task_columns()
                ),
                params![self.project_id, REMEDIATOR_SCOPE, id],
                task_row,
            )
            .optional()?
            .map(|mut task| -> Result<_> {
                task.revisions = revisions(&tx, id)?;
                require(!task.revisions.is_empty(), "Stored task has no revision")?;
                Ok(task)
            })
            .transpose()?;
        tx.commit()?;
        Ok(task)
    }

    /// Cursor-based event reads for scripts; ascending IDs and an explicit bounded page.
    pub fn events_after(&self, after: i64, limit: i64) -> Result<Vec<Event>> {
        require(
            after >= 0 && (1..=1000).contains(&limit),
            "Invalid event cursor or limit",
        )?;
        let mut stmt = self.db.connection().prepare("SELECT id, task_id, attempt_id, occurred_at_ms, kind, level, message, workflow_key FROM events WHERE project_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3")?;
        Ok(stmt
            .query_map(params![self.project_id, after, limit], Event::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    /// A single read transaction keeps queue, revisions, history and events consistent.
    pub fn snapshot(&mut self) -> Result<Snapshot> {
        self.snapshot_with_logs(true)
    }

    /// The TUI keeps only the live pane's tail; its evidence browser loads older output on demand.
    pub fn snapshot_brief(&mut self) -> Result<Snapshot> {
        self.snapshot_with_logs(false)
    }

    fn snapshot_with_logs(&mut self, historical_logs: bool) -> Result<Snapshot> {
        // Read BEFORE the snapshot: a concurrent commit may cause an extra refresh, never a missed one.
        let version: i64 = self
            .db
            .connection()
            .query_row("PRAGMA data_version", [], |r| r.get(0))?;
        let tx = self.db.connection_mut().transaction()?;
        let mut queue = Vec::new();
        let mut history = Vec::new();
        {
            let current = super::overview::current_id(&tx, self.project_id)?;
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT {} FROM task_details t WHERE project_id = ?1 ORDER BY {TASK_ORDER}",
                task_columns()
            ))?;
            let rows = stmt.query_map(params![self.project_id, REMEDIATOR_SCOPE], task_row)?;
            for row in rows {
                let mut task = row?;
                let closed = task.closed_at_ms;
                task.revisions = revisions(&tx, task.id)?;
                require(
                    !task.revisions.is_empty(),
                    "Stored task has no revision; database needs repair",
                )?;
                let live_logs = current == Some(task.id);
                let live = live_logs.then_some(&mut self.live_output);
                task.attempts = attempts(&tx, task.id, historical_logs, live)?;
                task.apply_summaries(super::ops::summaries(&tx, task.id)?);
                task.brief = super::brief::latest(&tx, task.id)?;
                task.follow_ups = follow_ups(&tx, task.id)?;
                task.lifecycle_events = lifecycle_events(&tx, task.id)?;
                task.dependency_history = dependency_history(&tx, task.id)?;
                if closed.is_some() {
                    history.push(task);
                } else {
                    queue.push(task);
                }
            }
        }
        let events = {
            let mut stmt = tx.prepare(
                "SELECT id,task_id,attempt_id,occurred_at_ms,kind,level,message,workflow_key FROM events WHERE project_id = ?1
                 AND kind<>'startup.step'
                   AND kind NOT IN ('recovery.preparation_tree','workflow.delivery','workflow.recheck','workflow.publish') ORDER BY id DESC LIMIT 500",
            )?;
            stmt.query_map([self.project_id], Event::from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        // A marked completion moves the task to History and stops the session together.
        let session = super::session::read_session(&tx, self.project_id)?;
        let workflow_config = super::workflow::config(&tx, self.project_id)?;
        tx.commit()?;
        self.observed_data_version = version;
        Ok(Snapshot {
            session,
            workflow_config,
            queue,
            history,
            events,
        })
    }
}

pub(super) fn record_launch_result(
    db: &Connection,
    project: i64,
    task: i64,
    message: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO events(project_id,task_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,'launch',?4,?5)",
        params![project, task, now_ms(), if message.is_empty() { "info" } else { "error" }, if message.is_empty() { "Supervisor started" } else { message }],
    )?;
    Ok(())
}

pub(super) fn latest_launch_issue(
    db: &Connection,
    project: i64,
    task: i64,
) -> Result<Option<String>> {
    let event = db.query_row(
        "SELECT level,message FROM events WHERE project_id=?1 AND task_id=?2 AND kind='launch' ORDER BY id DESC LIMIT 1",
        params![project, task], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ).optional()?;
    Ok(event.and_then(|(level, message)| (level == "error").then_some(message)))
}

fn step_group_filter(reviews: bool) -> &'static str {
    if reviews {
        "role='review'"
    } else {
        "(state IN ('failed','interrupted','changes_requested') OR coalesce(failed_count,0)>0)"
    }
}

/// Move a nominal byte boundary backward to the start of a UTF-8 codepoint.
/// Adjacent chunks then meet without replacement characters or duplicated bytes.
fn utf8_boundary(file: &mut std::fs::File, mut position: u64) -> std::io::Result<u64> {
    let length = file.metadata()?.len();
    if position >= length {
        return Ok(length);
    }
    for _ in 0..3 {
        file.seek(std::io::SeekFrom::Start(position))?;
        let mut byte = [0];
        file.read_exact(&mut byte)?;
        if byte[0] & 0b1100_0000 != 0b1000_0000 {
            break;
        }
        position = position.saturating_sub(1);
    }
    Ok(position)
}

pub(super) fn retained_artifact_path(
    root: &std::path::Path,
    relative: &str,
) -> Option<std::path::PathBuf> {
    let relative = std::path::Path::new(relative);
    if relative
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let path = root.join(relative).canonicalize().ok()?;
    path.starts_with(&root).then_some(path)
}

pub(super) fn revisions(db: &Connection, task: i64) -> Result<Vec<Revision>> {
    read_revisions(db, task, "", [task])
}

pub(super) fn revision_at(db: &Connection, task: i64, revision: i64) -> Result<Revision> {
    read_revisions(db, task, " AND revision = ?2", params![task, revision])?
        .pop()
        .ok_or_else(|| Error::Conflict("Draft revision no longer exists".into()))
}

fn read_revisions(
    db: &Connection,
    task: i64,
    filter: &str,
    parameters: impl rusqlite::Params,
) -> Result<Vec<Revision>> {
    let mut stmt = db.prepare_cached(&format!("SELECT revision, lifecycle, title, goal, kind, attempt_limit, attempt_timeout_ms, coalesce(decided_by_kind, created_by_kind) || ': ' || coalesce(decided_by, created_by), stage_timeout_ms, check_runs FROM task_revisions WHERE task_id = ?1{filter} ORDER BY revision"))?;
    let mut revisions = stmt
        .query_map(parameters, |r| {
            Ok(Revision {
                number: r.get(0)?,
                lifecycle: r.get(1)?,
                actor: r.get(7)?,
                category: None,
                lenses: Vec::new(),
                preparation: None,
                reversal: None,
                definition: Definition {
                    title: r.get(2)?,
                    goal: r.get(3)?,
                    kind: Kind::parse(&r.get::<_, String>(4)?).unwrap_or(Kind::Human),
                    category: None,
                    lenses: None,
                    attempt_limit: r.get(5)?,
                    timeout_ms: r.get(6)?,
                    stage_timeout_ms: r.get(8)?,
                    check_runs: r.get(9)?,
                    criteria: Vec::new(),
                    executor: None,
                },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for revision in &mut revisions {
        revision.preparation = super::queue_review::Outcome::read(db, task, revision.number)?;
        revision.reversal = super::reversal::Record::read(db, task, revision.number)?;
        let pin = categories::pinned(db, task, revision.number, revision.definition.kind)?;
        revision.definition.category = pin.as_ref().map(|c| c.name.clone());
        revision.category = pin;
        revision.lenses = lenses::pinned(db, task, revision.number)?;
        revision.definition.lenses = Some(revision.lenses.iter().map(|l| l.name.clone()).collect());
        let mut criteria = db.prepare_cached("SELECT description FROM acceptance_criteria WHERE task_id = ?1 AND revision = ?2 ORDER BY ordinal")?;
        revision.definition.criteria = criteria
            .query_map(params![task, revision.number], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        revision.definition.executor = db
            .prepare_cached("SELECT provider, model, effort FROM revision_models WHERE task_id = ?1 AND revision = ?2 AND role = 'execution'")?
            .query_row(params![task, revision.number], |r| {
                Ok(ModelConfig {
                    provider: r.get(0)?,
                    model: r.get(1)?,
                    effort: r.get(2)?,
                })
            })
            .optional()?;
    }
    Ok(revisions)
}

/// Output rows the live pane shows: at least the last `LIVE_ROWS`, at most half as many again.
const LIVE_ROWS: usize = 2000;

/// The current attempt's recent output, kept between snapshots: a refresh reads only rows
/// appended since the last one, and the window is trimmed in steps, so a long-running attempt's
/// log is neither re-read nor shifted on every refresh.
#[derive(Default)]
pub(super) struct LiveOutput {
    attempt: i64,
    last_sequence: i64,
    rows: Vec<String>,
}
impl LiveOutput {
    fn read(&mut self, db: &Connection, attempt: i64) -> Result<Vec<String>> {
        let newest: i64 = db
            .prepare_cached(
                "SELECT coalesce(max(sequence),0) FROM attempt_output WHERE attempt_id=?1",
            )?
            .query_row([attempt], |r| r.get(0))?;
        // Another attempt, or its output was removed: start over from the stored rows.
        if self.attempt != attempt || newest < self.last_sequence {
            *self = Self {
                attempt,
                last_sequence: 0,
                rows: Vec::new(),
            };
            let mut recent = db.prepare_cached("SELECT sequence, content FROM (SELECT sequence, content FROM attempt_output WHERE attempt_id = ?1 ORDER BY sequence DESC LIMIT ?2) ORDER BY sequence")?;
            self.append(recent.query_map(params![attempt, LIVE_ROWS as i64], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?)?;
        } else if newest > self.last_sequence {
            let mut appended = db.prepare_cached("SELECT sequence, content FROM attempt_output WHERE attempt_id = ?1 AND sequence > ?2 ORDER BY sequence")?;
            self.append(
                appended.query_map(params![attempt, self.last_sequence], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?,
            )?;
        }
        Ok(self.rows.clone())
    }
    fn append(
        &mut self,
        rows: impl Iterator<Item = rusqlite::Result<(i64, String)>>,
    ) -> Result<()> {
        for row in rows {
            let (sequence, content) = row?;
            self.last_sequence = sequence;
            self.rows.push(content);
        }
        if self.rows.len() > LIVE_ROWS + LIVE_ROWS / 2 {
            self.rows.drain(..self.rows.len() - LIVE_ROWS);
        }
        Ok(())
    }
}

fn attempts(
    db: &Connection,
    task: i64,
    historical_logs: bool,
    mut live: Option<&mut LiveOutput>,
) -> Result<Vec<Attempt>> {
    let mut stmt = db.prepare_cached(&format!("SELECT a.id, a.revision, a.state, a.outcome, a.active_ms, a.wait_reason, a.resume_at_ms, (SELECT session_id FROM attempt_steps WHERE attempt_id = a.id AND role = 'execution' ORDER BY ordinal DESC LIMIT 1), (SELECT sum(cost_microusd) FROM model_calls WHERE step_id IN (SELECT id FROM attempt_steps WHERE attempt_id = a.id)), a.report, EXISTS(SELECT 1 FROM output_pruning WHERE attempt_id=a.id), a.failure_category, coalesce((SELECT size_bytes FROM output_pruning_progress WHERE attempt_id=a.id),0), coalesce((SELECT removed_records FROM output_pruning_progress WHERE attempt_id=a.id),0), a.observer_handoff, a.observer_blocker, {} FROM attempts a WHERE task_id = ?1 ORDER BY number", super::interventions::effort_columns("task_id=a.task_id AND attempt_id=a.id")))?;
    let mut attempts = stmt
        .query_map([task], |r| {
            Ok(Attempt {
                id: r.get(0)?,
                revision: r.get(1)?,
                state: r.get(2)?,
                outcome: r.get(3)?,
                failure_category: r.get(11)?,
                active_ms: r.get(4)?,
                waiting_ms: 0,
                owner: super::interventions::OwnerEffort {
                    interventions: r.get(16)?,
                    owner_wait_ms: r.get(17)?,
                },
                usage: Default::default(),
                role_usage: Vec::new(),
                wait_reason: r.get(5)?,
                resume_at_ms: r.get(6)?,
                session: r.get(7)?,
                cost_microusd: r.get(8)?,
                logs: Vec::new(),
                output_pruned: r.get(10)?,
                output_pruning_bytes: r.get(12)?,
                output_pruning_records: r.get(13)?,
                report: r
                    .get::<_, Option<String>>(9)?
                    .map(|report| super::progress::display_label(&report).into_owned()),
                repair: None,
                observer_handoff: r.get(14)?,
                observer_blocker: r.get(15)?,
                workflow: None,
                repair_rounds: Vec::new(),
                direction_calls: Vec::new(),
                worker_claim: None,
                summary: None,
                steps: Vec::new(),
                lens_reviews: Vec::new(),
                artifacts: Vec::new(),
                resource_pause: None,
                truncated_evidence: None,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let latest = attempts.last().map(|attempt| attempt.id);
    for attempt in &mut attempts {
        if Some(attempt.id) == latest && attempt.state == "running" {
            attempt.repair = super::progress::active_repair(db, attempt.id)?;
        }
        let mut artifact_query = db.prepare_cached("SELECT id,name,media_type,size_bytes,checksum_sha256,source_tree,pruned_at_ms IS NOT NULL FROM artifacts WHERE attempt_id=?1 ORDER BY id")?;
        attempt.artifacts = artifact_query
            .query_map([attempt.id], |r| {
                Ok(super::Artifact {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    media_type: r.get(2)?,
                    size_bytes: r.get(3)?,
                    checksum_sha256: r.get(4)?,
                    source_tree: r.get(5)?,
                    pruned: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        attempt.resource_pause = super::resource_limits::pause_of(db, attempt.id)?;
        attempt.truncated_evidence = super::collection::truncated(db, attempt.id)?;
        (attempt.usage, attempt.role_usage) = super::usage_report::attempt(db, attempt.id)?;
        attempt.cost_microusd = attempt.usage.cost_microusd;
        attempt.waiting_ms = waiting_time(db, attempt.id)?;
        // The live pane only follows the current attempt. Historical output is
        // fetched in bounded pages when its evidence browser is opened.
        let live = live.as_deref_mut().filter(|_| Some(attempt.id) == latest);
        attempt.repair_rounds = super::repair_round::read(db, attempt.id)?;
        attempt.direction_calls = super::direction::read(db, attempt.id)?;
        if !historical_logs {
            attempt.workflow = Some(super::workflow::read(
                db,
                attempt.id,
                &attempt.repair_rounds,
                attempt.direction_calls.last(),
            )?);
        }
        if historical_logs || live.is_some() {
            attempt.logs = match live {
                Some(live) => live.read(db, attempt.id)?,
                None => {
                    let mut output = db.prepare_cached("SELECT content FROM (SELECT sequence, content FROM attempt_output WHERE attempt_id = ?1 ORDER BY sequence DESC LIMIT ?2) ORDER BY sequence")?;
                    output
                        .query_map(params![attempt.id, LIVE_ROWS as i64], |r| r.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                }
            };
            if attempt.output_pruning_records > 0 {
                attempt.logs.push(format!("PARTIALLY PRUNED: {} stored output bytes were removed by retention; remaining records are shown.",attempt.output_pruning_bytes));
            } else if attempt.output_pruned {
                attempt
                    .logs
                    .push("PRUNED: stored output was removed by retention.".into());
            }
        }
        let mut steps = db.prepare_cached(
            "SELECT s.role, s.state, s.report, coalesce(s.check_name,c.name), s.passed_count, s.failed_count, s.ignored_count, s.provider, s.model, l.lens, s.check_report, s.ktask_version, s.prompt_hash
             FROM attempt_steps s LEFT JOIN project_checks c ON c.id=s.project_check_id
             LEFT JOIN lens_reviews l ON l.step_id=s.id
             WHERE s.attempt_id = ?1 ORDER BY s.ordinal",
        )?;
        attempt.steps = steps
            .query_map([attempt.id], |r| {
                let role: String = r.get(0)?;
                let state: String = r.get(1)?;
                let report_kind = match (role.as_str(), state.as_str()) {
                    ("execution", "succeeded") => "worker_claim",
                    ("execution", _) => "execution_failure",
                    ("check", _) => "supervisor_check",
                    ("review", _) => "review_verdict",
                    ("validation", _) => "validation_verdict",
                    _ => "remediation_decision",
                };
                Ok(Step {
                    role,
                    state,
                    report: r.get(2)?,
                    report_kind: report_kind.into(),
                    lens: r.get(9)?,
                    provider: r.get(7)?,
                    model: r.get(8)?,
                    check_name: r.get(3)?,
                    check_report: r
                        .get::<_, Option<String>>(10)?
                        .map(super::check_report::Report::decode)
                        .transpose()?,
                    counts: match r.get::<_, Option<i64>>(4)? {
                        Some(passed) => Some(CheckCounts {
                            passed,
                            failed: r.get(5)?,
                            ignored: r.get(6)?,
                        }),
                        None => None,
                    },
                    ktask_version: r.get(11)?,
                    prompt_hash: r.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        attempt.lens_reviews = lenses::reviews_of(db, attempt.id)?;
        attempt.worker_claim = attempt
            .steps
            .iter()
            .rev()
            .find(|step| {
                step.role == "execution" && step.state == "succeeded" && step.report.is_some()
            })
            .and_then(|step| step.report.clone());
    }
    Ok(attempts)
}

pub(super) fn waiting_time(db: &Connection, attempt: i64) -> Result<i64> {
    let finished: Option<i64> = db
        .prepare_cached("SELECT finished_at_ms FROM attempts WHERE id=?1")?
        .query_row([attempt], |r| r.get(0))?;
    let mut total: i64 = 0;
    let mut started: Option<i64> = None;
    let mut stmt = db.prepare_cached("SELECT occurred_at_ms,kind FROM events WHERE attempt_id=?1 AND kind IN ('attempt.waiting','attempt.paused','attempt.resumed','attempt.succeeded','attempt.failed','attempt.interrupted') ORDER BY id")?;
    for row in stmt.query_map([attempt], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })? {
        let (at, kind) = row?;
        match kind.as_str() {
            "attempt.waiting" | "attempt.paused" => {
                started.get_or_insert(at);
            }
            _ => {
                if let Some(start) = started.take() {
                    total = total.saturating_add(at.saturating_sub(start));
                }
            }
        }
    }
    if let Some(start) = started {
        total = total.saturating_add(finished.unwrap_or_else(now_ms).saturating_sub(start));
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::{LIVE_ROWS, LiveOutput};
    use rusqlite::{Connection, params};

    fn append(db: &Connection, attempt: i64, rows: std::ops::RangeInclusive<i64>) {
        for sequence in rows {
            db.execute(
                "INSERT INTO attempt_output VALUES (?1, ?2, 'stdout', 0, ?3)",
                params![attempt, sequence, format!("line {sequence}")],
            )
            .unwrap();
        }
    }

    #[test]
    fn live_output_reads_only_new_rows_and_trims_in_steps() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE attempt_output (attempt_id INTEGER, sequence INTEGER, stream TEXT,
             recorded_at_ms INTEGER, content TEXT, PRIMARY KEY (attempt_id, sequence))",
        )
        .unwrap();
        let mut live = LiveOutput::default();
        let total = (LIVE_ROWS * 2) as i64;
        append(&db, 1, 1..=total);
        let rows = live.read(&db, 1).unwrap();
        assert_eq!(rows.len(), LIVE_ROWS);
        assert_eq!(rows.last().unwrap(), &format!("line {total}"));

        // Appended rows extend the window without dropping old ones until it is half again
        // as long, then it is cut back to the newest LIVE_ROWS.
        append(&db, 1, total + 1..=total + 10);
        let rows = live.read(&db, 1).unwrap();
        assert_eq!(rows.len(), LIVE_ROWS + 10);
        assert_eq!(rows[0], format!("line {}", total - LIVE_ROWS as i64 + 1));
        let end = total + (LIVE_ROWS / 2) as i64 + 1;
        append(&db, 1, total + 11..=end);
        let rows = live.read(&db, 1).unwrap();
        assert_eq!(rows.len(), LIVE_ROWS);
        assert_eq!(rows.last().unwrap(), &format!("line {end}"));

        // A different attempt, or output removed by retention, starts over.
        append(&db, 2, 1..=3);
        assert_eq!(live.read(&db, 2).unwrap(), ["line 1", "line 2", "line 3"]);
        db.execute("DELETE FROM attempt_output WHERE attempt_id=2", [])
            .unwrap();
        assert!(live.read(&db, 2).unwrap().is_empty());
        append(&db, 2, 1..=1);
        assert_eq!(live.read(&db, 2).unwrap(), ["line 1"]);
    }
}
