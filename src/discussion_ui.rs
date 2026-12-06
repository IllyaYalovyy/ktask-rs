//! The Discussion dialogs: topics read as one chat thread, and a message is one text box.
//! The owner never types or sees a message ID, topic ID or message kind here.
use crate::{
    application::{
        Service,
        discussion::{Message, MessageKind, PlanningMode, Post, Topic},
        now_ms,
    },
    clock::format_local,
    dialog::{Dialog, DialogKind, Field},
    instance::Paths,
};
use std::{collections::HashMap, fmt::Write};

const TOPIC: &str = "Topic";
const TITLE: &str = "Topic title";
const ACTION: &str = "Action";
const MESSAGE: &str = "Message";
const BODY: &str = "Body";
const SOURCE: &str = "Message to promote";

#[derive(Clone, Copy)]
pub(crate) enum Edit {
    New,
    Reply(i64),
    Plan(i64, PlanningMode),
    Promote(i64),
}

/// What a refresh found: whether the dialog changed and whether the owner's read position
/// moved, which changes the new-message counts behind it.
#[derive(Default)]
pub(crate) struct Refresh {
    pub dialog: bool,
    pub counts: bool,
}

fn plain(error: crate::storage::Error) -> String {
    error.into_message()
}

/// The topics of a task, or one topic when selected. What the owner is shown counts as seen.
pub(crate) fn show_topic(
    service: &Service,
    task: i64,
    selected: Option<i64>,
) -> Result<(Dialog, bool), String> {
    let topics = service.discussion(task).map_err(plain)?;
    let dialog = browser(task, selected, &topics);
    let marked = service.mark_discussion_seen(task, &topics).map_err(plain)?;
    Ok((dialog, marked))
}

/// The button that runs the chosen action: a message opens with one press of "Reply".
pub(crate) fn submit_label(dialog: &Dialog) -> &'static str {
    match dialog.get(ACTION) {
        "Reply" => "Reply",
        "Ask planner" => "Ask planner",
        "Challenge" => "Challenge",
        "Promote" => "Promote",
        "All topics" => "All topics",
        "New topic" => "New topic",
        "Knowledge" => "Knowledge",
        _ => "Open",
    }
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
        (&["Open topic", "New topic", "Knowledge"], "Open topic")
    };
    let options = topic_labels(topics);
    let mut fields = vec![Field::choice(ACTION, operations, primary)];
    if selected_topic.is_none() && !options.is_empty() {
        let choices: Vec<_> = options.iter().map(String::as_str).collect();
        fields.push(Field::choice(TOPIC, &choices, &options[0]));
    }
    let title = selected_topic.map_or_else(|| format!("Task #{task} · Discussion"), heading);
    let mut dialog = Dialog::new(
        DialogKind::Discussion {
            task,
            topic: selected,
        },
        &title,
        &body(topics, selected_topic),
        fields,
    );
    if selected_topic.is_some() {
        // A thread opens at its newest message, as a chat does.
        dialog.scroll = usize::MAX;
    }
    dialog
}

pub(crate) fn refresh(service: &Service, dialog: &mut Dialog) -> Result<Refresh, String> {
    let DialogKind::Discussion { task, topic } = dialog.kind else {
        return Ok(Refresh::default());
    };
    let topics = service.discussion(task).map_err(plain)?;
    // Whatever arrives while the discussion is open is read as it arrives.
    let counts = service.mark_discussion_seen(task, &topics).map_err(plain)?;
    let selected = topics.iter().find(|entry| Some(entry.id) == topic);
    if selected.is_none() {
        let available = topic_labels(&topics);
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
            return Ok(Refresh {
                dialog: true,
                counts,
            });
        }
    }
    let new_body = body(&topics, selected);
    if new_body == dialog.body {
        return Ok(Refresh {
            dialog: false,
            counts,
        });
    }
    // A reader at the newest message keeps following the thread.
    let following = dialog.scroll >= dialog.max_scroll;
    dialog.body = new_body;
    if following && selected.is_some() {
        dialog.scroll = usize::MAX;
    }
    Ok(Refresh {
        dialog: true,
        counts,
    })
}

