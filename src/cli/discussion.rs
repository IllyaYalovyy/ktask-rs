use super::{
    Result,
    args::{DiscussionAction, Target},
    output::{Reply, safe},
};
use crate::application::{Service, discussion::Topic};
use serde_json::json;

pub(super) fn command(
    service: &mut Service,
    task: &Target,
    action: &DiscussionAction,
) -> Result<Reply> {
    let (topic, title, body) = match action {
        DiscussionAction::Topic { title, body } => (None, title.as_str(), body),
        DiscussionAction::Reply { topic, body } => (Some(*topic), "", body),
    };
    let posted = service.post_discussion(task.id, task.if_version, topic, title, body)?;
    Ok(Reply {
        text: format!("Topic #{} · message #{}\n", posted.topic, posted.message),
        data: json!({"task":task.id,"posted":posted}),
    })
}

pub(super) fn transcript(id: i64, topics: &[Topic]) -> Reply {
    let mut text = format!("Task #{id} discussion\n");
    for topic in topics {
        text.push('\n');
        topic.write_transcript(&mut text, safe, "  ");
    }
    Reply {
        data: json!({"task":id,"topics":topics}),
        text,
    }
}
