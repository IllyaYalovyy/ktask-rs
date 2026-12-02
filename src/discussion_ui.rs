use crate::{
    application::{
        Service,
        discussion::{Message, MessageKind, PlanningMode, Post, Topic},
    },
    dialog::{Dialog, DialogKind, Field},
    instance::Paths,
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

pub(crate) fn open(service: &Service, task: i64, selected: Option<i64>) -> Result<Dialog, String> {
    let topics = service.discussion(task).map_err(|e| e.to_string())?;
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
                "Open topic",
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
    if !options.is_empty() {
        let choices: Vec<_> = options.iter().map(String::as_str).collect();
        let selection = selected_topic
            .map(topic_label)
            .unwrap_or_else(|| options[0].clone());
        fields.push(Field::choice(TOPIC, &choices, &selection));
    }
    Ok(Dialog::new(
        DialogKind::Discussion {
            task,
            topic: selected,
        },
        &format!("Task #{task} · Discussion"),
        &body(&topics, selected_topic),
        fields,
    ))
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
            *dialog = open(service, task, None)?;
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
    let (task, version, edit) = match dialog.kind {
        DialogKind::Discussion { task, topic } => {
            let action = dialog.get(ACTION);
            let edit = match action {
                "All topics" => {
                    *dialog = open(service, task, None)?;
                    return Ok(());
                }
                "Open topic" => {
                    *dialog = open(service, task, Some(chosen_topic(dialog)?))?;
                    return Ok(());
                }
                "New topic" => Edit::New,
                "Knowledge" => {
                    *dialog = crate::knowledge_ui::open(service, task, topic, "")?;
                    return Ok(());
                }
                "Reply" => Edit::Reply(chosen_topic(dialog)?),
                "Ask planner" => Edit::Plan(chosen_topic(dialog)?, PlanningMode::Discuss),
                "Challenge" => Edit::Plan(chosen_topic(dialog)?, PlanningMode::Challenge),
                "Promote" => Edit::Promote,
                _ => return Err("Choose a discussion action".into()),
            };
            let version = service
                .discussion_version(task)
                .map_err(|error| error.to_string())?;
            *dialog = editor(task, version, edit);
            return Ok(());
        }
        DialogKind::DiscussionEdit {
            task,
            version,
            edit,
        } => (task, version, edit),
        _ => unreachable!("discussion form"),
    };
    let topic = match edit {
        Edit::Promote => service
            .promote_discussion(
                task,
                Some(version),
                number(dialog.get(SOURCE))?,
                dialog.get(TITLE),
            )
            .map_err(|e| e.to_string())?,
        _ => {
            let (topic, planning, kind) = match edit {
                Edit::New | Edit::Reply(_) => {
                    let topic = if let Edit::Reply(id) = edit {
                        Some(id)
                    } else {
                        None
                    };
                    (
                        topic,
                        None,
                        MessageKind::parse(dialog.get(KIND)).ok_or("Choose a message kind")?,
                    )
                }
                Edit::Plan(id, mode) => (
                    Some(id),
                    Some(mode),
                    if mode == PlanningMode::Discuss {
                        MessageKind::Question
                    } else {
                        MessageKind::Comment
                    },
                ),
                Edit::Promote => unreachable!(),
            };
            let reply_to = match optional_value(dialog, REPLY_TO) {
                "" => None,
                value => Some(number(value)?),
            };
            let posted = service
                .post_discussion(
                    task,
                    Some(version),
                    topic,
                    optional_value(dialog, TITLE),
                    Post {
                        kind,
                        body: dialog.get(MESSAGE),
                        reply_to,
                        planning,
                    },
                )
                .map_err(|e| e.to_string())?;
            if posted.planning {
                crate::runner::observer::ensure(paths);
            }
            posted.topic
        }
    };
    *dialog = open(service, task, Some(topic))?;
    Ok(())
}

fn editor(task: i64, version: i64, edit: Edit) -> Dialog {
    let editable = &[
        "comment",
        "question",
        "proposal",
        "decision",
        "constraint",
        "hint",
        "answer",
    ];
    let mut fields = Vec::new();
    let (title, instructions) = match edit {
        Edit::New => {
            fields.push(Field::text(TITLE, ""));
            fields.push(Field::choice(
                KIND,
                &editable[..editable.len() - 1],
                "comment",
            ));
            ("New topic", "Start an independent discussion.")
        }
        Edit::Reply(topic) => {
            fields.push(Field::choice(KIND, editable, "comment"));
            fields.push(Field::text(REPLY_TO, ""));
            return write_message(
                task,
                version,
                edit,
                &format!("Reply to topic #{topic}"),
                "Use the question's message ID when posting an answer.",
                fields,
            );
        }
        Edit::Plan(topic, PlanningMode::Discuss) => {
            return write_message(
                task,
                version,
                edit,
                &format!("Ask planner · topic #{topic}"),
                "The planner replies in this topic.",
                fields,
            );
        }
        Edit::Plan(topic, PlanningMode::Challenge) => {
            return write_message(
                task,
                version,
                edit,
                &format!("Challenge · topic #{topic}"),
                "Describe the task or proposed design for the planner to challenge.",
                fields,
            );
        }
        Edit::Promote => {
            fields.push(Field::text(SOURCE, ""));
            fields.push(Field::text(TITLE, ""));
            return Dialog::new(
                DialogKind::DiscussionEdit {
                    task,
                    version,
                    edit,
                },
                "Promote message",
                "The new topic links to the original message and thread.",
                fields,
            );
        }
    };
    write_message(task, version, edit, title, instructions, fields)
}

fn write_message(
    task: i64,
    version: i64,
    edit: Edit,
    title: &str,
    body: &str,
    mut fields: Vec<Field>,
) -> Dialog {
    fields.push(Field::multiline(MESSAGE, ""));
    Dialog::new(
        DialogKind::DiscussionEdit {
            task,
            version,
            edit,
        },
        title,
        body,
        fields,
    )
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
    let mut output = topic_label(topic);
    if let Some(origin) = &topic.origin {
        write!(output, "\nPromoted from topic #{}\n", origin.topic).unwrap();
        message(&mut output, &origin.message);
    }
    for entry in &topic.messages {
        message(&mut output, entry);
    }
    output
}

fn message(output: &mut String, entry: &Message) {
    write!(
        output,
        "\n{}\n{}",
        visible(&entry.heading()),
        visible(&entry.body)
    )
    .unwrap();
    if let Some(problem) = &entry.planner_error {
        write!(output, "\n{}", visible(problem)).unwrap();
    }
}

fn visible(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}