/// Runs the form. Returns whether the owner's read position moved.
pub(crate) fn apply(
    service: &mut Service,
    paths: &Paths,
    dialog: &mut Dialog,
) -> Result<bool, String> {
    if let DialogKind::Discussion { task, topic } = dialog.kind {
        let (next, marked) = browse(service, task, topic, dialog)?;
        *dialog = next;
        return Ok(marked);
    }
    let DialogKind::DiscussionEdit {
        task,
        version,
        edit,
    } = dialog.kind
    else {
        unreachable!("discussion form")
    };
    let message = || {
        let text = dialog.get(MESSAGE);
        if text.is_empty() {
            Err("Write a message first".to_owned())
        } else {
            Ok(text)
        }
    };
    let saved = match edit {
        Edit::New => {
            let title = dialog.get(TITLE);
            let body = dialog.get(BODY);
            if title.is_empty() {
                Err(Failure::Owner("Give the topic a title first".into()))
            } else if body.is_empty() {
                Err(Failure::Owner("Write a message first".into()))
            } else {
                service
                    .say_discussion(task, Some(version), None, title, body)
                    .map(|posted| (posted.topic, posted.planning, None))
                    .map_err(Failure::Service)
            }
        }
        Edit::Reply(topic) => message().map_err(Failure::Owner).and_then(|text| {
            service
                .say_discussion(task, Some(version), Some(topic), "", text)
                .map(|posted| (posted.topic, posted.planning, None))
                .map_err(Failure::Service)
        }),
        Edit::Plan(topic, mode) => {
            let kind = match mode {
                PlanningMode::Discuss => MessageKind::Question,
                PlanningMode::Challenge => MessageKind::Comment,
            };
            message().map_err(Failure::Owner).and_then(|text| {
                let post = Post {
                    kind,
                    body: text,
                    reply_to: None,
                    planning: Some(mode),
                };
                service
                    .post_discussion(task, Some(version), Some(topic), "", post)
                    .map(|posted| (posted.topic, posted.planning, None))
                    .map_err(Failure::Service)
            })
        }
        Edit::Promote(topic) => promote(service, task, version, topic, dialog),
    };
    let (topic, planning, notice) = match saved {
        Ok(receipt) => receipt,
        Err(Failure::Owner(message)) => return Err(message),
        Err(Failure::Service(error)) => {
            // The task's version, not the wording of an error, says that it changed.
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
            return Err(plain(error));
        }
    };
    if planning {
        crate::runner::observer::ensure(paths);
    }
    let (next, marked) = show_topic(service, task, Some(topic))?;
    *dialog = next;
    if let Some(notice) = notice {
        dialog.error = notice;
    }
    Ok(marked)
}

enum Failure {
    /// Something the owner can fix in the form before anything is saved.
    Owner(String),
    Service(crate::storage::Error),
}

type Saved = (i64, bool, Option<String>);

fn promote(
    service: &mut Service,
    task: i64,
    version: i64,
    topic: i64,
    dialog: &Dialog,
) -> Result<Saved, Failure> {
    let title = dialog.get(TITLE);
    if title.is_empty() {
        return Err(Failure::Owner("Give the new topic a title first".into()));
    }
    let topics = service.discussion(task).map_err(Failure::Service)?;
    let source = promotable(&topics, topic)
        .into_iter()
        .find(|(_, label)| label == dialog.get(SOURCE))
        .map(|(id, _)| id)
        .ok_or_else(|| Failure::Owner("Choose the message to promote".into()))?;
    service
        .promote_discussion(task, Some(version), source, title)
        .map(|receipt| {
            let notice = receipt
                .already_promoted
                .then(|| "That message is already a topic. Showing it.".to_owned());
            (receipt.topic, false, notice)
        })
        .map_err(Failure::Service)
}

