//! The ops role's records: the one-sentence summary of a failure, fault or owner-needed item,
//! the routine cases it settled or passed on, and the owner requests it carried out. Ops is
//! optional everywhere: without a record the stored text is shown and the work goes on.
use super::{Attempt, ModelConfig, Service, Task, now_ms};
use crate::storage::{Result, usage::TokenUsage};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

/// A sentence ops wrote for one raw text, found again by the text's own digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Summary {
    subject: String,
    sentence: String,
}

/// What a record says happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The sentence for a raw text; without one, ops gave nothing usable for it.
    Summary,
    /// Ops settled a routine case.
    Settled,
    /// Ops handed a routine case on to the stronger model with its reading.
    PassedOn,
    /// Ops carried out an owner's request.
    Action,
    /// Ops did not carry a request out.
    Declined,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Settled => "settled",
            Self::PassedOn => "passed_on",
            Self::Action => "action",
            Self::Declined => "declined",
        }
    }
}

pub(crate) struct Record<'a> {
    pub task: i64,
    pub attempt: Option<i64>,
    pub kind: Kind,
    pub subject: &'a str,
    pub sentence: Option<&'a str>,
    pub evidence: Option<&'a str>,
    /// The model that answered: every record is an AI's.
    pub model: &'a ModelConfig,
}

/// How one ops call went, for the usage totals.
pub(crate) struct Call<'a> {
    pub task: i64,
    pub revision: i64,
    pub model: &'a ModelConfig,
    pub started_at_ms: i64,
    pub error: Option<&'a str>,
    pub usage: Option<(TokenUsage, Option<i64>)>,
}

/// The identity of a raw text.
pub(crate) fn digest(raw: &str) -> String {
    format!("{:x}", Sha256::digest(raw.trim().as_bytes()))
}

