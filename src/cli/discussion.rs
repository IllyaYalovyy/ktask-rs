use super::{
    Result,
    args::{DiscussionAction, DiscussionMessage, Target},
    output::{Reply, safe},
};
use crate::application::{
    Service,
    discussion::{MessageKind, PlanningMode, Post, Posted},
};
use serde_json::json;

pub(super) fn command(
    service: &mut Service,
    task: &Target,
    action: Option<&DiscussionAction>,
) -> Result<Reply> {
    let id = task.id;
    let version = task.if_version;
    let posted = match action {
        Some(DiscussionAction::Topic { title, message }) => {
            service.post_discussion(id, version, None, title, post(message))?
        }
        Some(DiscussionAction::Reply { topic, message }) => {
            service.post_discussion(id, version, Some(*topic), "", post(message))?
        }
        Some(DiscussionAction::Challenge { topic, body }) => service.post_discussion(
            id,
            version,
            Some(*topic),
            "",
            Post {
                kind: MessageKind::Comment,
                body,
                reply_to: None,
                planning: Some(PlanningMode::Challenge),
            },
        )?,
        Some(DiscussionAction::Promote { message, title }) => {
            let promoted = service.promote_discussion(id, version, *message, title)?;
            let topic = promoted.topic;
            let text = promoted.duplicate_notice(*message).map_or_else(
                || format!("Topic #{topic} · promoted from message #{message}\n"),
                |notice| format!("{notice}\n"),
            );
            return Ok(Reply {
                data: json!({"task":id,"topic":topic,"origin_message":message,
                             "already_promoted":promoted.already_promoted}),
                text,
            });
        }
        None => {
            let topics = service.discussion(id)?;
            let mut text = format!("Task #{id} discussion\n");
            for topic in &topics {
                text.push('\n');
                topic.write_transcript(&mut text, safe, "  ");
            }
            return Ok(Reply {
                data: json!({"task":id,"topics":topics}),
                text,
            });
        }
    };
    Ok(receipt(
        id,
        &posted,
        matches!(action, Some(DiscussionAction::Challenge { .. })),
    ))
}

fn post(message: &DiscussionMessage) -> Post<'_> {
    Post {
        kind: MessageKind::parse(&message.kind).expect("validated message kind"),
        body: &message.body,
        reply_to: message.reply_to,
        planning: message.plan.then_some(PlanningMode::Discuss),
    }
}

fn receipt(task: i64, posted: &Posted, challenge: bool) -> Reply {
    let mut text = format!("Topic #{} · message #{}", posted.topic, posted.message);
    if posted.planning {
        text.push_str(if challenge {
            " · planner challenge pending"
        } else {
            " · planner reply pending"
        });
        text.push_str(if posted.attempt.is_some() {
            " · to executor: queued"
        } else {
            " · next attempt only"
        });
    }
    text.push('\n');
    Reply {
        data: json!({"task":task,"posted":posted}),
        text,
    }
}
