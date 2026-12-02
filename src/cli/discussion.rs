use super::{
    Result,
    args::{DiscussionAction, DiscussionMessage, Target},
    output::{Reply, safe},
};
use crate::application::{
    Service,
    discussion::{Message, MessageKind, PlanningMode, Post, Posted},
};
use serde_json::json;
use std::fmt::Write;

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
            let topic = service.promote_discussion(id, version, *message, title)?;
            return Ok(Reply {
                data: json!({"task":id,"topic":topic,"origin_message":message}),
                text: format!("Topic #{topic} · promoted from message #{message}\n"),
            });
        }
        None => {
            let topics = service.discussion(id)?;
            let mut text = format!("Task #{id} discussion\n");
            for topic in &topics {
                writeln!(text, "\nTopic #{} · {}", topic.id, safe(&topic.title)).unwrap();
                if let Some(origin) = &topic.origin {
                    writeln!(text, "Promoted from topic #{}", origin.topic).unwrap();
                    write_message(&mut text, &origin.message);
                }
                for message in &topic.messages {
                    write_message(&mut text, message);
                }
            }
            return Ok(Reply {
                data: json!({"task":id,"topics":topics}),
                text,
            });
        }
    };
    Ok(receipt(id, &posted))
}

fn post(message: &DiscussionMessage) -> Post<'_> {
    Post {
        kind: MessageKind::parse(&message.kind).expect("validated message kind"),
        body: &message.body,
        reply_to: message.reply_to,
        planning: message.plan.then_some(PlanningMode::Discuss),
    }
}

fn receipt(task: i64, posted: &Posted) -> Reply {
    let mut text = format!("Topic #{} · message #{}", posted.topic, posted.message);
    if posted.planning {
        text.push_str(" · planner queued");
    }
    if let Some(attempt) = posted.attempt {
        write!(text, " · attempt #{attempt} queued").unwrap();
    }
    text.push('\n');
    Reply {
        data: json!({"task":task,"posted":posted}),
        text,
    }
}

fn write_message(text: &mut String, message: &Message) {
    writeln!(text, "  {}", safe(&message.heading())).unwrap();
    for line in message.body.lines() {
        writeln!(text, "    {}", safe(line)).unwrap();
    }
    if let Some(problem) = &message.planner_error {
        writeln!(text, "    {}", safe(problem)).unwrap();
    }
}
