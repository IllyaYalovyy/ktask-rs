//! Owner-facing repair explanations, anchored to the phase event that started the round.
use super::{
    execution::{Run, Step},
    workflow::Stage,
    *,
};

pub(crate) struct Start<'a> {
    pub stage: Stage,
    pub check: Option<&'a str>,
    pub summary: Option<&'a str>,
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
    let missing = if pending {
        "Repair summary pending."
    } else {
        "Repair summary unavailable."
    };
    let source = check.map_or_else(
        || stage.label().to_owned(),
        |name| format!("{} check {name}", stage.label()),
    );
    format!("{source} failed. {missing} See the log.")
}

impl RepairRound {
    pub fn reason(&self) -> String {
        self.summary.clone().unwrap_or_else(|| {
            unavailable(
                self.stage,
                self.check.as_deref(),
                self.active && self.worker_claim.is_none() && self.stage == Stage::Verify,
            )
        })
    }

    pub fn heading(&self) -> String {
        format!("Repair round {} · {}", self.round, self.stage.label())
    }
}

pub(super) fn read(db: &Connection, attempt: i64) -> Result<Vec<RepairRound>> {
    let mut stmt = db.prepare_cached(
        "SELECT r.event_id,r.round,r.stage,r.check_name,r.summary,r.worker_claim,
                r.closed=0 AND a.state IN ('running','paused','waiting')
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
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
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

/// End offsets of plain sentences. Dots inside a name such as `result.txt` stay with the name.
pub(crate) fn sentence_ends(text: &str) -> impl Iterator<Item = usize> {
    text.match_indices(['.', '!', '?'])
        .filter_map(|(offset, _)| {
            let end = offset + 1;
            text[end..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
                .then_some(end)
        })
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
            &format!("SELECT EXISTS(SELECT 1 FROM repair_rounds WHERE event_id=({CURRENT_WORKER}) AND stage='verify')"),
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
                AND stage='verify' AND summary IS NULL AND EXISTS(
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
            summary=CASE WHEN stage='verify' THEN coalesce(summary,?3) ELSE summary END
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
