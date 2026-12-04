use crate::{
    application::{
        Service,
        discussion::{DISCUSSION_TASK_CHANGED, MessageKind, PlanningMode, Post, Topic},
    },
    dialog::{Dialog, DialogKind, Field},
    instance::Paths,
    storage::Error,
};
use std::fmt::Write;

const TOPIC: &str = "Topic";
const TITLE: &str = "Topic title";
const ACTION: &str = "Action";
const KIND: &str = "Message kind";
const MESSAGE: &str = "Message";
const REPLY_TO: &str = "Reply to message # (optional)";
const SOURCE: &str = "Source message #";

#[derive(Clone, Copy)]
pub(crate) enum Edit {
    New,
    Reply(i64),
    Plan(i64, PlanningMode),
    Promote,
}

pub(crate) fn open(service: &Service, task: i64) -> Result<(Dialog, bool), String> {
    let topics = service.discussion(task).map_err(|e| e.to_string())?;
    let dialog = browser(task, None, &topics);
    let marked = service
        .mark_discussion_seen(task, &topics)
        .map_err(|e| e.to_string())?;
    Ok((dialog, marked))
}

pub(crate) fn show_topic(
    service: &Service,
    task: i64,
    selected: Option<i64>,
) -> Result<Dialog, String> {
    let topics = service.discussion(task).map_err(|e| e.to_string())?;
    Ok(browser(task, selected, &topics))
}

fn browser(task: i64, selected: Option<i64>, topics: &[Topic]) -> Dialog {
    let selected_topic = topics.iter().find(|topic| Some(topic.id) == selected);
    let (operations, primary): (&[&str], _) = if topics.is_empty() {
        (&["New topic", "Knowledge"], "New topic")
    } else if selected_topic.is_some() {
        (
            &[
                "Reply",
                "Ask planner",
                "Challenge",
                "Promote",
                "All topics",
                "New topic",
                "Knowledge",
            ],
            "Reply",
        )
    } else {
        (
            &["Open topic", "New topic", "Promote", "Knowledge"],
            "Open topic",
        )
    };
    let options: Vec<_> = topics.iter().map(topic_label).collect();
    let mut fields = vec![Field::choice(ACTION, operations, primary)];
    if selected_topic.is_none() && !options.is_empty() {
        let choices: Vec<_> = options.iter().map(String::as_str).collect();
        fields.push(Field::choice(TOPIC, &choices, &options[0]));
    }
    Dialog::new(
        DialogKind::Discussion {
            task,
            topic: selected,
        },
        &format!("Task #{task} · Discussion"),
        &body(topics, selected_topic),
        fields,
    )
}

pub(crate) fn refresh(service: &Service, dialog: &mut Dialog) -> Result<bool, String> {
    let DialogKind::Discussion { task, topic } = dialog.kind else {
        return Ok(false);
    };
    let topics = service.discussion(task).map_err(|e| e.to_string())?;
    let selected = topics.iter().find(|entry| Some(entry.id) == topic);
    if selected.is_none() {
        let available = topics.iter().map(topic_label).collect::<Vec<_>>();
        let known = dialog
            .fields
            .get(1)
            .map_or(&[][..], |field| field.choices.as_slice());
        if known != available {
            let topic = optional_value(dialog, TOPIC).to_owned();
            let action = dialog.get(ACTION).to_owned();
            let focus = dialog.focus;
            *dialog = browser(task, None, &topics);
            if let Some(field) = dialog.fields.get_mut(1)
                && field.choices.contains(&topic)
            {
                field.value = topic;
                dialog.focus = focus.min(1);
            }
            if dialog.fields[0].choices.contains(&action) {
                dialog.fields[0].value = action;
            }
            return Ok(true);
        }
    }
    let new_body = body(&topics, selected);
    if new_body == dialog.body {
        return Ok(false);
    }
    dialog.body = new_body;
    Ok(true)
}

