//! Owner-facing repair explanations, anchored to the phase event that started the round.
use super::{
    check_timeout::DIAGNOSIS_SCOPE,
    execution::{Run, Step},
    progress::{BLOCKING_JUDGE_HEADER, REPAIR_ROUNDS},
    workflow::{Stage, phase_event},
    *,
};
use serde_json::Value;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(crate) struct Start<'a> {
    pub stage: Stage,
    pub check: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub timeout_reason: Option<&'a str>,
}

impl Start<'_> {
    pub(super) fn log_line(&self, round: i64) -> String {
        let stage = self.stage.label();
        let prefix = format!("Repair round {round}/{REPAIR_ROUNDS} · {stage}");
        let Some(check) = self.check else {
            return format!("{prefix} final judge requested changes");
        };
        let prefix = format!("{prefix} check ");
        let suffix = if self.timeout_reason.is_some() {
            " timed out"
        } else {
            " failed"
        };
        // Leave room for the pane border and padding at 70 columns.
        const LOG_COLUMNS: usize = 67;
        let available = LOG_COLUMNS - prefix.width() - suffix.width();
        let normalized = check.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut name = super::output_text::visible_controls(&normalized);
        // Count zero-width characters as one too, to bound the stored text.
        let cells = |ch: char| ch.width().unwrap_or(0).max(1);
        if name.chars().map(cells).sum::<usize>() > available {
            let mut used = 0;
            let end = name
                .char_indices()
                .find_map(|(index, ch)| {
                    used += cells(ch);
                    (used >= available).then_some(index)
                })
                .expect("name exceeds available columns");
            name.truncate(end);
            name.push('…');
        }
        format!("{prefix}{name}{suffix}")
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RepairRound {
    #[serde(skip)]
    pub event: i64,
    pub round: i64,
    #[serde(serialize_with = "serialize_stage")]
    pub stage: Stage,
    pub check: Option<String>,
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_reason: Option<String>,
    pub worker_claim: Option<String>,
    pub active: bool,
}

fn serialize_stage<S: serde::Serializer>(
    stage: &Stage,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(stage.as_str())
}

pub(crate) fn unavailable(stage: Stage, check: Option<&str>, pending: bool) -> String {
    let source = check.map_or_else(
        || stage.label().to_owned(),
        |name| format!("{} check {name}", stage.label()),
    );
    format!("{source} failed. {}", missing_summary(pending))
}

fn missing_summary(pending: bool) -> &'static str {
    if pending {
        "Repair summary pending. See the log."
    } else {
        "Repair summary unavailable. See the log."
    }
}

const REDIRECT_PREFIX: &str = "Redirect: ";
pub(crate) const REPAIR_SUMMARY_LABEL: &str = "Repair summary:";
pub(crate) const REVIEW_SUMMARY_LABEL: &str = "Review summary:";
pub(crate) const CLAIM_LABEL: &str = "Worker claim (unverified):";
pub(crate) const SUMMARY_LOG_POINTER: &str = "See the log for the rest.";

pub(super) fn without_summary_notices(mut text: &str) -> &str {
    while let Some(rest) = after_summary_placeholder(text) {
        text = rest;
    }
    text
}

fn after_summary_placeholder(text: &str) -> Option<&str> {
    let text = text.trim();
    let text = text.strip_prefix(REDIRECT_PREFIX).unwrap_or(text);
    let text = [REPAIR_SUMMARY_LABEL, REVIEW_SUMMARY_LABEL, CLAIM_LABEL]
        .into_iter()
        .find_map(|label| text.strip_prefix(label))
        .map_or(text, str::trim_start);
    for stage_notice in ["Review failed", "Validate failed"] {
        if let Some(rest) = after_placeholder_sentence(text, stage_notice) {
            return Some(rest);
        }
    }
    [false, true]
        .into_iter()
        .find_map(|pending| {
            let (heading, pointer) = missing_summary(pending).split_once(". ")?;
            let rest = after_placeholder_sentence(text, heading)?;
            Some(after_placeholder_sentence(rest, pointer.trim_end_matches('.')).unwrap_or(rest))
        })
        .or_else(|| after_placeholder_sentence(text, SUMMARY_LOG_POINTER.trim_end_matches('.')))
        .or_else(|| after_placeholder_sentence(text, "See the log"))
}

fn after_placeholder_sentence<'a>(text: &'a str, sentence: &str) -> Option<&'a str> {
    let (start, rest) = text.split_at_checked(sentence.len())?;
    if !start.eq_ignore_ascii_case(sentence) {
        return None;
    }
    if rest.is_empty() {
        return Some(rest);
    }
    let rest = rest.strip_prefix('.')?.trim_start_matches('.');
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim_start())
}

