//! The read-only judgment shared by every diagnosis: a check timeout and a storage-limit
//! breach reach the remediation model the same way and get the same three answers.
use super::{
    Context, Outcome,
    backoff::{self, Notice},
    cycle,
    judge::{Request, read_only_turn},
    turn::operational_failure,
};
use crate::{
    application::{
        Service,
        execution::Run,
        progress::{BASELINE_FAILURE_NOTE, Phase, Progress, REPAIR_ROUNDS},
        prompt::{self, TemplateHash, Turn},
        stop::CHECK_TIMEOUT_DIAGNOSIS_LIMIT,
    },
    storage::Result,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Judgment {
    Repair { reason: String, plan: String },
    Extend { reason: String },
    Escalate { reason: String },
}

impl Judgment {
    pub(super) fn reason(&self) -> &str {
        match self {
            Self::Repair { reason, .. } | Self::Extend { reason } | Self::Escalate { reason } => {
                reason.trim()
            }
        }
    }
}

/// What to ask the remediation model and how to name the turn.
pub(super) struct Inquiry<'a> {
    pub turn: Turn,
    /// The case: progress, the failure report, what the judge may decide and the answers.
    pub context: &'a str,
    /// The step's scope and the label in the output.
    pub names: (&'a str, &'a str),
    pub notice: Notice,
    /// What is diagnosed, as the owner reads it when the diagnosis cannot run.
    pub subject: &'static str,
    /// Appended to the owner's text when the diagnosis runs out of stage time.
    pub report: &'a str,
    pub repair_available: bool,
    pub extension_available: bool,
}

/// How a diagnosis ended.
pub(super) enum Diagnosed {
    Judgment(Judgment),
    /// The attempt ends or pauses with this outcome instead.
    Stop(Outcome),
}

/// Prepares the evidence, runs the read-only judgment turn with its bounded retries and
/// maps whatever else happened to the outcome that ends the attempt.
pub(super) fn diagnose(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    inquiry: &Inquiry<'_>,
) -> Result<Diagnosed> {
    let packet = crate::scratch::Scratch::new(&ctx.paths.state.join("review-packets"))?;
    let tree = ctx.workspace.fingerprint(&ctx.scratch_root())?;
    let evidence = service.review_bundle(
        run.attempt,
        &ctx.paths.state,
        packet.path(),
        &tree,
        inquiry.context,
        false,
    )?;
    let evidence = format!(
        "{}\n{evidence}\nRead/search with '{}' evidence FILE --offset 0 --limit 4096 [--search TEXT]; follow next_offset.",
        inquiry.context,
        ctx.paths.executable.display()
    );
    let category = run.effective_category();
    let template = TemplateHash::of_turn(inquiry.turn, &category);
    let prompt = prompt::compose(
        inquiry.turn,
        &category,
        &prompt::Task {
            title: &run.definition.title,
            goal: &run.definition.goal,
            criteria: &run.definition.criteria,
        },
        &evidence,
        None,
    )?
    .text();
    let schema = schema(inquiry.repair_available, inquiry.extension_available);
    let outcome = backoff::bounded(
        service,
        run,
        ctx,
        inquiry.notice,
        operational_failure,
        |service, ctx| {
            let request = (prompt.clone(), schema.clone(), template.clone());
            judge_once(service, run, ctx, request, inquiry.names)
        },
    )?;
    if let Some(outcome) = ctx.deadline_outcome(run) {
        return Ok(Diagnosed::Stop(outcome));
    }
    Ok(match outcome {
        Outcome::Diagnosis(judgment) => Diagnosed::Judgment(judgment),
        Outcome::Failed("timeout", message) => Diagnosed::Stop(Outcome::Failed(
            "timeout",
            format!(
                "{CHECK_TIMEOUT_DIAGNOSIS_LIMIT}: {message}\n{}",
                inquiry.report
            ),
        )),
        Outcome::Failed("configuration" | "agent", _) => Diagnosed::Stop(outcome),
        Outcome::Failed(category, message) => Diagnosed::Stop(Outcome::DiagnosisUnavailable(
            inquiry.subject,
            category,
            message,
        )),
        other => Diagnosed::Stop(other),
    })
}

/// Sends the repair plan to the executing worker as the next repair round.
/// The report leads with the recorded trigger, then the diagnosis.
pub(super) fn apply_repair(
    service: &Service,
    run: &Run,
    progress: &mut Progress,
    report: &str,
) -> Result<()> {
    prepare_repair(progress, report);
    let headline = report.lines().next().unwrap_or(report);
    service.note(
        run,
        &format!(
            "{headline} · worker fixing, round {}/{REPAIR_ROUNDS}",
            progress.round
        ),
    )
}

pub(super) fn prepare_repair(progress: &mut Progress, report: &str) {
    let baseline = progress.phase == Phase::Baseline;
    cycle::prepare_check_repair(progress, report);
    progress.why = report.lines().take(2).collect::<Vec<_>>().join(" · ");
    if baseline {
        progress.context.push('\n');
        progress.context.push_str(BASELINE_FAILURE_NOTE);
    }
}

pub(super) fn disposition_schema(action: &str) -> Value {
    json!({
        "type":"object","additionalProperties":false,"required":["action","reason"],
        "properties":{"action":{"type":"string","enum":[action]},"reason":{"type":"string"}}
    })
}

pub(super) fn schema(repair_available: bool, extension_available: bool) -> Value {
    let mut alternatives = vec![disposition_schema("escalate")];
    if extension_available {
        alternatives.push(disposition_schema("extend"));
    }
    if repair_available {
        alternatives.push(json!({
            "type":"object","additionalProperties":false,"required":["action","reason","plan"],
            "properties":{"action":{"type":"string","enum":["repair"]},"reason":{"type":"string"},"plan":{"type":"string"}}
        }));
    }
    // A lone alternative is already an object schema.
    let judgment = if alternatives.len() == 1 {
        alternatives.remove(0)
    } else {
        json!({"anyOf":alternatives})
    };
    judgment_schema(judgment)
}

pub(super) fn judgment_schema(judgment: Value) -> Value {
    json!({"type":"object","additionalProperties":false,"required":["judgment"],"properties":{"judgment":judgment}})
}

/// One read-only judgment turn. `(scope, label)` name it in the step and the output.
pub(super) fn judge_once(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'_>,
    request: Request,
    names: (&str, &str),
) -> Result<Outcome> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Response {
        judgment: Judgment,
    }

    let (step, stream, outcome) = read_only_turn(service, run, ctx, names, request)?;
    if let Some(outcome) = outcome {
        return Ok(outcome);
    }
    if stream.completed
        && !stream.failed
        && let Ok(response) =
            serde_json::from_str::<Response>(stream.last_message.as_deref().unwrap_or(""))
        && !response.judgment.reason().is_empty()
        && !matches!(&response.judgment, Judgment::Repair { plan, .. } if plan.trim().is_empty())
    {
        service.finish_step(&step, true, response.judgment.reason())?;
        return Ok(Outcome::Diagnosis(response.judgment));
    }
    let message = format!("{} did not return a complete decision", names.1);
    service.finish_step(&step, false, &message)?;
    Ok(Outcome::Failed("protocol", message))
}
