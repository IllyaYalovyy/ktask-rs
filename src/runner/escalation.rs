//! The planner revises a task from the owner's reply to its question. Whoever posts the reply
//! asks at once, and the runner and the observer ask again for one that was not acted on, so
//! the reply is the only thing the owner does.
use super::{
    agent::{self, ReadOnlyTurn},
    brief, process, reversal,
};
use crate::{
    application::{
        Actor, ActorKind, Definition, ModelConfig, Service, escalation::Answered, now_ms,
        ops::Call, require,
    },
    instance::Paths,
    storage::{Error, Result, usage::TokenUsage},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revised {
    title: String,
    goal: String,
    criteria: Vec<String>,
    reason: String,
}

/// Which replies a caller acts on. A reply the planner already failed on is asked about again
/// only where that cannot repeat by itself: a new run, or the boundary between two tasks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Replies {
    Untried,
    All,
}

/// Revises every task of the project whose question has a reply. Nothing here stops work: a
/// failure keeps the question open with its reason. Returns whether a task became ready.
pub(crate) fn answer_replies(
    service: &mut Service,
    paths: &Paths,
    replies: Replies,
    mut go_on: impl FnMut() -> bool,
) -> bool {
    let tasks = match service.answered_escalations() {
        Ok(tasks) => tasks,
        Err(error) => {
            note!("planner: could not read owner replies ({error})");
            return false;
        }
    };
    let mut revised = false;
    for task in tasks {
        if !go_on() {
            break;
        }
        match answer(service, paths, task, replies, &mut go_on) {
            Ok(done) => revised |= done,
            Err(error) => note!("planner: task #{task} not revised ({error})"),
        }
    }
    revised
}

fn answer(
    service: &mut Service,
    paths: &Paths,
    task: i64,
    replies: Replies,
    go_on: &mut impl FnMut() -> bool,
) -> Result<bool> {
    let directory = paths.state.join("escalations");
    fs::create_dir_all(&directory)?;
    // One planner per question: whoever holds it acts on the newest reply.
    let _lease = match process::lock(&directory.join(format!("{task}.lock"))) {
        Ok(lease) => lease,
        Err(Error::Conflict(reason)) if reason == process::WORKSPACE_BUSY => return Ok(false),
        Err(error) => return Err(error),
    };
    // A reply that arrives while the planner writes is read in the next round.
    while go_on() {
        brief::refresh(service, paths, task, |_| Ok(go_on()));
        let Some(asked) = service.answered_escalation(task)? else {
            return Ok(false);
        };
        if asked.failed && replies == Replies::Untried {
            return Ok(false);
        }
        match revise(service, paths, &asked, go_on) {
            Ok(Some(true)) => {
                // One that cannot be checked here stays due for the runner.
                let _ = reversal::check_due(service, paths, |_| go_on());
                return Ok(true);
            }
            Ok(Some(false)) => continue,
            Ok(None) => return Ok(false),
            Err(error) => {
                service.record_reply_failure(&asked, &error.to_string())?;
                return Ok(false);
            }
        }
    }
    Ok(false)
}

/// None when the caller stopped the planner; false when what it read has changed since.
fn revise(
    service: &mut Service,
    paths: &Paths,
    asked: &Answered,
    go_on: &mut impl FnMut() -> bool,
) -> Result<Option<bool>> {
    let model = agent::planning_model(service, "Configure a planning model first")?;
    let prompt = prompt(service, asked)?;
    let started = now_ms();
    let mut usage = None;
    let response = agent::readonly_proposal_observed(
        ReadOnlyTurn {
            name: "planner",
            model: &model,
            schema: schema(),
            prompt,
            timeout: TIMEOUT,
        },
        paths,
        &service.project_root()?,
        |_| Ok(()),
        || Ok(go_on()),
        &mut usage,
    );
    if !go_on() {
        return Ok(None);
    }
    let revised = response.and_then(|response| parse(&response));
    record_call(service, asked, &model, started, &revised, usage)?;
    let revised = revised?;
    let definition = Definition {
        title: revised.title.trim().into(),
        goal: revised.goal.trim().into(),
        criteria: revised
            .criteria
            .iter()
            .map(|c| c.trim().to_owned())
            .collect(),
        ..asked.draft.definition.clone()
    };
    let planner = Actor {
        kind: ActorKind::Ai,
        name: format!("planner {}", model.identifier()),
    };
    service
        .revise_from_reply(asked, &definition, &planner, revised.reason.trim())
        .map(Some)
}

fn record_call(
    service: &Service,
    asked: &Answered,
    model: &ModelConfig,
    started_at_ms: i64,
    result: &Result<Revised>,
    usage: Option<(TokenUsage, Option<i64>)>,
) -> Result<()> {
    let error = result.as_ref().err().map(ToString::to_string);
    service.record_task_call(
        "planning",
        &Call {
            task: asked.task.id,
            revision: asked.draft.number,
            model,
            started_at_ms,
            error: error.as_deref(),
            usage,
        },
    )
}

fn prompt(service: &Service, asked: &Answered) -> Result<String> {
    let task = asked.task.id;
    let definition = &asked.draft.definition;
    let mut discussion = String::new();
    for topic in service.discussion(task)? {
        if topic.id == asked.topic {
            topic.write_transcript(&mut discussion, str::to_owned, "");
        }
    }
    let brief = service.brief_prompt(task, service.brief_version(task)?)?;
    Ok(format!(
        "You are the planner. This task asked its owner a question and the owner replied. Revise the task so that the next run can do the work with that answer. You may inspect project files with read-only tools; do not edit files or run commands. Apply the reply within the owner's intent: keep the goal and every acceptance criterion except where the reply changes them, and make the task stand on its own, stating the decision the reply made. Do not ask anything further; decide what the reply leaves open and say so in the goal. Return title, goal, criteria and reason: one sentence saying what reply #{reply} decided.\n\nTask #{task}: {title}\nGoal: {goal}\nCriteria: {criteria}\n\nQuestion asked: {question}\nIts discussion topic:\n{discussion}\n{brief}",
        reply = asked.reply,
        title = definition.title,
        goal = definition.goal,
        criteria = serde_json::to_string(&definition.criteria).expect("criteria serialization"),
        question = asked.question,
    ))
}

fn schema() -> Value {
    let text = json!({"type":"string"});
    json!({"type":"object","additionalProperties":false,
        "required":["title","goal","criteria","reason"],
        "properties":{"title":text,"goal":text,"reason":text,
            "criteria":{"type":"array","minItems":1,"items":text}}})
}

fn parse(response: &str) -> Result<Revised> {
    let revised: Revised = serde_json::from_str(response)
        .map_err(|error| Error::Conflict(format!("Invalid planner revision: {error}")))?;
    require(
        [&revised.title, &revised.goal, &revised.reason]
            .into_iter()
            .chain(&revised.criteria)
            .all(|text| !text.trim().is_empty())
            && !revised.criteria.is_empty(),
        "The planner revision is incomplete",
    )?;
    Ok(revised)
}