fn browse(
    service: &Service,
    task: i64,
    topic: Option<i64>,
    dialog: &Dialog,
) -> Result<(Dialog, bool), String> {
    let selected = || topic.ok_or_else(|| "Open a topic first".to_owned());
    let edit = match dialog.get(ACTION) {
        "All topics" => return show_topic(service, task, None),
        "Open topic" => {
            let topics = service.discussion(task).map_err(plain)?;
            return show_topic(service, task, Some(chosen_topic(&topics, dialog)?));
        }
        "Knowledge" => {
            return crate::knowledge_ui::open(service, task, topic, "")
                .map(|dialog| (dialog, false));
        }
        "New topic" => Edit::New,
        "Reply" => Edit::Reply(selected()?),
        "Ask planner" => Edit::Plan(selected()?, PlanningMode::Discuss),
        "Challenge" => Edit::Plan(selected()?, PlanningMode::Challenge),
        "Promote" => Edit::Promote(selected()?),
        _ => return Err("Choose a discussion action".into()),
    };
    let version = service.discussion_version(task).map_err(plain)?;
    let topics = service.discussion(task).map_err(plain)?;
    let context = match edit {
        Edit::New => None,
        Edit::Reply(id) | Edit::Plan(id, _) | Edit::Promote(id) => Some(
            topics
                .iter()
                .find(|entry| entry.id == id)
                .ok_or("Open a topic first")?,
        ),
    };
    if let Edit::Promote(id) = edit
        && promotable(&topics, id).is_empty()
    {
        return Err("This topic has no message to promote".into());
    }
    Ok((editor(task, version, edit, context, &topics), false))
}

fn editor(
    task: i64,
    version: i64,
    edit: Edit,
    context: Option<&Topic>,
    topics: &[Topic],
) -> Dialog {
    let named = |action: &str| match context {
        Some(topic) => format!("{action} · {}", heading(topic)),
        None => action.to_owned(),
    };
    let (title, body, fields) = match edit {
        Edit::New => (
            "New topic".to_owned(),
            "Start a discussion with a title and a message.".to_owned(),
            vec![Field::text(TITLE, ""), Field::multiline(BODY, "")],
        ),
        Edit::Reply(_) => {
            let topic = context.expect("reply topic");
            let mut body = thread(topic, topics);
            if open_question(topic).is_some() {
                body.push_str("\n\nYour message answers the open question.");
            }
            (heading(topic), body, vec![Field::text(MESSAGE, "")])
        }
        Edit::Plan(_, PlanningMode::Discuss) => (
            named("Ask planner"),
            "The planner replies in this topic.".to_owned(),
            vec![Field::text(MESSAGE, "")],
        ),
        Edit::Plan(_, PlanningMode::Challenge) => (
            named("Challenge"),
            "Describe the task or proposed design for the planner to challenge.".to_owned(),
            vec![Field::text(MESSAGE, "")],
        ),
        Edit::Promote(id) => {
            let labels: Vec<_> = promotable(topics, id)
                .into_iter()
                .map(|(_, label)| label)
                .collect();
            let choices: Vec<_> = labels.iter().map(String::as_str).collect();
            (
                "Promote a message".to_owned(),
                "The new topic starts from the message chosen and links back to this thread."
                    .to_owned(),
                vec![
                    Field::choice(SOURCE, &choices, choices[0]),
                    Field::text(TITLE, ""),
                ],
            )
        }
    };
    let mut dialog = Dialog::new(
        DialogKind::DiscussionEdit {
            task,
            version,
            edit,
        },
        &title,
        &body,
        fields,
    );
    if matches!(edit, Edit::Reply(_)) {
        dialog.scroll = usize::MAX;
    }
    dialog
}

fn optional_value<'a>(dialog: &'a Dialog, label: &str) -> &'a str {
    dialog
        .fields
        .iter()
        .find(|field| field.label == label)
        .map_or("", |field| field.value.trim())
}

/// Topic titles as choices. Equal titles are told apart by their order.
fn topic_labels(topics: &[Topic]) -> Vec<String> {
    distinct(topics.iter().map(heading))
}

fn distinct(labels: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    labels
        .map(|label| {
            let count = seen.entry(label.clone()).or_default();
            *count += 1;
            if *count == 1 {
                label
            } else {
                format!("{label} ({count})")
            }
        })
        .collect()
}

fn chosen_topic(topics: &[Topic], dialog: &Dialog) -> Result<i64, String> {
    let chosen = dialog.get(TOPIC);
    topic_labels(topics)
        .iter()
        .position(|label| label == chosen)
        .map(|index| topics[index].id)
        .ok_or_else(|| "Choose a topic".into())
}

fn heading(topic: &Topic) -> String {
    visible(&topic.title).replace('\n', " ")
}

