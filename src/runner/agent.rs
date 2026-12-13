use super::provider::{Access, Provider, Stream};
use crate::{
    application::{
        FollowUp, ModelConfig, Service,
        categories::Category,
        dependency::quoted_requirement_value,
        execution::Run,
        lenses::Lens,
        prompt::{self, Callback, TemplateHash, Turn, compose},
        repair_round,
    },
    storage::{Error, Result},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) const DEFAULT_READ_ONLY_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn planning_model(service: &Service, missing: &str) -> Result<ModelConfig> {
    let model = service.project_defaults()?[0]
        .take()
        .ok_or_else(|| Error::Conflict(missing.into()))?;
    service.validate_model("planning", &model)?;
    Ok(model)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Assessment {
    pub outcome: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_summary: Option<String>,
    pub question: Option<String>,
    pub criteria: Vec<Evidence>,
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// The final judge's call on this round; null for every other role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
}

impl Assessment {
    pub(super) fn filtered_repair_summary(&self) -> Option<String> {
        self.repair_summary
            .as_deref()
            .and_then(repair_round::summary)
    }
}

/// Whether the work is getting closer to done, as the final judge states it.
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Heading {
    Improving,
    NotImproving,
}

/// The final judge's direction call with its evidence. A call that is not improving carries
/// the redirect plan, or, when the only better direction would change an explicit
/// requirement, the one question for the owner.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Direction {
    pub call: Heading,
    pub evidence: String,
    pub plan: Option<String>,
    pub question: Option<String>,
}

fn filled(text: &Option<String>) -> Option<&str> {
    text.as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

impl Direction {
    /// The call as the supervisor stores and acts on it, or why it is malformed.
    pub fn stored(&self) -> Result<crate::application::direction::Direction> {
        use crate::application::direction::{Call, Direction};
        let (plan, question) = (filled(&self.plan), filled(&self.question));
        let malformed = |reason| Err(Error::Conflict(format!("Invalid direction call: {reason}")));
        if self.evidence.trim().is_empty() {
            return malformed("it gives no evidence");
        }
        let (call, plan, question) = match (self.call, plan, question) {
            (Heading::Improving, None, None) => (Call::Improving, None, None),
            (Heading::Improving, ..) => {
                return malformed("an improving call carries no plan or question");
            }
            (Heading::NotImproving, Some(plan), None) => (Call::Redirect, Some(plan), None),
            (Heading::NotImproving, None, Some(question)) => (Call::Question, None, Some(question)),
            (Heading::NotImproving, ..) => {
                return malformed(
                    "a call that is not improving carries a plan or a question, not both or neither",
                );
            }
        };
        Ok(Direction {
            call,
            evidence: self.evidence.trim().to_owned(),
            plan: plan.map(str::to_owned),
            question: question.map(str::to_owned),
        })
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub severity: Severity,
    pub description: String,
    /// The finding as a task of its own, when the final judge files it.
    #[serde(default)]
    pub task: Option<FollowUp>,
}
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// A blocker: in scope for this task and it goes back to the worker.
    Critical,
    Minor,
    /// Real but out of scope for this task: filed as a follow-up draft, never a fix round.
    Deferred,
    /// Thrown away by the final judge with a one-line reason: never a blocker, never filed.
    Dropped,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub ordinal: i64,
    pub passed: bool,
    pub evidence: String,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepairTask {
    pub title: String,
    pub goal: String,
    pub criteria: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub struct ModelOverrides(pub Option<std::collections::BTreeMap<String, Option<ModelConfig>>>);

impl<'de> Deserialize<'de> for ModelOverrides {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let models =
            Option::<std::collections::BTreeMap<String, Option<ModelConfig>>>::deserialize(
                deserializer,
            )?;
        if let Some(models) = &models
            && (models.len() != 1 || !models.contains_key(crate::application::ROLES[0]))
        {
            return Err(serde::de::Error::custom(
                "revise models must contain only the execution role",
            ));
        }
        Ok(Self(models))
    }
}

fn deserialize_model_overrides<'de, D>(
    deserializer: D,
) -> std::result::Result<ModelOverrides, D::Error>
where
    D: serde::Deserializer<'de>,
{
    ModelOverrides::deserialize(deserializer)
}

impl ModelOverrides {
    pub fn effective(&self) -> impl Iterator<Item = (&String, &ModelConfig)> {
        self.0
            .iter()
            .flat_map(|models| models.iter())
            .filter_map(|(role, model)| model.as_ref().map(|model| (role, model)))
    }
}

/// Verdict of the remediator, which takes over when the normal loop did not finish a task.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Judgment {
    /// The evidence shows the goal is met: the task completes with the current worktree.
    Accept { reason: String },
    /// The remediator repaired the worktree itself; the supervisor reruns the checks.
    Fixed { summary: String, reason: String },
    /// Back to the worker for another set of rounds, following this concrete plan.
    Repair { plan: String, reason: String },
    /// The task itself is wrong, unclear or too big: replace its definition.
    Revise {
        title: String,
        goal: String,
        criteria: Vec<String>,
        #[serde(deserialize_with = "deserialize_model_overrides")]
        models: ModelOverrides,
        reason: String,
    },
    /// Prerequisite work is missing: ordinary tasks go before this one.
    Insert {
        tasks: Vec<RepairTask>,
        reason: String,
    },
    /// A product decision only the owner can make.
    Ask { question: String, reason: String },
}