pub(super) fn summaries(db: &Connection, task: i64) -> Result<Vec<Summary>> {
    let mut statement = db.prepare_cached(
        "SELECT subject,sentence FROM ops_records
         WHERE task_id=?1 AND kind='summary' AND sentence IS NOT NULL ORDER BY id DESC",
    )?;
    Ok(statement
        .query_map([task], |row| {
            Ok(Summary {
                subject: row.get(0)?,
                sentence: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

impl Attempt {
    /// What the owner has to read about this attempt: why it failed, the fault it stopped
    /// on, its open question or what it waits for. An owner's own pause is none of these.
    pub(crate) fn attention(&self) -> Option<&str> {
        let text = match self.state.as_str() {
            "failed" => self.outcome.as_deref(),
            "paused" => self
                .report
                .as_deref()
                .filter(|report| !report.starts_with("Paused")),
            "waiting" => self.question.as_deref().or_else(|| {
                self.report
                    .as_deref()
                    .filter(|_| self.wait_reason.as_deref() == Some("dependency"))
            }),
            _ => None,
        };
        text.map(str::trim).filter(|text| !text.is_empty())
    }
}

impl Task {
    /// Ops' sentence for exactly this raw text.
    pub(crate) fn sentence(&self, raw: &str) -> Option<&str> {
        let subject = digest(raw);
        self.ops_summaries
            .iter()
            .find(|summary| summary.subject == subject)
            .map(|summary| summary.sentence.as_str())
    }

    /// Every attempt text ops summarized, newest first: the attempt's number, the sentence
    /// and the text itself.
    pub(crate) fn summarized(&self) -> impl Iterator<Item = (usize, &str, &str)> {
        self.attempts
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, attempt)| {
                Some((index + 1, attempt.summary.as_deref()?, attempt.attention()?))
            })
    }

    /// Give each attempt the sentence for what it asks the owner to read.
    pub(super) fn apply_summaries(&mut self, summaries: Vec<Summary>) {
        self.ops_summaries = summaries;
        for index in 0..self.attempts.len() {
            let summary = self.attempts[index]
                .attention()
                .and_then(|raw| self.sentence(raw))
                .map(str::to_owned);
            self.attempts[index].summary = summary;
        }
    }
}

impl Service {
    /// The ops model: this project's current one, like every oversight role.
    pub(crate) fn ops_model(&self) -> Result<Option<ModelConfig>> {
        let [.., ops] = self.project_defaults()?;
        Ok(ops)
    }

    /// Whether ops was already asked about `subject` of `task`, and what it answered.
    pub(crate) fn ops_answer(&self, task: i64, subject: &str) -> Result<Option<Option<String>>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT sentence FROM ops_records WHERE project_id=?1 AND task_id=?2 AND subject=?3
                 ORDER BY id DESC LIMIT 1",
                params![self.project_id, task, subject],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Whether ops has settled a case of `task` whose subject starts with `prefix`.
    pub(crate) fn ops_has_settled(&self, task: i64, prefix: &str) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM ops_records WHERE project_id=?1 AND task_id=?2
             AND kind='settled' AND substr(subject,1,length(?3))=?3)",
            params![self.project_id, task, prefix],
            |row| row.get(0),
        )?)
    }

    /// Stores what ops said or did. Everything but a summary also appears in Activity,
    /// naming the model and the evidence.
    pub(crate) fn record_ops(&mut self, record: &Record<'_>) -> Result<()> {
        let author = format!("{}/{}", record.model.provider, record.model.model);
        let now = now_ms();
        let tx = self.db.connection().unchecked_transaction()?;
        tx.execute(
            "INSERT INTO ops_records(project_id,task_id,attempt_id,kind,subject,sentence,evidence,author,recorded_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                self.project_id,
                record.task,
                record.attempt,
                record.kind.as_str(),
                record.subject,
                record.sentence,
                record.evidence,
                author,
                now
            ],
        )?;
        let verb = match record.kind {
            Kind::Summary => None,
            Kind::Settled => Some("settled"),
            Kind::PassedOn => Some("passed on"),
            Kind::Action => Some("acted"),
            Kind::Declined => Some("declined"),
        };
        if let Some(verb) = verb {
            let evidence = record
                .evidence
                .map_or_else(String::new, |evidence| format!(" · Evidence: {evidence}"));
            let message = format!(
                "Ops {verb}: {}{evidence} · AI {author}",
                record.sentence.unwrap_or_default()
            );
            tx.execute(
                "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,?5,'info',?6)",
                params![
                    self.project_id,
                    record.task,
                    record.attempt,
                    now,
                    format!("ops.{}", record.kind.as_str()),
                    message
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// One finished call, counted in the project's usage like every model call.
    pub(crate) fn record_ops_call(&self, call: &Call<'_>) -> Result<()> {
        let now = now_ms();
        let (tokens, cost) = match &call.usage {
            Some((tokens, cost)) => (Some(tokens), *cost),
            None => (None, None),
        };
        self.db.connection().execute(
            "INSERT INTO model_calls(project_id,task_id,revision,role,provider,model,effort,request_key,state,started_at_ms,finished_at_ms,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,cost_microusd,error)
             VALUES (?1,?2,?3,'ops',?4,?5,?6,'ops:' || lower(hex(randomblob(16))),?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                self.project_id,
                call.task,
                call.revision,
                call.model.provider,
                call.model.model,
                call.model.effort,
                if call.error.is_some() { "failed" } else { "succeeded" },
                call.started_at_ms,
                now.max(call.started_at_ms),
                tokens.and_then(|t| t.input_tokens),
                tokens.and_then(|t| t.cache_read_tokens),
                tokens.and_then(|t| t.cache_write_tokens),
                tokens.and_then(|t| t.output_tokens),
                cost,
                call.error,
            ],
        )?;
        Ok(())
    }

    /// The step of `attempt` that failed without judging the work: the latest failure that
    /// no review or validation verdict has followed. None when a verdict stands.
    pub(crate) fn unjudged_failure(&self, attempt: i64) -> Result<Option<i64>> {
        let latest: Option<(i64, String)> = self
            .db
            .connection()
            .query_row(
                "SELECT id,state FROM attempt_steps
                 WHERE attempt_id=?1 AND role<>'remediation'
                   AND (state IN ('failed','interrupted','changes_requested')
                        OR role IN ('review','validation') AND state='succeeded')
                 ORDER BY ordinal DESC LIMIT 1",
                [attempt],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(latest.and_then(|(step, state)| {
            (state != "changes_requested" && state != "succeeded").then_some(step)
        }))
    }
}
