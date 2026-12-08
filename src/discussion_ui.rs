//! The Discussion dialogs: every topic of a task reads as a chat thread, a reply is one
//! text box, and a new topic is a title and a message. The task's brief stays on top. The
//! owner never types an ID; each message shows the number the brief cites it by.
use crate::{
    application::{
        Service,
        brief::Brief,
        discussion::{Message, Topic},
        now_ms,
    },
    clock::format_local,
    dialog::{Dialog, DialogKind, Field},
    presentation::task_text::brief_text,
};
use std::{collections::HashMap, fmt::Write};

const TOPIC: &str = "Topic";
const TITLE: &str = "Topic title";
const ACTION: &str = "Action";
pub(crate) const MESSAGE: &str = "Message";
const BODY: &str = "Body";
const REPLY: &str = "Reply";
const NEW_TOPIC: &str = "New topic";

/// What a refresh found: whether the dialog changed and whether the owner's read position
/// moved, which changes the new-message counts behind it.
#[derive(Default)]
pub(crate) struct Refresh {
    pub dialog: bool,
    pub counts: bool,
}

/// A topic under the name the owner chooses it by.
type Named<'a> = (String, &'a Topic);

fn plain(error: crate::storage::Error) -> String {
    error.into_message()
}

/// The discussion of a task, with `selected` chosen for a reply. What the owner is shown
/// counts as seen.
pub(crate) fn show(
    service: &Service,
    task: i64,
    selected: Option<i64>,
) -> Result<(Dialog, bool), String> {
    let topics = service.discussion(task).map_err(plain)?;
    let brief = service.brief(task).map_err(plain)?;
    let dialog = browser(task, selected, &topics, brief.as_ref());
    let marked = service.mark_discussion_seen(task, &topics).map_err(plain)?;
    Ok((dialog, marked))
}

/// The reply form for the question a task asks: the newest topic that asks one.
pub(crate) fn reply(service: &Service, task: i64) -> Result<Dialog, String> {
    let topics = service.discussion(task).map_err(plain)?;
    let topic = service
        .question_topic(task)
        .map_err(plain)?
        .ok_or("This task no longer asks a question")?;
    let named = named(&topics);
    let (name, topic) = named
        .into_iter()
        .find(|(_, candidate)| candidate.id == topic)
        .ok_or("This task no longer asks a question")?;
    service.mark_discussion_seen(task, &topics).map_err(plain)?;
    let version = service.discussion_version(task).map_err(plain)?;
    Ok(reply_form(task, version, &name, topic))
}

/// One text box under the whole thread, opened at its newest message.
fn reply_form(task: i64, version: i64, name: &str, topic: &Topic) -> Dialog {
    let mut dialog = Dialog::new(
        DialogKind::DiscussionEdit {
            task,
            version,
            topic: Some(topic.id),
        },
        name,
        &thread(topic),
        vec![Field::text(MESSAGE, "")],
    );
    dialog.scroll = usize::MAX;
    dialog
}

/// The button that runs the chosen action.
pub(crate) fn submit_label(dialog: &Dialog) -> &'static str {
    if dialog.get(ACTION) == REPLY {
        REPLY
    } else {
        NEW_TOPIC
    }
}