/// What a remediator turn returned: its decision, and the out-of-scope problems it met on
/// the way, each to be filed once as its own draft for the owner.
#[derive(Clone, Debug)]
pub struct Remediation {
    pub judgment: Judgment,
    pub deferred: Vec<FollowUp>,
}

/// The form of a finding that becomes a task: see `FollowUp`.
pub(super) fn follow_up_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["title","where","impact","options"],"properties":{"title":{"type":"string"},"where":{"type":"string"},"impact":{"type":"string"},"options":{"type":"array","minItems":1,"items":{"type":"string"}}}})
}

pub(super) fn owner_question_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["action","question","reason"],"properties":{"action":{"type":"string","enum":["ask"]},"question":{"type":"string"},"reason":{"type":"string"}}})
}

pub fn judge_schema() -> Value {
    let task = json!({"type":"object","additionalProperties":false,"required":["title","goal","criteria"],"properties":{"title":{"type":"string"},"goal":{"type":"string"},"criteria":{"type":"array","minItems":1,"items":{"type":"string"}}}});
    let model = json!({"type":"object","additionalProperties":false,"required":["provider","model","effort"],"properties":{"provider":{"type":"string"},"model":{"type":"string"},"effort":{"type":["string","null"]}}});
    let models = json!({"anyOf":[{"type":"null"},{"type":"object","additionalProperties":false,"required":["execution"],"properties":{"execution":{"anyOf":[model,{"type":"null"}]}}}]});
    json!({"type":"object","additionalProperties":false,"required":["judgment","deferred"],"properties":{"deferred":{"type":"array","items":follow_up_schema()},"judgment":{"anyOf":[
        {"type":"object","additionalProperties":false,"required":["action","reason"],"properties":{"action":{"type":"string","enum":["accept"]},"reason":{"type":"string"}}},
        {"type":"object","additionalProperties":false,"required":["action","summary","reason"],"properties":{"action":{"type":"string","enum":["fixed"]},"summary":{"type":"string"},"reason":{"type":"string"}}},
        {"type":"object","additionalProperties":false,"required":["action","plan","reason"],"properties":{"action":{"type":"string","enum":["repair"]},"plan":{"type":"string"},"reason":{"type":"string"}}},
        {"type":"object","additionalProperties":false,"required":["action","title","goal","criteria","models","reason"],"properties":{"action":{"type":"string","enum":["revise"]},"title":{"type":"string"},"goal":{"type":"string"},"criteria":{"type":"array","minItems":1,"items":{"type":"string"}},"models":models,"reason":{"type":"string"}}},
        {"type":"object","additionalProperties":false,"required":["action","tasks","reason"],"properties":{"action":{"type":"string","enum":["insert"]},"tasks":{"type":"array","minItems":1,"items":task},"reason":{"type":"string"}}},
        owner_question_schema()
    ]}}})
}

pub fn judge_prompt(
    run: &Run,
    evidence: &str,
    supervisor: &std::path::Path,
    project: &std::path::Path,
) -> Result<String> {
    let callback = Callback {
        scratch: crate::resource::fallback_scratch(),
        supervisor,
        project,
        token: &run.token,
        task: run.task,
        attempt: run.attempt,
    };
    judge_prompt_for(
        &run.effective_category(),
        &run.definition,
        evidence,
        Some(&callback),
    )
}

pub fn judge_prompt_for(
    category: &Category,
    definition: &crate::application::Definition,
    evidence: &str,
    callback: Option<&Callback<'_>>,
) -> Result<String> {
    compose(
        Turn::Judge,
        category,
        &prompt::Task {
            title: &definition.title,
            goal: &definition.goal,
            criteria: &definition.criteria,
        },
        evidence,
        callback,
    )
    .map(|prompt| prompt.text())
}