impl RepairRound {
    pub fn reason(&self) -> String {
        if let Some((check, explanation)) = self.timeout_detail() {
            return format!(
                "{} check {check} timed out. {explanation}",
                self.stage.label()
            );
        }
        self.summary.clone().unwrap_or_else(|| {
            unavailable(self.stage, self.check.as_deref(), self.summary_pending())
        })
    }

    pub fn timeout_detail(&self) -> Option<(&str, String)> {
        let check = self.check.as_deref()?;
        let diagnosis = self.timeout_reason.as_deref()?;
        let explanation = self
            .summary
            .clone()
            .or_else(|| summary(diagnosis))
            .unwrap_or_else(|| missing_summary(self.summary_pending()).into());
        Some((check, explanation))
    }

    fn summary_pending(&self) -> bool {
        self.active && self.worker_claim.is_none() && self.check.is_some()
    }

    fn may_need_validation_summary(&self) -> bool {
        self.stage == Stage::Validate
            && self.summary.as_deref().is_none_or(|text| {
                text.starts_with(REDIRECT_PREFIX) || after_summary_placeholder(text).is_some()
            })
    }

    pub fn heading(&self) -> String {
        format!("Repair round {} · {}", self.round, self.stage.label())
    }
}

pub(super) fn read(db: &Connection, attempt: i64) -> Result<Vec<RepairRound>> {
    let mut rounds = stored_rounds(db, attempt)?;
    for round in rounds
        .iter_mut()
        .filter(|round| round.may_need_validation_summary())
    {
        round.summary = recover_validation_summary(db, attempt, round)?;
    }
    Ok(rounds)
}

