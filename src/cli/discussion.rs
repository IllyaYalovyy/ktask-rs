use super::{
    Result,
    args::{DiscussionAction, Target},
    output::{Reply, safe},
};
use crate::{
    application::{Service, brief::Brief, discussion::Topic},
    presentation::task_text::brief_text,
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
    Ok(Reply {
        text: format!("Topic #{} · message #{}\n", posted.topic, posted.message),
        data: json!({"task":task.id,"posted":posted}),
    })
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