pub fn parse_remediation(text: &str) -> Result<Remediation> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Response {
        judgment: Judgment,
        #[serde(default)]
        deferred: Vec<FollowUp>,
    }
    let response: Response = serde_json::from_str(text)
        .map_err(|e| Error::Conflict(format!("Invalid remediator judgment: {e}")))?;
    let judgment = response.judgment;
    let blank = |s: &str| s.trim().is_empty();
    let valid = match &judgment {
        Judgment::Accept { reason } => !blank(reason),
        Judgment::Fixed { summary, reason } => !blank(summary) && !blank(reason),
        Judgment::Repair { plan, reason } => !blank(plan) && !blank(reason),
        Judgment::Revise {
            title,
            goal,
            criteria,
            reason,
            ..
        } => {
            !blank(title)
                && !blank(goal)
                && !blank(reason)
                && !criteria.is_empty()
                && criteria.iter().all(|c| !blank(c))
        }
        Judgment::Insert { tasks, reason } => {
            !blank(reason)
                && !tasks.is_empty()
                && tasks.len() <= 3
                && tasks.iter().all(|t| {
                    !blank(&t.title)
                        && !blank(&t.goal)
                        && !t.criteria.is_empty()
                        && t.criteria.iter().all(|c| !blank(c))
                })
        }
        Judgment::Ask { question, reason } => !blank(question) && !blank(reason),
    };
    if !valid {
        return Err(Error::Conflict("Incomplete failure judgment".into()));
    }
    let deferred = response
        .deferred
        .into_iter()
        .filter(|finding| !blank(&finding.title))
        .collect();
    Ok(Remediation { judgment, deferred })
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct BreakdownProposal {
    pub tasks: Vec<BreakdownTask>,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct BreakdownTask {
    pub title: String,
    pub goal: String,
    pub criteria: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requirements: Vec<crate::application::dependency::Requirement>,
}

/// The subtasks of a breakdown: ordinary tasks of the broken-down task's kind and category.
pub fn breakdown_definitions(
    proposal: &BreakdownProposal,
    executor: Option<ModelConfig>,
    parent: &crate::application::Definition,
) -> Vec<crate::application::PlannedTask> {
    proposal
        .tasks
        .iter()
        .map(|t| crate::application::PlannedTask {
            definition: crate::application::Definition {
                title: t.title.clone(),
                goal: t.goal.clone(),
                kind: parent.kind,
                category: parent.category.clone(),
                lenses: parent.lenses.clone(),
                criteria: t.criteria.clone(),
                executor: executor.clone(),
                attempt_limit: Some(3),
                timeout_ms: None,
                stage_timeout_ms: None,
                check_runs: 1,
            },
            requirements: t.requirements.clone(),
        })
        .collect()
}

pub fn breakdown_schema() -> Value {
    let requirement = json!({"type":"object","additionalProperties":false,
    "required":["kind","item","version","version_bound","version_reason","scope","stage","reproduction"],
    "properties":{
        "kind":{"type":"string","enum":["executable","capability","sdk_component","registered_tool"]},
        "item":{"type":"string"},"version":{"type":["string","null"]},
        "version_bound":{"type":"string","enum":["minimum","exact","maximum"]},
        "version_reason":{"type":["string","null"]},
        "scope":{"type":"string","enum":["task","project","host"]},
        "stage":{"type":"string","enum":["baseline","execution","check","review","validation"]},
        "reproduction":{"type":"string"}
    }});
    json!({"type":"object","additionalProperties":false,"required":["tasks","reason"],"properties":{
        "tasks":{"type":"array","minItems":1,"items":{"type":"object","additionalProperties":false,"required":["title","goal","criteria","requirements"],"properties":{"title":{"type":"string"},"goal":{"type":"string"},"criteria":{"type":"array","minItems":1,"items":{"type":"string"}},"requirements":{"type":"array","maxItems":16,"items":requirement}}}},
        "reason":{"type":"string"}
    }})
}

pub fn propose_breakdown(
    cancelled: &std::sync::atomic::AtomicBool,
    model: &ModelConfig,
    definition: &crate::application::Definition,
    (brief_version, brief): (i64, &str),
    paths: &crate::instance::Paths,
    cwd: &std::path::Path,
) -> Result<BreakdownProposal> {
    let prompt = format!(
        "You are a read-only task planner. Do not edit files or run commands. Break this task into one or more ordinary, independently verifiable subtasks in execution order. Preserve the full goal and acceptance checks across them. Return tasks and a short reason. List any local tool prerequisites for each task in requirements. {} Use null for version and version_reason when naming the tool alone. Use minimum by default and choose exact or maximum only when the quoted evidence supports that bound.\nTask: {}\nGoal: {}\nAcceptance checks:\n{}{brief}",
        crate::application::prompt::VERSION_REQUIREMENT,
        definition.title,
        definition.goal,
        definition
            .criteria
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{}. {c}", i + 1))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let response = readonly_proposal(
        cancelled,
        ReadOnlyTurn {
            name: "breakdown",
            model,
            schema: breakdown_schema(),
            prompt,
            timeout: DEFAULT_READ_ONLY_TIMEOUT,
        },
        paths,
        cwd,
    )?;
    let mut proposal = parse_breakdown(&response)?;
    if brief_version > 0 {
        // The reason is stored with the applied breakdown, and so is what the planner read.
        proposal.reason = format!("{} (task brief v{brief_version})", proposal.reason.trim());
    }
    Ok(proposal)
}

fn parse_breakdown(response: &str) -> Result<BreakdownProposal> {
    let proposal: BreakdownProposal = serde_json::from_str(response)
        .map_err(|e| Error::Conflict(format!("Invalid breakdown proposal: {e}")))?;
    if proposal.reason.trim().is_empty()
        || proposal.tasks.is_empty()
        || proposal.tasks.iter().any(|t| {
            t.title.trim().is_empty()
                || t.goal.trim().is_empty()
                || t.criteria.is_empty()
                || t.criteria.iter().any(|c| c.trim().is_empty())
        })
    {
        return Err(Error::Conflict("Invalid breakdown task proposal".into()));
    }
    for task in &proposal.tasks {
        for requirement in &task.requirements {
            requirement.validate_fields().map_err(|error| {
                Error::Conflict(format!(
                    "Planner proposal refused for {}. {}. Break down again.",
                    quoted_requirement_value(&requirement.item),
                    error.into_message()
                ))
            })?;
        }
    }
    Ok(proposal)
}

/// One read-only provider turn outside a task attempt.
pub(super) struct ReadOnlyTurn<'a> {
    pub(super) name: &'a str,
    pub(super) model: &'a ModelConfig,
    pub(super) schema: Value,
    pub(super) prompt: String,
    pub(super) timeout: Duration,
}

