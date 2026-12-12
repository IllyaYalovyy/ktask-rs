//! Owner-facing repair explanations, anchored to the phase event that started the round.
use super::{
    check_timeout::DIAGNOSIS_SCOPE,
    execution::{Run, Step},
    progress::REPAIR_ROUNDS,
    workflow::{Stage, phase_event},
    *,
};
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

    pub fn heading(&self) -> String {
        format!("Repair round {} · {}", self.round, self.stage.label())
    }
}

pub(super) fn read(db: &Connection, attempt: i64) -> Result<Vec<RepairRound>> {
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
    if text.len() > 256
        || text.contains("...")
        || text.contains('…')
        || text
            .chars()
            .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        return None;
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("exit code ")
        || lower.starts_with("exit status ")
        || lower.starts_with("test result:")
        || lower.starts_with("running ") && lower.ends_with(" tests")
        || lower.starts_with("suite ") && lower.contains(" · passed")
        || lower.contains("failed (exit ")
    {
        return None;
    }
    (!text.is_empty()).then_some(text)
}

/// What Current says about a round that redirects the work: the judge's explanation, or the
/// first sentence of its plan, behind a label.
pub(crate) fn redirect_summary(explanation: Option<&str>, plan: &str) -> Option<String> {
    let first = sentence_ends(plan).next().map_or(plan, |end| &plan[..end]);
    [explanation, Some(first)]
        .into_iter()
        .flatten()
        .find_map(|text| summary(&format!("Redirect: {text}")))
}

/// End offsets of plain sentences in the original text.
pub(crate) fn sentence_ends(text: &str) -> impl Iterator<Item = usize> {
    let mut sentence_start = 0;
    text.match_indices(['.', '!', '?'])
        .filter_map(move |(offset, punctuation)| {
            let end = offset + 1;
            let after = &text[end..];
            if after.chars().next().is_some_and(|ch| !ch.is_whitespace()) {
                return None;
            }
            let before = &text[sentence_start..offset];
            // An isolated token can be a path, a glob or a shell operator.
            if before.chars().next_back().is_none_or(char::is_whitespace)
                || (punctuation == "." && period_continues_sentence(before, after.trim_start()))
            {
                return None;
            }
            sentence_start = end;
            Some(end)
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
    use super::summary;

    #[test]
    fn accepts_plain_model_text_and_rejects_common_transcript_fragments() {
        assert_eq!(
            summary("demo::adds fails on empty input.\nReturn zero for an empty list.").as_deref(),
            Some("demo::adds fails on empty input. Return zero for an empty list.")
        );
        for unusable in [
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