pub(crate) fn apply(
    service: &mut Service,
    paths: &Paths,
    dialog: &mut Dialog,
) -> Result<(), String> {
    if let DialogKind::Discussion { task, topic } = dialog.kind {
        *dialog = browse(service, task, topic, dialog)?;
        return Ok(());
    }
    let DialogKind::DiscussionEdit {
        task,
        version,
        edit,
    } = dialog.kind
    else {
        unreachable!("discussion form")
    };
    let post = |kind, reply_to, planning| Post {
        kind,
        body: dialog.get(MESSAGE),
        reply_to,
        planning,
    };
    let mut save_message = |topic, title, post| {
        let posted = service.post_discussion(task, Some(version), topic, title, post)?;
        if posted.planning {
            crate::runner::observer::ensure(paths);
        }
        Ok((posted.topic, None))
    };
    let saved = match edit {
        Edit::New => save_message(
            None,
            dialog.get(TITLE),
            post(owner_kind(dialog)?, None, None),
        ),
        Edit::Reply(topic) => {
            let reply_to = dialog.get(REPLY_TO);
            let reply_to = (!reply_to.is_empty())
                .then(|| number(reply_to))
                .transpose()?;
            save_message(Some(topic), "", post(owner_kind(dialog)?, reply_to, None))
        }
        Edit::Plan(topic, PlanningMode::Discuss) => save_message(
            Some(topic),
            "",
            post(MessageKind::Question, None, Some(PlanningMode::Discuss)),
        ),
        Edit::Plan(topic, PlanningMode::Challenge) => save_message(
            Some(topic),
            "",
            post(MessageKind::Comment, None, Some(PlanningMode::Challenge)),
        ),
        Edit::Promote => {
            let source = number(dialog.get(SOURCE))?;
            service
                .promote_discussion(task, Some(version), source, dialog.get(TITLE))
                .map(|receipt| (receipt.topic, receipt.duplicate_notice(source)))
        }
    };
    let (topic, notice) = match saved {
        Ok(receipt) => receipt,
        Err(Error::Conflict(message)) if message == DISCUSSION_TASK_CHANGED => {
            if let Ok(current) = service.discussion_version(task)
                && current != version
            {
                dialog.kind = DialogKind::DiscussionEdit {
                    task,
                    version: current,
                    edit,
                };
                return Err("Task changed while you were editing. Save again to use the current task version.".into());
            }
            return Err(message);
        }
        Err(error) => return Err(error.to_string()),
    };
    *dialog = show_topic(service, task, Some(topic))?;
    if let Some(notice) = notice {
        dialog.error = notice;
    }
    Ok(())
}

fn browse(
    service: &Service,
    task: i64,
    topic: Option<i64>,
    dialog: &Dialog,
) -> Result<Dialog, String> {
    let selected = || topic.ok_or_else(|| "Open a topic first".to_owned());
    let edit = match dialog.get(ACTION) {
        "All topics" => return show_topic(service, task, None),
        "Open topic" => return show_topic(service, task, Some(chosen_topic(dialog)?)),
        "Knowledge" => return crate::knowledge_ui::open(service, task, topic, ""),
        "New topic" => Edit::New,
        "Reply" => Edit::Reply(selected()?),
        "Ask planner" => Edit::Plan(selected()?, PlanningMode::Discuss),
        "Challenge" => Edit::Plan(selected()?, PlanningMode::Challenge),
        "Promote" => Edit::Promote,
        _ => return Err("Choose a discussion action".into()),
    };
    let version = service
        .discussion_version(task)
        .map_err(|e| e.to_string())?;
    let topics = match edit {
        Edit::Reply(_) | Edit::Promote => service.discussion(task).map_err(|e| e.to_string())?,
        _ => Vec::new(),
    };
    let topic = if matches!(edit, Edit::Promote) && topic.is_none() {
        Some(chosen_topic(dialog)?)
    } else {
        topic
    };
    let selected = topics.iter().find(|entry| Some(entry.id) == topic);
    Ok(editor(task, version, edit, selected))
}

fn owner_kind(dialog: &Dialog) -> Result<MessageKind, String> {
    MessageKind::parse(dialog.get(KIND)).ok_or_else(|| "Choose a message kind".into())
}