/// The messages of an open topic that can start another topic, newest first. A message
/// that already is a topic (this one's own origin, or any other) is not offered.
fn promotable(topics: &[Topic], topic: i64) -> Vec<(i64, String)> {
    let is_topic = |message: &Message| {
        topics.iter().any(|other| {
            other
                .origin
                .as_ref()
                .is_some_and(|o| o.message.id == message.id)
        })
    };
    let messages = topics
        .iter()
        .find(|entry| entry.id == topic)
        .into_iter()
        .flat_map(|topic| topic.messages.iter().rev())
        .filter(|message| !is_topic(message));
    labelled(messages.map(|message| (None, message)))
}

/// Messages to choose from by what they say, newest first: those of one topic, or of every
/// topic of the task with the topic named. The choice is never an ID.
pub(crate) fn message_choices(topics: &[Topic], within: Option<i64>) -> Vec<(i64, String)> {
    let messages = topics
        .iter()
        .filter(|topic| within.is_none_or(|id| topic.id == id))
        .flat_map(|topic| {
            let name = within.is_none().then(|| heading(topic));
            topic
                .messages
                .iter()
                .map(move |message| (name.clone(), message))
        });
    let mut messages: Vec<_> = messages.collect();
    messages.sort_by_key(|(_, message)| std::cmp::Reverse(message.id));
    labelled(messages.into_iter())
}

/// Each message with a label of its author, time and first words. Equal labels are told
/// apart by their order.
fn labelled<'a>(
    messages: impl Iterator<Item = (Option<String>, &'a Message)>,
) -> Vec<(i64, String)> {
    let now = now_ms();
    let messages: Vec<_> = messages.collect();
    let labels = distinct(messages.iter().map(|(topic, message)| {
        let said = format!(
            "{} · {} · {}",
            author(message),
            format_local(message.created_at_ms, now),
            visible(&crate::application::discussion::subject(&message.body))
        );
        topic
            .as_ref()
            .map_or(said.clone(), |topic| format!("{topic} · {said}"))
    }));
    messages
        .into_iter()
        .map(|(_, message)| message.id)
        .zip(labels)
        .collect()
}

/// The newest AI question nobody has answered.
fn open_question(topic: &Topic) -> Option<&Message> {
    topic
        .origin
        .iter()
        .map(|origin| origin.message.as_ref())
        .chain(&topic.messages)
        .rfind(|message| message.unanswered && message.author_kind == "ai")
}

fn body(topics: &[Topic], topic: Option<&Topic>) -> String {
    let Some(topic) = topic else {
        return if topics.is_empty() {
            "No topics yet.".into()
        } else {
            topics
                .iter()
                .zip(topic_labels(topics))
                .map(|(topic, label)| {
                    let count = topic.messages.len() + usize::from(topic.origin.is_some());
                    let mut line = format!(
                        "{label} · {count} message{}",
                        if count == 1 { "" } else { "s" }
                    );
                    if open_question(topic).is_some() {
                        line.push_str(" · open question");
                    }
                    line
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
    };
    thread(topic, topics)
}

fn author(message: &Message) -> String {
    let name = visible(&message.author);
    if message.author_kind != "human" {
        name
    } else if name.eq_ignore_ascii_case("owner") {
        "Owner".into()
    } else {
        format!("Owner ({name})")
    }
}

/// The whole conversation as one list: every message in order, each with who wrote it and
/// when, and its full text.
fn thread(topic: &Topic, topics: &[Topic]) -> String {
    let now = now_ms();
    let mut output = String::new();
    if let Some(origin) = &topic.origin
        && let Some(parent) = topics.iter().find(|other| other.id == origin.topic)
    {
        writeln!(output, "Promoted from “{}”\n", heading(parent)).unwrap();
    }
    let opening = topic.origin.iter().map(|origin| origin.message.as_ref());
    for message in opening.chain(&topic.messages) {
        let mut line = format!(
            "{} · {}",
            author(message),
            format_local(message.created_at_ms, now)
        );
        if message.unanswered && message.author_kind == "ai" {
            line.push_str(" · open question");
        }
        for status in message.status() {
            write!(line, " · {status}").unwrap();
        }
        writeln!(output, "{line}\n{}", visible(&message.body)).unwrap();
        if let Some(error) = &message.planner_error {
            writeln!(output, "Planner failed: {}", visible(error)).unwrap();
        }
        output.push('\n');
    }
    output.trim_end().to_owned()
}

fn visible(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}