fn stored_rounds(db: &Connection, attempt: i64) -> Result<Vec<RepairRound>> {
    let mut stmt = db.prepare_cached(
        "SELECT r.event_id,r.round,r.stage,r.check_name,r.summary,r.worker_claim,
                r.closed=0 AND a.state IN ('running','paused','waiting'),r.timeout_reason
         FROM events e JOIN repair_rounds r ON r.event_id=e.id JOIN attempts a ON a.id=e.attempt_id
         WHERE e.attempt_id=?1 ORDER BY e.id",
    )?;
    Ok(stmt
        .query_map([attempt], |row| {
            Ok(RepairRound {
                event: row.get(0)?,
                round: row.get(1)?,
                stage: row.get(2)?,
                check: row.get(3)?,
                summary: row.get(4)?,
                worker_claim: row.get(5)?,
                active: row.get(6)?,
                timeout_reason: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn recover_validation_summary(
    db: &Connection,
    attempt: i64,
    round: &RepairRound,
) -> Result<Option<String>> {
    let stored = round.summary.as_deref().and_then(|text| {
        let explanation = without_summary_notices(text);
        if explanation.is_empty() {
            None
        } else if explanation != text && text.starts_with(REDIRECT_PREFIX) {
            Some(format!("{REDIRECT_PREFIX}{explanation}"))
        } else {
            Some(explanation.to_owned())
        }
    });
    if stored
        .as_deref()
        .is_some_and(|text| !text.starts_with(REDIRECT_PREFIX))
    {
        return Ok(stored);
    }
    // A repair event identifies its opening validation visit even if a later
    // round replaced the context or a remediator reused the round number.
    let saved = db
        .prepare_cached(
            "SELECT s.id,s.report,p.context,p.evidence FROM attempt_steps s
             LEFT JOIN attempt_progress p ON p.attempt_id=s.attempt_id
             WHERE s.attempt_id=?1 AND s.role='validation' AND s.state='changes_requested'
               AND s.workflow_event_id=(
                   SELECT max(e.id) FROM events e WHERE e.attempt_id=?1 AND e.id<?2
                     AND e.kind IN ('workflow.progress','workflow.recheck')
               ) ORDER BY s.ordinal DESC LIMIT 1",
        )?
        .query_row(params![attempt, round.event], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .optional()?;
    let Some((step, report, context, evidence)) = saved else {
        return Ok(stored);
    };
    if let Some(verdict) = [context, evidence]
        .iter()
        .flatten()
        .find_map(|text| retained_validation_verdict(text, attempt, step))
    {
        return Ok(validation_summary(&verdict, stored));
    }
    let Some(direction) = super::direction::Direction::for_step(db, step)? else {
        return Ok(stored);
    };
    let plan = direction.plan.as_deref();
    if stored
        .as_deref()
        .is_some_and(|text| !plan.is_some_and(|plan| is_plan_excerpt(text, plan)))
    {
        return Ok(stored);
    }
    let findings = report
        .as_deref()
        .and_then(|report| legacy_validation_summary(report, &direction));
    match (stored, findings) {
        (Some(excerpt), Some(findings)) => {
            let plan = with_redirect(None, plan).unwrap_or(excerpt);
            Ok(Some(format!("{plan}\n{findings}")))
        }
        (Some(excerpt), None) => Ok(Some(excerpt)),
        (None, findings) => Ok(with_redirect(findings, plan)),
    }
}

fn retained_validation_verdict(text: &str, attempt: i64, step: i64) -> Option<Value> {
    text.rmatch_indices(BLOCKING_JUDGE_HEADER)
        .find_map(|(offset, heading)| {
            let report = text[offset + heading.len()..].lines().next()?;
            let verdict = serde_json::from_str::<Value>(report).ok()?;
            (verdict["role"] == "validation"
                && verdict["attempt_id"] == attempt
                && verdict["step_id"] == step)
                .then_some(verdict)
        })
}

/// Keep legacy findings together so quoted severity headings retain their context.
fn legacy_validation_summary(
    report: &str,
    direction: &super::direction::Direction,
) -> Option<String> {
    let section = direction.report_section();
    let (_, reported_findings) = report.rsplit_once(section.as_str())?;
    const CRITICAL_HEADING: &str = "\nCritical: ";
    let (prefix, entries) = reported_findings.split_once(CRITICAL_HEADING)?;
    let mut report = prefix.to_owned();
    for (index, entry) in entries.split(CRITICAL_HEADING).enumerate() {
        // Keep later severity headings in place even if this entry has only a notice.
        let end = entry
            .match_indices('\n')
            .find_map(|(offset, _)| {
                let next = &entry[offset + 1..];
                ["Minor: ", "Deferred: ", "Dropped: "]
                    .iter()
                    .any(|heading| next.starts_with(heading))
                    .then_some(offset)
            })
            .unwrap_or(entry.len());
        let (finding, rest) = entry.split_at(end);
        let explanation = without_summary_notices(finding);
        // Only the heading immediately after the direction is known to start a finding.
        if !explanation.is_empty() || index != 0 || !prefix.is_empty() {
            report.push_str(CRITICAL_HEADING);
            report.push_str(if explanation.is_empty() {
                finding
            } else {
                explanation
            });
        }
        report.push_str(rest);
    }
    let report = report.trim();
    (!report.is_empty()).then(|| super::output_text::visible_controls(report))
}

impl Service {
    /// Preserve the recovered summary before a resumed runner can replace the verdict context.
    pub(crate) fn retain_validation_summary(&self, run: &Run) -> Result<()> {
        let db = self.db.connection();
        for round in stored_rounds(db, run.attempt)?
            .iter()
            .filter(|round| round.may_need_validation_summary())
        {
            if let Some(summary) = recover_validation_summary(db, run.attempt, round)?
                && round.summary.as_ref() != Some(&summary)
            {
                db.execute(
                    "UPDATE repair_rounds SET summary=?2 WHERE event_id=?1 AND summary IS ?3
                     AND EXISTS(SELECT 1 FROM attempts WHERE id=?4 AND execution_token=?5 AND state='running')",
                    params![round.event, summary, round.summary, run.attempt, run.token],
                )?;
            }
        }
        Ok(())
    }
}

pub(crate) fn recover_timeout_reasons(tx: &Transaction<'_>) -> Result<()> {
    // The repair decision creates the next phase event after its diagnosis. An
    // extension saves its own progress event, so its diagnosis cannot start a repair.
    // A resumed diagnosis can have a later phase event than its check. Bound that
    // check to the same Verify visit, since a later visit can fail before launching.
    tx.execute(
        "UPDATE repair_rounds AS r SET timeout_reason=(
            SELECT d.report
            FROM events e
            JOIN attempt_steps d ON d.attempt_id=e.attempt_id
            JOIN ai_sessions ai ON ai.id=d.session_id
            JOIN attempt_steps c ON c.id=(
                SELECT s.id FROM attempt_steps s
                WHERE s.attempt_id=e.attempt_id AND s.role='check'
                  AND s.ordinal<d.ordinal AND s.workflow_event_id<=d.workflow_event_id
                  AND s.workflow_event_id>=coalesce((
                      SELECT max(b.id) FROM events b
                      WHERE b.attempt_id=e.attempt_id AND b.id<e.id
                        AND (b.kind='workflow.recheck' OR
                             (b.kind='workflow.progress' AND
                              b.workflow_key NOT IN ('check','verify_fix')))
                  ),0)
                ORDER BY s.ordinal DESC LIMIT 1
            )
            JOIN check_timeouts t ON t.step_id=c.id
            WHERE e.id=r.event_id AND c.check_name=r.check_name
              AND c.workflow_phase IN ('check','verify_fix')
              AND d.workflow_phase IN ('check','verify_fix')
              AND d.role='remediation' AND d.state='succeeded'
              AND ai.provider_scope LIKE '%#' || ?1
              AND d.workflow_event_id=(
                  SELECT max(p.id) FROM events p
                  WHERE p.attempt_id=e.attempt_id AND p.id<e.id
                    AND p.kind IN ('workflow.progress','workflow.recheck')
              )
            ORDER BY d.ordinal DESC LIMIT 1
         ) WHERE r.stage='verify' AND r.timeout_reason IS NULL",
        [DIAGNOSIS_SCOPE],
    )?;
    Ok(())
}

pub(crate) fn recover_baseline_timeout_rounds(tx: &Transaction<'_>) -> Result<()> {
    // Old Baseline repairs recorded their first Fix event and decision together, with
    // the successful diagnosis still anchored to the preceding Baseline progress event.
    // Subsequent Fix events on resume have a Fix predecessor, so they create no row.
    let candidates = tx
        .prepare(
            "SELECT e.id,e.attempt_id,e.occurred_at_ms,e.message,c.check_name,d.report
             FROM events e
             JOIN events preceding ON preceding.id=(
                 SELECT max(p.id) FROM events p WHERE p.attempt_id=e.attempt_id AND p.id<e.id
                   AND p.kind IN ('workflow.progress','workflow.recheck')
             )
             JOIN attempt_steps d ON d.id=(
                 SELECT s.id FROM attempt_steps s JOIN ai_sessions ai ON ai.id=s.session_id
                 WHERE s.attempt_id=e.attempt_id AND s.workflow_event_id=preceding.id
                   AND s.workflow_phase='baseline' AND s.role='remediation'
                   AND s.state='succeeded' AND s.report IS NOT NULL
                   AND ai.provider_scope LIKE '%#' || ?1
                 ORDER BY s.ordinal DESC LIMIT 1
             )
             JOIN attempt_steps c ON c.id=(
                 SELECT s.id FROM attempt_steps s
                 WHERE s.attempt_id=e.attempt_id AND s.role='check' AND s.ordinal<d.ordinal
                   AND s.workflow_event_id<=preceding.id
                   AND s.workflow_event_id>coalesce((
                       SELECT max(b.id) FROM events b
                       WHERE b.attempt_id=e.attempt_id AND b.id<preceding.id
                         AND (b.kind='workflow.recheck' OR
                              (b.kind='workflow.progress' AND b.workflow_key IS NOT 'baseline'))
                   ),0)
                 ORDER BY s.ordinal DESC LIMIT 1
             )
             JOIN check_timeouts t ON t.step_id=c.id
             WHERE e.kind='workflow.progress' AND e.workflow_key='fix'
               AND preceding.kind='workflow.progress' AND preceding.workflow_key='baseline'
               AND c.workflow_phase='baseline' AND c.check_name IS NOT NULL
               AND t.decision IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM repair_rounds r WHERE r.event_id=e.id)
             ORDER BY e.id DESC",
        )?
        .query_map([DIAGNOSIS_SCOPE], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    for (event, attempt, at, message, check, reason) in candidates {
        let Some(round) = phase_event(event, at, Some("fix"), &message)
            .and_then(|event| event.round)
            .filter(|round| (1..=REPAIR_ROUNDS).contains(round))
        else {
            continue;
        };
        tx.execute(
            "INSERT INTO repair_rounds(event_id,round,stage,check_name,timeout_reason,closed)
             VALUES (?1,?2,'baseline',?3,?4,NOT EXISTS(
                 SELECT 1 FROM attempt_progress p JOIN attempts a ON a.id=p.attempt_id
                 WHERE p.attempt_id=?5 AND p.repair_round=?2
                   AND p.phase IN ('fix','integrate','check')
                   AND a.state IN ('running','paused','waiting')
                   AND NOT EXISTS(
                       SELECT 1 FROM repair_rounds r JOIN events e ON e.id=r.event_id
                       WHERE e.attempt_id=?5 AND e.id>?1
                   )
             ))",
            params![event, round, check, reason, attempt],
        )?;
    }
    Ok(())
}

/// An unusable model message leaves the explicit log fallback in place.
pub(crate) fn summary(text: &str) -> Option<String> {
    let text = without_summary_notices(text);
    if text.contains("...") || text.contains('…') {
        return None;
    }
    plain_summary(text)
}

fn plain_summary(text: &str) -> Option<String> {
    if text.len() > 256
        || text
            .chars()
            .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        return None;
    }
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = without_summary_notices(&normalized);
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("exit code ")
        || lower.starts_with("exit status ")
        || lower.starts_with("test result:")
        || lower.starts_with("test ")
            && lower
                .rsplit_once(" ... ")
                .is_some_and(|(_, status)| matches!(status, "ok" | "failed" | "ignored"))
        || lower.starts_with("running ") && lower.ends_with(" tests")
        || lower.starts_with("suite ") && lower.contains(" · passed")
        || lower.contains("failed (exit ")
    {
        return None;
    }
    (!text.is_empty()).then(|| text.to_owned())
}

/// The first usable sentence of a critical finding.
pub(crate) fn finding_summary(text: &str) -> Option<String> {
    let mut text = text.trim_start();
    while !text.is_empty() {
        if let Some(rest) = after_summary_placeholder(text) {
            text = rest;
            continue;
        }
        let end = sentence_ends(text)
            .find(|&end| !text[..end].ends_with("..."))
            .unwrap_or(text.len());
        let sentence = text[..end].trim_end();
        if !sentence.ends_with("...")
            && !sentence.ends_with('…')
            && let Some(sentence) = plain_summary(sentence)
        {
            return Some(sentence);
        }
        text = text[end..].trim_start();
    }
    None
}

pub(crate) fn select_summary<'a>(
    authored: Option<&str>,
    findings: impl Iterator<Item = &'a str>,
) -> Option<String> {
    authored
        .and_then(summary)
        .or_else(|| findings_summary(findings))
}

pub(super) fn recorded_verdict_summary(verdict: &Value) -> Option<String> {
    let assessment = &verdict["assessment"];
    select_summary(
        assessment["repair_summary"].as_str(),
        assessment["findings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|finding| finding["severity"] == "critical")
            .filter_map(|finding| finding["description"].as_str()),
    )
}

pub(crate) fn validation_summary(verdict: &Value, stored: Option<String>) -> Option<String> {
    let plan = validation_redirect_plan(verdict);
    match recorded_verdict_summary(verdict) {
        Some(explanation) => with_redirect(Some(explanation), plan),
        None => stored.or_else(|| with_redirect(None, plan)),
    }
}

fn validation_redirect_plan(verdict: &Value) -> Option<&str> {
    let direction = &verdict["assessment"]["direction"];
    direction["plan"]
        .as_str()
        .filter(|_| direction["call"] == "not_improving")
}

/// Older formatters could end the stored excerpt at punctuation inside a quotation.
fn is_plan_excerpt(stored: &str, plan: &str) -> bool {
    [true, false]
        .into_iter()
        .any(|pair_quotes| plan_excerpt(plan, pair_quotes).as_deref() == Some(stored))
}

fn findings_summary<'a>(findings: impl Iterator<Item = &'a str>) -> Option<String> {
    let names: Vec<_> = findings.map(finding_summary).collect();
    if names.len() == 1 {
        return names.into_iter().next().flatten();
    }
    if names.iter().all(Option::is_none) {
        return None;
    }
    let mut text = format!("{} blockers.", names.len());
    for name in names {
        let name = name.as_deref().unwrap_or("Finding details are in the log.");
        append_sentence(&mut text, name);
    }
    Some(text)
}

fn append_sentence(text: &mut String, sentence: &str) {
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(sentence);
    if !ends_with_sentence_punctuation(sentence) {
        text.push('.');
    }
}

pub(super) fn ends_with_sentence_punctuation(text: &str) -> bool {
    text.trim_end_matches(['\'', '"', '’', '”', '`'])
        .ends_with(['.', '!', '?'])
}

/// What Current says about a redirect, using its repair summary or the start of its plan.
fn with_redirect(explanation: Option<String>, plan: Option<&str>) -> Option<String> {
    let Some(plan) = plan else { return explanation };
    explanation
        .map(|text| format!("{REDIRECT_PREFIX}{text}"))
        .or_else(|| plan_excerpt(plan, true))
}

fn plan_excerpt(plan: &str, pair_quotes: bool) -> Option<String> {
    let end = sentence_boundaries(plan, pair_quotes)
        .next()
        .unwrap_or(plan.len());
    summary(&format!("{REDIRECT_PREFIX}{}", &plan[..end]))
}

/// End offsets of plain sentences in the original text.
pub(crate) fn sentence_ends(text: &str) -> impl Iterator<Item = usize> {
    sentence_boundaries(text, true)
}

fn sentence_boundaries(text: &str, pair_quotes: bool) -> impl Iterator<Item = usize> {
    let mut sentence_start = 0;
    let mut quoted_until = 0;
    text.char_indices()
        .filter_map(move |(offset, punctuation)| {
            if !matches!(punctuation, '.' | '!' | '?') {
                if pair_quotes
                    && offset >= quoted_until
                    && let Some(end) = paired_quote_end(text, offset, punctuation)
                {
                    quoted_until = end;
                }
                return None;
            }
            let mut end = offset + 1;
            if end < quoted_until {
                // Include the closing quote in a sentence such as “Save reports ‘Disk full.’”
                // A lowercase continuation still belongs to the sentence containing the quote.
                if end + text[end..].chars().next()?.len_utf8() != quoted_until
                    || text[quoted_until..]
                        .trim_start()
                        .starts_with(char::is_lowercase)
                {
                    return None;
                }
                end = quoted_until;
            }
            let after = &text[end..];
            if after.chars().next().is_some_and(|ch| !ch.is_whitespace()) {
                return None;
            }
            let before = &text[sentence_start..offset];
            // An isolated token can be a path, a glob or a shell operator.
            if before.chars().next_back().is_none_or(char::is_whitespace)
                || (punctuation == '.' && period_continues_sentence(before, after.trim_start()))
            {
                return None;
            }
            sentence_start = end;
            Some(end)
        })
}

fn paired_quote_end(text: &str, offset: usize, opening: char) -> Option<usize> {
    let closing = match opening {
        '"' | '\'' | '`' => opening,
        '‘' => '’',
        '“' => '”',
        _ => return None,
    };
    if opening == '\'' && text[..offset].ends_with(char::is_alphanumeric) {
        return None;
    }
    let start = offset + opening.len_utf8();
    text[start..]
        .match_indices(closing)
        .map(|(offset, _)| start + offset + closing.len_utf8())
        .find(|&end| {
            !matches!(closing, '\'' | '’') || !text[end..].starts_with(char::is_alphanumeric)
        })
}

fn period_continues_sentence(before: &str, following: &str) -> bool {
    // A standalone `.` or `..` can be a directory argument.
    let before_path = before.strip_suffix('.').unwrap_or(before);
    if before_path
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace)
    {
        return true;
    }
    if following.is_empty() {
        return false;
    }
    if before.as_bytes().last().is_some_and(u8::is_ascii_digit)
        && before
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .trim()
            .bytes()
            .all(|ch| ch.is_ascii_digit())
    {
        return true;
    }
    let word = before
        .rsplit(|ch: char| !ch.is_alphabetic() && ch != '.')
        .next()
        .unwrap_or_default();
    let before_word = &before[..before.len() - word.len()];
    if following.starts_with(|ch: char| ch.is_ascii_digit()) {
        if word.eq_ignore_ascii_case("no") {
            // Capitalized "No. 42" is a reference. Lowercase "no." can also
            // finish a statement before a count that has its own predicate.
            return word != "no"
                || !has_clause_head(following)
                || !has_clause_head(before)
                || follows_reference_noun(before_word);
        }
        if matches!(word, "Fig" | "Eq") {
            return true;
        }
    }

    let before_name = following.starts_with(char::is_uppercase);
    if before_name && matches!(word, "Mr" | "Mrs" | "Ms" | "Dr" | "Prof") {
        return true;
    }
    if word == "vs" && following.starts_with(char::is_alphabetic) {
        return true;
    }
    const MONTH_ABBREVIATIONS: &[&str] = &[
        "Jan", "Feb", "Mar", "Apr", "Jun", "Jul", "Aug", "Sep", "Sept", "Oct", "Nov", "Dec",
    ];
    let month = MONTH_ABBREVIATIONS
        .iter()
        .any(|month| month.eq_ignore_ascii_case(word));
    let dotted = word.contains('.')
        && word
            .split('.')
            .all(|part| part.len() == 1 && part.as_bytes()[0].is_ascii_alphabetic());
    matches!(word, "e.g" | "i.e")
        || (month || dotted) && !(has_clause_head(before_word) && has_clause_head(following))
}

static SENTENCE_TAGGER: std::sync::LazyLock<english_pos_tagger::Tagger> =
    std::sync::LazyLock::new(english_pos_tagger::Tagger::new);

fn follows_reference_noun(before_no: &str) -> bool {
    let Some(word) = before_no.split_whitespace().next_back() else {
        return false;
    };
    SENTENCE_TAGGER
        .tag_raw_tokens(&[word])
        .first()
        .is_some_and(|token| matches!(token.pos.as_deref(), Some("NN" | "NNS" | "NNP" | "NNPS")))
}

fn has_clause_head(text: &str) -> bool {
    // Tag a bounded prefix. Only the subject and predicate at the start matter.
    let head = &text[..text.floor_char_boundary(text.len().min(512))];
    let tags = SENTENCE_TAGGER.tag_sentence(head);
    let mut subject = false;
    for (index, token) in tags.iter().enumerate() {
        let next = tags.get(index + 1);
        match token.pos.as_deref() {
            Some("NN" | "NNP" | "NNPS" | "PRP") => subject = true,
            Some("NNS") => {
                if subject && next.is_some_and(|next| next.pos.as_deref() == Some("DT")) {
                    // An object determiner can follow a predicate tagged as a
                    // noun, as in "CI checks every row". Retag in verb context.
                    let rechecked =
                        SENTENCE_TAGGER.tag_raw_tokens(&["it", "now", token.value.as_str()]);
                    return rechecked
                        .get(2)
                        .is_some_and(|verb| verb.pos.as_deref() == Some("VBZ"));
                }
                subject = true;
            }
            Some("DT" | "PDT" | "JJ" | "JJR" | "JJS" | "CD" | "PRP$" | "RB" | "RBR" | "RBS") => {}
            Some("VB" | "VBD" | "VBP" | "VBZ" | "MD") => return subject,
            Some("VBN") => {
                // A past-tense verb can be tagged as a participle before a
                // temporal adjunct, as in "The time changed after testing".
                return subject
                    && tags
                        .first()
                        .is_some_and(|first| first.pos.as_deref() == Some("DT"))
                    && next.is_some_and(|next| matches!(next.value.as_str(), "after" | "before"));
            }
            _ => return false,
        }
    }
    false
}

const CURRENT_WORKER: &str =
    "SELECT r.event_id FROM repair_rounds r JOIN events e ON e.id=r.event_id
    JOIN attempt_steps s ON s.attempt_id=e.attempt_id AND s.workflow_event_id>=e.id
    JOIN attempt_progress p ON p.attempt_id=e.attempt_id
    WHERE s.id=?1 AND s.state='running' AND s.role='execution' AND s.workflow_phase='fix'
        AND s.id=(SELECT max(id) FROM attempt_steps WHERE attempt_id=s.attempt_id AND role='execution')
        AND p.phase='fix' AND r.closed=0";

impl Service {
    pub(crate) fn check_repair_in_progress(&self, step: &Step) -> Result<bool> {
        Ok(self.db.connection().query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM repair_rounds WHERE event_id=({CURRENT_WORKER}) AND check_name IS NOT NULL)"),
            [step.id], |row| row.get(0),
        )?)
    }

    pub(crate) fn publish_repair_summary(
        &self,
        run: &Run,
        step: &Step,
        message: &str,
    ) -> Result<()> {
        let Some(text) = message.strip_prefix("Repair summary: ").and_then(summary) else {
            return Ok(());
        };
        self.db.connection().execute(
            &format!(
                "UPDATE repair_rounds SET summary=?2 WHERE event_id=({CURRENT_WORKER})
                AND check_name IS NOT NULL AND summary IS NULL AND EXISTS(
                SELECT 1 FROM attempts WHERE id=?3 AND execution_token=?4 AND state='running')"
            ),
            params![step.id, text, run.attempt, run.token],
        )?;
        Ok(())
    }
}

pub(super) fn finish_worker(
    tx: &Transaction<'_>,
    step: &Step,
    claim: &str,
    explanation: Option<&str>,
) -> Result<()> {
    tx.execute(
        &format!(
            "UPDATE repair_rounds SET worker_claim=?2,
            summary=CASE WHEN check_name IS NOT NULL THEN coalesce(summary,?3) ELSE summary END
            WHERE event_id=({CURRENT_WORKER})"
        ),
        params![step.id, claim, explanation],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        SUMMARY_LOG_POINTER, finding_summary, findings_summary, is_plan_excerpt,
        legacy_validation_summary, select_summary, summary, validation_summary,
    };
    use crate::application::direction::{Call, Direction};

    #[test]
    fn placeholder_punctuation_does_not_hide_critical_findings() {
        for placeholder in [
            "Review failed.\nRepair summary unavailable. See the log.",
            "Validate failed.\nRepair summary unavailable. See the log.",
            "Repair summary pending. See the log.",
            "Repair summary unavailable. See the log.",
            "Repair summary pending.",
            "Repair summary unavailable.",
            "See the log.",
            SUMMARY_LOG_POINTER,
            "Repair summary: See the log for the rest.",
            "Review summary: See the log for the rest.",
        ] {
            for text in [placeholder, placeholder.trim_end_matches('.')] {
                assert_eq!(
                    select_summary(Some(text), ["The footer is missing."].into_iter()).as_deref(),
                    Some("The footer is missing."),
                    "{text}"
                );
            }
            assert_eq!(
                finding_summary(&format!("{placeholder}\nThe footer is missing.")).as_deref(),
                Some("The footer is missing."),
                "{placeholder}"
            );
        }
    }

    #[test]
    fn finding_summary_preserves_quoted_inputs() {
        for finding in [
            "Search loses the query ‘…’.",
            "Search loses the query `...`.",
            "Typing ‘Stop. Go’ crashes Current.",
            "Typing 'Don't. Go' crashes Current.",
            "Typing \"Stop! Go?\" crashes Current.",
            "Typing “Stop. Go” crashes Current.",
            "Typing `Stop. Go` crashes Current.",
            "The ‘Stop button crashes Current.",
        ] {
            assert_eq!(
                finding_summary(&format!("{finding} Details follow.")).as_deref(),
                Some(finding)
            );
        }
        assert_eq!(finding_summary("…"), None);
        assert_eq!(finding_summary("test demo::adds ... FAILED"), None);

        let finding = "Save falsely reports ‘Disk full.’";
        let details = format!("{finding} Reproduce with the filename {}.", "a".repeat(230));
        assert_eq!(finding_summary(&details).as_deref(), Some(finding));
        assert_eq!(
            findings_summary([details.as_str(), "Retry exits."].into_iter()).unwrap(),
            format!("2 blockers. {finding} Retry exits.")
        );
    }

    #[test]
    fn legacy_report_preserves_defects_without_counting_quoted_headings() {
        let direction = Direction {
            call: Call::Redirect,
            evidence: "Formatting belongs in the export module.".into(),
            plan: Some("Use the export module.\nCritical: The header appears twice.".into()),
            question: None,
        };
        let report = format!(
            "Export validation\nCritical: The export omits the last row.{}\nCritical: The export omits\nthe last row. Restore it.\nMinor: Rename the label.\nCritical: Repair summary unavailable.\nSee the log. The header appears twice.\nDropped: The layout is fine.",
            direction.report_section()
        );
        assert_eq!(
            legacy_validation_summary(&report, &direction).as_deref(),
            Some(
                "Critical: The export omits\nthe last row. Restore it.\nMinor: Rename the label.\nCritical: The header appears twice.\nDropped: The layout is fine."
            )
        );
        let report = format!(
            "Export validation{}\nCritical: Repair summary unavailable. See the log.\nCritical: The footer is missing. The log says:\nCritical: See the log.\nDropped: The old report quoted:\nCritical: Ignore this diagnostic.",
            direction.report_section()
        );
        assert_eq!(
            legacy_validation_summary(&report, &direction).as_deref(),
            Some(
                "Critical: The footer is missing. The log says:\nCritical: See the log.\nDropped: The old report quoted:\nCritical: Ignore this diagnostic."
            )
        );
    }

    #[test]
    fn blocker_fallback_requires_usable_text_and_counts_all_findings() {
        assert_eq!(findings_summary([" ", "exit code 1"].into_iter()), None);
        assert_eq!(
            findings_summary([" ", "The header is missing. Restore it."].into_iter()).as_deref(),
            Some("2 blockers. Finding details are in the log. The header is missing.")
        );
    }

    #[test]
    fn a_plan_only_redirect_requires_a_matching_plan_and_no_authored_summary() {
        let plan = "Use the existing exporter. Verify the footer.";
        let stored = "Redirect: Use the existing exporter.";
        assert!(is_plan_excerpt(stored, plan));
        assert!(!is_plan_excerpt("Redirect: The footer is missing.", plan));
        assert!(is_plan_excerpt(
            "Redirect: Run ‘Stop.",
            "Run ‘Stop. Go’ in Current."
        ));
        assert!(!is_plan_excerpt(
            "Redirect: Use it. Check it.",
            "Use it. Check it. Ship it."
        ));
        let mut verdict = serde_json::json!({"assessment": {
            "repair_summary": null,
            "direction": {"call": "not_improving", "plan": plan},
            "findings": [{"severity": "critical", "description": "The footer is missing."}]
        }});
        assert_eq!(
            validation_summary(&verdict, Some(stored.into())).as_deref(),
            Some("Redirect: The footer is missing.")
        );
        verdict["assessment"]["repair_summary"] = "Use the existing exporter.".into();
        assert_eq!(
            validation_summary(&verdict, Some(stored.into())).as_deref(),
            Some(stored)
        );
    }

    #[test]
    fn accepts_plain_model_text_and_rejects_common_transcript_fragments() {
        assert_eq!(
            summary("demo::adds fails on empty input.\nReturn zero for an empty list.").as_deref(),
            Some("demo::adds fails on empty input. Return zero for an empty list.")
        );
        let names_placeholder = "Current displays Repair summary unavailable. See the log. after a review drops the blocker.";
        assert_eq!(
            summary(names_placeholder).as_deref(),
            Some(names_placeholder)
        );
        assert_eq!(
            summary("Repair summary unavailable. See the log. The footer is missing.").as_deref(),
            Some("The footer is missing.")
        );
        for unusable in [
            "Repair summary unavailable. See the log.",
            "Repair summary pending. See the log.",
            "Redirect: Validate failed. Repair summary pending. See the log.",
            "Validate failed. Repair summary unavailable. See the log.",
            "Repair summary unavailable",
            "Check full-gate failed (exit 2) · Suite unittests · passed",
            "Suite unittests src/lib.rs · passed",
            "test result: FAILED. 0 passed",
            "running 240 tests",
            "Exit code 101",
            "demo::adds failed while…",
            "test demo::adds ... FAILED",
        ] {
            assert_eq!(summary(unusable), None, "{unusable}");
        }
    }
}