fn editor(task: i64, version: i64, edit: Edit, context: Option<&Topic>) -> Dialog {
    let kind_field = |include_answer| {
        let choices: Vec<_> = MessageKind::OWNER
            .iter()
            .filter(|&&kind| include_answer || kind != MessageKind::Answer)
            .map(|kind| kind.as_str())
            .collect();
        Field::choice(KIND, &choices, MessageKind::Comment.as_str())
    };
    let (title, body, fields) = match edit {
        Edit::New => (
            "New topic".into(),
            "Start an independent discussion.".into(),
            vec![
                Field::text(TITLE, ""),
                kind_field(false),
                Field::multiline(MESSAGE, ""),
            ],
        ),
        Edit::Reply(topic) => (
            format!("Reply to topic #{topic}"),
            reply_instructions(context),
            vec![
                kind_field(true),
                Field::text(REPLY_TO, ""),
                Field::multiline(MESSAGE, ""),
            ],
        ),
        Edit::Plan(topic, PlanningMode::Discuss) => (
            format!("Ask planner · topic #{topic}"),
            "The planner replies in this topic.".into(),
            vec![Field::multiline(MESSAGE, "")],
        ),
        Edit::Plan(topic, PlanningMode::Challenge) => (
            format!("Challenge · topic #{topic}"),
            "Describe the task or proposed design for the planner to challenge.".into(),
            vec![Field::multiline(MESSAGE, "")],
        ),
        Edit::Promote => {
            let newest = context.and_then(|topic| {
                topic
                    .messages
                    .last()
                    .or_else(|| topic.origin.as_ref().map(|origin| origin.message.as_ref()))
            });
            let source = newest.map_or_else(String::new, |message| message.id.to_string());
            (
                "Promote message".into(),
                "The new topic links to the original message and thread.".into(),
                vec![Field::text(SOURCE, &source), Field::text(TITLE, "")],
            )
        }
    };
    Dialog::new(
        DialogKind::DiscussionEdit {
            task,
            version,
            edit,
        },
        &title,
        &body,
        fields,
    )
}

fn reply_instructions(topic: Option<&Topic>) -> String {
    let mut body = "Use the question's message ID when posting an answer.".to_owned();
    if let Some(topic) = topic {
        for entry in topic
            .messages
            .iter()
            .rev()
            .chain(topic.origin.iter().map(|origin| origin.message.as_ref()))
        {
            let first = entry.body.lines().next().unwrap_or_default();
            write!(
                body,
                "\n#{} · {} · {}",
                entry.id,
                entry.kind,
                visible(first)
            )
            .unwrap();
        }
    }
    body
}

fn number(value: &str) -> Result<i64, String> {
    value
        .trim()
        .trim_start_matches('#')
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| "Enter a positive message or topic ID".into())
}

fn optional_value<'a>(dialog: &'a Dialog, label: &str) -> &'a str {
    dialog
        .fields
        .iter()
        .find(|field| field.label == label)
        .map_or("", |field| field.value.trim())
}

fn chosen_topic(dialog: &Dialog) -> Result<i64, String> {
    number(
        dialog
            .get(TOPIC)
            .split_whitespace()
            .next()
            .unwrap_or_default(),
    )
}

fn topic_label(topic: &Topic) -> String {
    format!("#{} · {}", topic.id, visible(&topic.title))
}

fn body(topics: &[Topic], topic: Option<&Topic>) -> String {
    let Some(topic) = topic else {
        return if topics.is_empty() {
            "No topics yet.".into()
        } else {
            topics
                .iter()
                .map(|topic| {
                    let mut line = topic_label(topic);
                    if let Some(origin) = &topic.origin {
                        write!(
                            line,
                            " · from topic #{} message #{}",
                            origin.topic, origin.message.id
                        )
                        .unwrap();
                    }
                    line
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
    };
    let mut output = String::new();
    topic.write_transcript(&mut output, visible, "");
    output.trim_end().to_owned()
}

fn visible(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}
