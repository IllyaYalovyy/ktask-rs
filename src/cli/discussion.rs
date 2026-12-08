use super::{
    Result,
    args::{DiscussionAction, Target},
    output::{Reply, safe},
};
use crate::{
    application::{Service, brief::Brief, discussion::Topic},
    presentation::task_text::brief_text,
    runner::escalation::{Replies, answer_replies},
};
use serde_json::json;

pub(super) fn command(
    service: &mut Service,
    paths: &crate::instance::Paths,
    task: &Target,
    action: &DiscussionAction,
) -> Result<Reply> {
    let (topic, title, body) = match action {
        DiscussionAction::Topic { title, body } => (None, title.as_str(), body),
        DiscussionAction::Reply { topic, body } => (Some(*topic), "", body),
    };
    let posted = service.post_discussion(task.id, task.if_version, topic, title, body)?;
    // The message is stored; ops briefs it before this command returns.
    crate::runner::brief::refresh(service, paths, task.id, |_| Ok(true));
    let mut reply = Reply {
        text: format!("Topic #{} · message #{}\n", posted.topic, posted.message),
        data: json!({"task":task.id,"posted":posted}),
    };
    if service.answered_escalation(task.id)?.is_some() {
        revise(service, paths, task.id, &mut reply)?;
    }
    Ok(reply)
}

/// The reply answered the task's question: the planner acts on it before this command returns.
fn revise(
    service: &mut Service,
    paths: &crate::instance::Paths,
    task: i64,
    reply: &mut Reply,
) -> Result<()> {
    answer_replies(service, paths, Replies::All, || true);
    let asking = service.task(task)?.and_then(|task| task.escalation);
    reply.data["ready"] = json!(asking.is_none());
    if asking.is_some() {
        reply
            .text
            .push_str("The planner could not revise the task yet; it will try again\n");
        return Ok(());
    }
    reply
        .text
        .push_str(&format!("The planner revised task #{task}; it is ready\n"));
    if let Err(error) = crate::runner::continue_after_intervention(service, paths) {
        let message = error.to_string();
        reply.data["continuation_error"] = json!(message);
        reply
            .text
            .push_str(&format!("Continuation could not be confirmed: {message}\n"));
    }
    Ok(())
}

pub(super) fn transcript(id: i64, brief: Option<&Brief>, topics: &[Topic]) -> Reply {
    let mut text = format!("Task #{id} discussion\n");
    if let Some(brief) = brief {
        text.push('\n');
        text.push_str(&brief_text(brief, safe));
    }
    for topic in topics {
        text.push('\n');
        topic.write_transcript(&mut text, safe, "  ");
    }
    Reply {
        data: json!({"task":id,"brief":brief,"topics":topics}),
        text,
    }
}