fn browser(task: i64, selected: Option<i64>, topics: &[Topic], brief: Option<&Brief>) -> Dialog {
    let named = named(topics);
    let chosen = named
        .iter()
        .find(|(_, topic)| Some(topic.id) == selected)
        .or(named.last());
    let fields = match chosen {
        Some((chosen, _)) => {
            let names: Vec<_> = named.iter().map(|(name, _)| name.as_str()).collect();
            vec![
                Field::choice(ACTION, &[REPLY, NEW_TOPIC], REPLY),
                Field::choice(TOPIC, &names, chosen),
            ]
        }
        None => vec![Field::choice(ACTION, &[NEW_TOPIC], NEW_TOPIC)],
    };
    let body = if named.is_empty() {
        "No topics yet.".to_owned()
    } else {
        named
            .iter()
            .map(|(name, topic)| format!("── {name} ──\n{}", thread(topic)))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let mut dialog = Dialog::new(
        DialogKind::Discussion { task },
        &format!("Task #{task} · Discussion"),
        &body,
        fields,
    );
    if let Some(brief) = brief {
        dialog.pinned = brief_text(brief, visible);
    }
    // The discussion opens at its newest message, as a chat does.
    dialog.scroll = usize::MAX;
    dialog
}

pub(crate) fn refresh(service: &Service, dialog: &mut Dialog) -> Result<Refresh, String> {
    let DialogKind::Discussion { task } = dialog.kind else {
        return Ok(Refresh::default());
    };
    let topics = service.discussion(task).map_err(plain)?;
    // Whatever arrives while the discussion is open is read as it arrives.
    let counts = service.mark_discussion_seen(task, &topics).map_err(plain)?;
    let brief = service.brief(task).map_err(plain)?;
    let mut next = browser(task, None, &topics, brief.as_ref());
    if next.body == dialog.body && next.pinned == dialog.pinned {
        return Ok(Refresh {
            dialog: false,
            counts,
        });
    }
    // The owner's choices stay, and a reader at the newest message keeps following.
    for field in &mut next.fields {
        if let Some(old) = dialog.fields.iter().find(|old| old.label == field.label)
            && field.choices.contains(&old.value)
        {
            field.value.clone_from(&old.value);
        }
    }
    if dialog.scroll >= dialog.max_scroll {
        dialog.scroll = usize::MAX;
    }
    dialog.focus = dialog.focus.min(next.fields.len() - 1);
    dialog.fields = next.fields;
    dialog.body = next.body;
    dialog.pinned = next.pinned;
    Ok(Refresh {
        dialog: true,
        counts,
    })
}

/// Runs the form. Returns whether the owner's read position moved.
pub(crate) fn apply(service: &mut Service, dialog: &mut Dialog) -> Result<bool, String> {
    match dialog.kind {
        DialogKind::Discussion { task } => {
            *dialog = editor(service, task, dialog)?;
            Ok(false)
        }
        DialogKind::DiscussionEdit {
            task,
            version,
            topic,
        } => {
            let posted = save(service, task, version, topic, dialog)?;
            let (next, marked) = show(service, task, Some(posted))?;
            *dialog = next;
            Ok(marked)
        }
        _ => unreachable!("discussion form"),
    }
}

/// The form for the chosen action: a reply to the chosen topic, or a new topic.
fn editor(service: &Service, task: i64, browser: &Dialog) -> Result<Dialog, String> {
    let version = service.discussion_version(task).map_err(plain)?;
    if browser.get(ACTION) != REPLY {
        return Ok(Dialog::new(
            DialogKind::DiscussionEdit {
                task,
                version,
                topic: None,
            },
            NEW_TOPIC,
            "Start a discussion with a title and a message.",
            vec![Field::text(TITLE, ""), Field::multiline(BODY, "")],
        ));
    }
    let topics = service.discussion(task).map_err(plain)?;
    let (name, topic) = named(&topics)
        .into_iter()
        .find(|(name, _)| name == browser.get(TOPIC))
        .ok_or("Choose a topic")?;
    Ok(reply_form(task, version, &name, topic))
}

/// Posts the form and returns its topic.
fn save(
    service: &mut Service,
    task: i64,
    version: i64,
    topic: Option<i64>,
    dialog: &mut Dialog,
) -> Result<i64, String> {
    let (title, body) = match topic {
        Some(_) => ("", dialog.get(MESSAGE)),
        None => (dialog.get(TITLE), dialog.get(BODY)),
    };
    if topic.is_none() && title.is_empty() {
        return Err("Give the topic a title first".into());
    }
    if body.is_empty() {
        return Err("Write a message first".into());
    }
    let error = match service.post_discussion(task, Some(version), topic, title, body) {
        Ok(posted) => return Ok(posted.topic),
        Err(error) => error,
    };
    // The task's version, not the wording of an error, says that it changed.
    if let Ok(current) = service.discussion_version(task)
        && current != version
    {
        dialog.kind = DialogKind::DiscussionEdit {
            task,
            version: current,
            topic,
        };
        return Err(
            "Task changed while you were editing. Save again to use the current task version."
                .into(),
        );
    }
    Err(plain(error))
}

/// Topics with the newest activity last. Equal titles are told apart by their creation order.
fn named(topics: &[Topic]) -> Vec<Named<'_>> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut named: Vec<_> = topics
        .iter()
        .map(|topic| {
            let title = visible(&topic.title).replace('\n', " ");
            let count = seen.entry(title.clone()).or_default();
            *count += 1;
            let name = if *count == 1 {
                title
            } else {
                format!("{title} ({count})")
            };
            (name, topic)
        })
        .collect();
    named.sort_by_key(|(_, topic)| topic.messages.last().map(|message| message.id));
    named
}

/// Every message of a topic in order, each with who wrote it, when, and its full text.
fn thread(topic: &Topic) -> String {
    let now = now_ms();
    let mut output = String::new();
    for message in &topic.messages {
        writeln!(
            output,
            "{}\n{}\n",
            heading(message, now),
            visible(&message.body)
        )
        .unwrap();
    }
    output.trim_end().to_owned()
}

fn heading(message: &Message, now: i64) -> String {
    format!(
        "#{} · {} · {}",
        message.id,
        visible(&message.byline()),
        format_local(message.created_at_ms, now)
    )
}

fn visible(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}