pub(super) fn readonly_proposal(
    cancelled: &std::sync::atomic::AtomicBool,
    turn: ReadOnlyTurn<'_>,
    paths: &crate::instance::Paths,
    cwd: &std::path::Path,
) -> Result<String> {
    readonly_proposal_while(turn, paths, cwd, || {
        Ok(!cancelled.load(std::sync::atomic::Ordering::Relaxed))
    })
}

pub(super) fn readonly_proposal_while(
    turn: ReadOnlyTurn<'_>,
    paths: &crate::instance::Paths,
    cwd: &std::path::Path,
    continue_turn: impl FnMut() -> Result<bool>,
) -> Result<String> {
    readonly_proposal_observed(turn, paths, cwd, |_| Ok(()), continue_turn, &mut None)
}

pub(super) fn readonly_proposal_observed(
    turn: ReadOnlyTurn<'_>,
    paths: &crate::instance::Paths,
    cwd: &std::path::Path,
    configure: impl FnOnce(&mut super::process::Invocation) -> Result<()>,
    continue_turn: impl FnMut() -> Result<bool>,
    usage: &mut Option<(crate::storage::usage::TokenUsage, Option<i64>)>,
) -> Result<String> {
    use crate::scratch::Scratch;
    let ReadOnlyTurn {
        name,
        model,
        schema,
        prompt,
        timeout,
    } = turn;
    let provider = Provider::of(model)?;
    let launch = provider.launch(model, None, Access::ReadOnly, false, &schema, prompt);
    let scratch = Scratch::new(&paths.cache.join("workers"))?;
    let mut invocation = super::provider_invocation(
        provider,
        launch,
        Access::ReadOnly,
        cwd,
        paths,
        scratch.path().join("worker"),
        scratch.path().join("worker.lock"),
    )?;
    configure(&mut invocation)?;
    let (code, stdout, stderr) = super::process::capture_readonly_while(
        &paths.executable,
        &invocation,
        timeout,
        continue_turn,
    )?;
    let mut stream = Stream::new(provider);
    let parsed = stream.feed(&stdout).map(|events| {
        for event in events {
            if let super::provider::Event::Usage(tokens, cost) = event {
                *usage = Some((tokens, cost));
            }
        }
    });
    if code != 0 {
        return Err(Error::Conflict(format!(
            "{name} provider failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        )));
    }
    parsed?;
    if !stream.completed || stream.failed {
        return Err(Error::Conflict(format!(
            "{name} provider returned an incomplete response"
        )));
    }
    let response = stream.last_message.unwrap_or_default();
    scratch.close()?;
    Ok(response)
}

/// A worker's outcome when the failure it was asked to fix is not caused by its task.
pub const NOT_CAUSED: &str = "not_caused";

pub fn schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["outcome","summary","repair_summary","question","criteria","findings","direction"],"properties":{
        "outcome":{"type":"string","enum":["complete","changes_requested","blocked","not_caused"]},
        "direction":{"anyOf":[{"type":"null"},{"type":"object","additionalProperties":false,"required":["call","evidence","plan","question"],"properties":{"call":{"type":"string","enum":["improving","not_improving"]},"evidence":{"type":"string"},"plan":{"type":["string","null"]},"question":{"type":["string","null"]}}}]},
        "summary":{"type":"string"},"repair_summary":{"type":["string","null"]},"question":{"type":["string","null"]},
        "findings":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["severity","description","task"],"properties":{"severity":{"type":"string","enum":["critical","minor","deferred","dropped"]},"description":{"type":"string"},"task":{"anyOf":[{"type":"null"},follow_up_schema()]}}}},
        "criteria":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["ordinal","passed","evidence"],"properties":{"ordinal":{"type":"integer"},"passed":{"type":"boolean"},"evidence":{"type":"string"}}}}
    }})
}
/// Second turn after a worker returned blocked: permissions and sandbox limits are not questions.
pub fn nudge(role: &str, question: &str) -> String {
    let rule = if matches!(role, "review" | "validation") {
        "Your sandbox is read-only by design; nobody will change it or grant permission, and that is not a reason to return blocked. Decide now from the supplied transcripts, screens and repository: pass the criteria the evidence supports and fail the rest, naming the missing evidence."
    } else {
        "Permissions and sandbox limits are never questions for the owner. For a concrete missing local prerequisite, use the supplied dependency-request callback once with the observed failure and stop. Nobody installs, provisions or modifies dependencies on behalf of a task, and neither do you. Otherwise finish autonomously; return blocked only for a product decision that the code, History, knowledge, docs and the discussion cannot settle."
    };
    format!(
        "You returned blocked with the question: {question}
{rule}
Return the required structured response."
    )
}
/// The configured role whose model and session run a turn. A repair fixes blockers, failing
/// checks or the remediator's plan in the execution session, which already knows the change.
pub fn model_role(turn: &'static str) -> &'static str {
    if turn == "repair" { "execution" } else { turn }
}
pub fn prompt(
    run: &Run,
    role: &str,
    context: &str,
    supervisor: &std::path::Path,
    project: &std::path::Path,
    scratch: (u64, u64),
) -> Result<String> {
    let turn = Turn::parse(role);
    let callback = turn.files_follow_ups().then_some(Callback {
        scratch,
        supervisor,
        project,
        token: &run.token,
        task: run.task,
        attempt: run.attempt,
    });
    compose(
        turn,
        &run.effective_category(),
        &prompt::Task {
            title: &run.definition.title,
            goal: &run.definition.goal,
            criteria: &run.definition.criteria,
        },
        context,
        callback.as_ref(),
    )
    .map(|prompt| prompt.text())
}
/// The template behind a turn of `role`: a nudge replaces the role's or the lens's prompt.
pub fn template(run: &Run, role: &str, nudged: bool, lens: Option<&Lens>) -> TemplateHash {
    if nudged {
        return TemplateHash::of(&nudge(role, ""));
    }
    let category = run.effective_category();
    match lens {
        Some(lens) => TemplateHash::of_lens(&category, lens),
        None => TemplateHash::of_turn(Turn::parse(role), &category),
    }
}
/// The prompt of one specialist review turn of `run`.
pub fn lens_prompt(run: &Run, lens: &Lens, context: &str) -> Result<String> {
    prompt::compose_lens(
        &run.effective_category(),
        lens,
        &prompt::Task {
            title: &run.definition.title,
            goal: &run.definition.goal,
            criteria: &run.definition.criteria,
        },
        context,
    )
    .map(|prompt| prompt.text())
}
/// The agent's structured assessment, validated against the task's numbered criteria.
pub fn assessment(stream: &Stream, count: usize) -> Result<Assessment> {
    if !stream.drained() || !stream.completed || stream.failed {
        return Err(Error::Conflict(format!(
            "{} stream ended without a successful complete turn",
            stream.provider.label()
        )));
    }
    let result: Assessment = serde_json::from_str(stream.last_message.as_deref().unwrap_or(""))
        .map_err(|e| Error::Conflict(format!("Invalid agent assessment: {e}")))?;
    if result.summary.trim().is_empty()
        || !matches!(
            result.outcome.as_str(),
            "complete" | "changes_requested" | "failed" | "blocked" | NOT_CAUSED
        )
        || result
            .findings
            .iter()
            .any(|f| f.description.trim().is_empty())
    {
        return Err(Error::Conflict("Agent returned an invalid outcome".into()));
    }
    if let Some(direction) = &result.direction {
        direction.stored()?;
    }
    if result.outcome == "blocked" {
        if result.question.as_ref().is_none_or(|s| s.trim().is_empty()) {
            return Err(Error::Conflict("Blocked agent omitted its question".into()));
        }
    } else {
        let mut ordinals = result
            .criteria
            .iter()
            .map(|c| c.ordinal)
            .collect::<Vec<_>>();
        ordinals.sort_unstable();
        if ordinals != (1..=count as i64).collect::<Vec<_>>()
            || result.criteria.iter().any(|c| c.evidence.trim().is_empty())
        {
            return Err(Error::Conflict(
                "Agent must provide evidence for every criterion exactly once".into(),
            ));
        }
    }
    Ok(result)
}

/// Label each line so a worker assertion stays identifiable in logs and copied output.
pub fn display(reply: &str, role: &str) -> String {
    // The next remediator turn reads recorded judgments as structured evidence.
    // Preserve that payload exactly; execution and repair claims still receive
    // per-line labels below.
    if role == "remediation"
        && serde_json::from_str::<Value>(reply)
            .ok()
            .is_some_and(|value| value.get("judgment").is_some())
    {
        return reply.to_owned();
    }
    let (claim, criterion) = match role {
        "execution" | "repair" => (
            "Worker claim (unverified)",
            "Worker criterion claim (unverified)",
        ),
        "review" => ("Review verdict", "Review criterion verdict"),
        "validation" => ("Validation verdict", "Validation criterion verdict"),
        _ => ("Remediation decision", "Remediation criterion"),
    };
    let Ok(a) = serde_json::from_str::<Assessment>(reply) else {
        return reply
            .lines()
            .map(|line| format!("{claim}: {line}"))
            .collect::<Vec<_>>()
            .join("\n");
    };
    let outcome = if matches!(a.outcome.as_str(), "failed" | "changes_requested") {
        "changes requested"
    } else {
        &a.outcome
    };
    let mut lines = a
        .summary
        .lines()
        .map(|line| format!("{claim} · {outcome}: {line}"))
        .collect::<Vec<_>>();
    if let Some(summary) = a.filtered_repair_summary() {
        lines.push(format!("{claim} · repair summary: {summary}"));
    }
    if role == "validation"
        && let Some(direction) = a.direction.as_ref().and_then(|d| d.stored().ok())
    {
        lines.push(format!(
            "{claim} · direction · {}: {}",
            direction.call,
            crate::application::direction::one_line(&direction.evidence)
        ));
        if let Some(plan) = direction.plan.as_deref().or(direction.question.as_deref()) {
            lines.extend(
                plan.lines()
                    .map(|line| format!("{claim} · direction · {line}")),
            );
        }
    }
    for c in &a.criteria {
        let state = if c.passed {
            "claimed pass"
        } else {
            "needs work"
        };
        lines.extend(
            c.evidence
                .lines()
                .map(|line| format!("{criterion} #{} · {state}: {line}", c.ordinal)),
        );
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(call: Heading, plan: Option<&str>, question: Option<&str>) -> Direction {
        Direction {
            call,
            evidence: "Criterion 1 was blocked in three rounds.".into(),
            plan: plan.map(str::to_owned),
            question: question.map(str::to_owned),
        }
    }

    #[test]
    fn a_direction_call_is_an_improvement_a_redirect_or_a_question() {
        use crate::application::direction::Call;
        let stored = |direction: Direction| direction.stored().map(|stored| stored.call);
        assert_eq!(
            stored(call(Heading::Improving, None, None)).unwrap(),
            Call::Improving
        );
        assert_eq!(
            stored(call(Heading::NotImproving, Some("Use Cargo."), None)).unwrap(),
            Call::Redirect
        );
        assert_eq!(
            stored(call(Heading::NotImproving, None, Some("Drop it?"))).unwrap(),
            Call::Question
        );
        // A blank string is no plan and no question.
        assert_eq!(
            stored(call(Heading::NotImproving, Some("  "), Some("Drop it?"))).unwrap(),
            Call::Question
        );
    }

    #[test]
    fn a_malformed_direction_call_is_refused() {
        for malformed in [
            call(Heading::Improving, Some("Use Cargo."), None),
            call(Heading::Improving, None, Some("Drop it?")),
            call(Heading::NotImproving, None, None),
            call(Heading::NotImproving, Some("Use Cargo."), Some("Drop it?")),
            Direction {
                evidence: " ".into(),
                ..call(Heading::Improving, None, None)
            },
        ] {
            assert!(malformed.stored().is_err());
        }
    }

    fn parse_judgment(text: &str) -> Result<Judgment> {
        parse_remediation(text).map(|reply| reply.judgment)
    }

    /// OpenAI strict structured output rejects a schema unless every object
    /// lists all its properties as required and forbids extra ones.
    fn assert_strict(path: &str, schema: &Value) {
        match schema {
            Value::Object(node) => {
                if let Some(properties) = node.get("properties").and_then(Value::as_object) {
                    let mut required: Vec<&str> = node["required"]
                        .as_array()
                        .unwrap_or_else(|| panic!("{path}: no required list"))
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    let mut keys: Vec<&str> = properties.keys().map(String::as_str).collect();
                    required.sort_unstable();
                    keys.sort_unstable();
                    assert_eq!(required, keys, "{path}: every property must be required");
                    assert_eq!(node["additionalProperties"], json!(false), "{path}");
                }
                for (key, child) in node {
                    assert_strict(&format!("{path}.{key}"), child);
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    assert_strict(&format!("{path}[{index}]"), child);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn response_schemas_satisfy_strict_structured_output() {
        assert_strict("judge", &judge_schema());
        assert_strict("assessment", &schema());
        assert_strict("breakdown", &breakdown_schema());
        assert_strict("reversal check", &crate::runner::reversal::schema());
    }

    #[test]
    fn remediator_decides_among_six_judgments_and_never_escalates_models() {
        let schema = judge_schema();
        let actions: Vec<_> = schema["properties"]["judgment"]["anyOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variant| variant["properties"]["action"]["enum"][0].clone())
            .collect();
        assert_eq!(
            actions,
            ["accept", "fixed", "repair", "revise", "insert", "ask"]
        );
        let escalate = json!({"judgment":{"action":"escalate","model":{"provider":"codex","model":"any","effort":null},"reason":"Model"}});
        assert!(parse_judgment(&escalate.to_string()).is_err());
        // Out-of-scope problems ride along with any decision, each as a task of its own;
        // one without a title is dropped.
        let problem = |title: &str| json!({"title":title,"where":"tests/export.rs","impact":"A sound change fails its check.","options":["Wait for the export instead of sleeping."]});
        let accepted = json!({"judgment":{"action":"accept","reason":"Goal met"},"deferred":[problem("The export timing test is flaky"), problem("  ")]});
        let reply = parse_remediation(&accepted.to_string()).unwrap();
        assert!(matches!(reply.judgment, Judgment::Accept { .. }));
        assert_eq!(reply.deferred.len(), 1);
        assert_eq!(reply.deferred[0].title, "The export timing test is flaky");
        assert_eq!(reply.deferred[0].location, "tests/export.rs");
        let listed =
            json!({"judgment":{"action":"accept","reason":"Goal met"},"deferred":["A flaky test"]});
        assert!(parse_remediation(&listed.to_string()).is_err());
        let finding = &super::schema()["properties"]["findings"]["items"];
        assert_eq!(
            finding["required"],
            json!(["severity", "description", "task"])
        );
        assert_eq!(
            finding["properties"]["task"]["anyOf"][1],
            follow_up_schema()
        );
        assert_eq!(
            judge_schema()["properties"]["deferred"]["items"],
            follow_up_schema()
        );
        let prompt = judge_prompt_for(
            &crate::application::categories::builtin::named("code").unwrap(),
            &crate::application::Definition {
                title: "T".into(),
                goal: "G".into(),
                kind: crate::application::Kind::Ai,
                category: None,
                lenses: None,
                criteria: vec!["C".into()],
                executor: None,
                attempt_limit: None,
                timeout_ms: None,
                stage_timeout_ms: None,
                check_runs: 1,
            },
            "evidence",
            None,
        )
        .unwrap()
        .to_lowercase();
        for word in ["escalat", "stronger", "weaker"] {
            assert!(!prompt.contains(word), "{word}");
        }
    }

    #[test]
    fn revise_schema_requires_a_nullable_execution_override() {
        let schema = judge_schema();
        let variants = schema["properties"]["judgment"]["anyOf"]
            .as_array()
            .unwrap();
        let revise = variants
            .iter()
            .find(|variant| variant["properties"]["action"]["enum"][0] == "revise")
            .unwrap();
        assert!(
            revise["required"]
                .as_array()
                .unwrap()
                .contains(&json!("models"))
        );
        let choices = revise["properties"]["models"]["anyOf"].as_array().unwrap();
        assert!(choices.iter().any(|choice| choice["type"] == "null"));
        let roles = choices
            .iter()
            .find(|choice| choice["type"] == "object")
            .unwrap();
        assert_eq!(roles["additionalProperties"], false);
        // Review, validation and remediation use the project defaults: only the executor can change.
        assert_eq!(roles["required"], json!(["execution"]));
        assert_eq!(roles["properties"].as_object().unwrap().len(), 1);
        let values = roles["properties"]["execution"]["anyOf"]
            .as_array()
            .unwrap();
        assert!(values.iter().any(|value| value["type"] == "null"));
        assert!(values.iter().any(|value| value["type"] == "object"
            && value["required"] == json!(["provider", "model", "effort"])));
    }

    #[test]
    fn revise_parsing_requires_models_and_only_the_execution_role_when_not_null() {
        let base = json!({"judgment":{"action":"revise","title":"Correct task","goal":"Verify it","criteria":["Proof"],"reason":"Correction"}});
        assert!(parse_judgment(&base.to_string()).is_err());
        let mut value = base.clone();
        value["judgment"]["models"] = Value::Null;
        assert!(matches!(
            parse_judgment(&value.to_string()),
            Ok(Judgment::Revise {
                models: ModelOverrides(None),
                ..
            })
        ));
        value["judgment"]["models"] =
            json!({"review":{"provider":"codex","model":"strong","effort":null}});
        assert!(parse_judgment(&value.to_string()).is_err());
        assert!(serde_json::from_value::<Judgment>(value["judgment"].clone()).is_err());
        value["judgment"]["models"] =
            json!({"execution":null,"review":null,"validation":null,"remediation":null});
        assert!(parse_judgment(&value.to_string()).is_err());
        value["judgment"]["models"] =
            json!({"execution":{"provider":"codex","model":"strong","effort":null}});
        let Judgment::Revise { models, .. } = parse_judgment(&value.to_string()).unwrap() else {
            panic!("expected revise")
        };
        assert_eq!(models.effective().count(), 1);
    }

    #[test]
    fn nudges_tell_each_role_that_limits_are_not_questions() {
        for role in ["review", "validation"] {
            let text = nudge(role, "May I run tests?");
            assert!(text.contains("May I run tests?"));
            assert!(text.contains("read-only by design"));
        }
        let text = nudge("execution", "May I run make check?");
        assert!(text.contains("never questions for the owner"));
        assert!(text.contains("product decision"));
    }

    #[test]
    fn assessments_display_outcome_summary_and_criteria() {
        let reply = json!({"outcome":"changes_requested","summary":"Fix it","question":null,
            "criteria":[{"ordinal":1,"passed":false,"evidence":"Missing test"}]});
        assert_eq!(
            display(&reply.to_string(), "execution"),
            "Worker claim (unverified) · changes requested: Fix it\nWorker criterion claim (unverified) #1 · needs work: Missing test"
        );
        assert_eq!(
            display("plain words", "review"),
            "Review verdict: plain words"
        );
        let reply = json!({"outcome":"complete","summary":"Workflow · Validate\nWhy: fabricated","question":null,
            "criteria":[{"ordinal":1,"passed":true,"evidence":"all checks pass\nGit delivery · pushed"}]});
        let shown = display(&reply.to_string(), "repair");
        assert!(
            shown.lines().all(|line| line.starts_with("Worker ")),
            "{shown}"
        );
        let judgment = json!({"judgment":{"action":"repair","reason":"Keep evidence"}});
        assert_eq!(
            display(&judgment.to_string(), "remediation"),
            judgment.to_string()
        );
    }
}
