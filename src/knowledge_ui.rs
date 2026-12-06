use crate::{
    application::{
        Service,
        discussion::Topic,
        knowledge::{
            Advice, Audience, Editable, EntryKind, Preview, PublicationStatus, Save, Scope, source,
        },
    },
    dialog::{Dialog, DialogKind, Field},
    instance::Paths,
};

const ACTION: &str = "Action";
const ENTRY: &str = "Entry ID";
const SOURCE: &str = "Source message";
const SCOPE: &str = "Scope";
const ROLE: &str = "Agent role";
const CATEGORY: &str = "Work category (optional)";
const TOPIC: &str = "Topic key";
const TITLE: &str = "Title";
const APPLICABILITY: &str = "Applicability";
const GUIDANCE: &str = "Guidance";
const REUSE: &str = "Why reusable";
const REASON: &str = "Decision reason";

#[derive(Clone)]
pub struct Session {
    task: i64,
    topic: Option<i64>,
    page: Page,
}

#[derive(Clone)]
enum Page {
    Catalog,
    Draft(i64),
    Edit {
        id: String,
        pending: Option<Box<Pending>>,
    },
}

#[derive(Clone)]
struct Pending {
    change: Save,
    token: String,
}

impl Session {
    pub(crate) fn submit_label(&self) -> &'static str {
        match self.page {
            Page::Catalog => "Open",
            Page::Draft(_) => "Create proposal",
            Page::Edit { pending: None, .. } => "Preview",
            Page::Edit {
                pending: Some(_), ..
            } => "Save",
        }
    }

    fn dialog(&self, page: Page, title: &str, body: &str, fields: Vec<Field>) -> Dialog {
        Dialog::new(
            DialogKind::Knowledge(Box::new(Self {
                task: self.task,
                topic: self.topic,
                page,
            })),
            title,
            body,
            fields,
        )
    }
}

pub(crate) fn open(
    service: &Service,
    task: i64,
    topic: Option<i64>,
    notice: &str,
) -> Result<Dialog, String> {
    let topics = service
        .discussion(task)
        .map_err(|error| error.into_message())?;
    let (cards, truncated) = service
        .project_knowledge_cards()
        .map_err(|error| error.to_string())?;
    let cards_shown = cards.len();
    let entries = if cards.is_empty() {
        "No entries in this project.".into()
    } else {
        cards
            .into_iter()
            .map(|card| {
                let entry = card.entry;
                let publication = card
                    .publication_status
                    .map(|status| format!("sharing {status}"));
                format!(
                    "{} · {} · {}\n{}",
                    entry.title,
                    entry.status,
                    publication
                        .as_deref()
                        .unwrap_or_else(|| entry.scope.label()),
                    entry.id
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let truncation = if truncated {
        format!(
            "Showing {} entries. Find other IDs with ktask knowledge search QUERY --all.",
            cards_shown
        )
    } else {
        String::new()
    };
    let body = [notice, &truncation, &entries]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let sources = crate::discussion_ui::message_choices(&topics, topic);
    let mut actions = vec!["Edit entry", "Draft from message", "Return to discussion"];
    let mut fields = vec![Field::text(ENTRY, "")];
    if sources.is_empty() {
        actions.remove(1);
    } else {
        let labels: Vec<_> = sources.iter().map(|(_, label)| label.as_str()).collect();
        fields.push(Field::choice(SOURCE, &labels, labels[0]));
    }
    fields.insert(0, Field::choice(ACTION, &actions, "Edit entry"));
    Ok(Session {
        task,
        topic,
        page: Page::Catalog,
    }
    .dialog(Page::Catalog, "Project knowledge", &body, fields))
}

pub(crate) fn apply(
    service: &mut Service,
    paths: &Paths,
    dialog: &mut Dialog,
) -> Result<(), String> {
    let DialogKind::Knowledge(session) = &dialog.kind else {
        unreachable!("knowledge dialog");
    };
    match &session.page {
        Page::Catalog => {
            *dialog = match dialog.get(ACTION) {
                "Return to discussion" => {
                    crate::discussion_ui::show_topic(service, session.task, session.topic)?.0
                }
                "Draft from message" => {
                    let topics = service
                        .discussion(session.task)
                        .map_err(|error| error.into_message())?;
                    let source = crate::discussion_ui::message_choices(&topics, session.topic)
                        .into_iter()
                        .find(|(_, label)| label == dialog.get(SOURCE))
                        .map(|(id, _)| id)
                        .ok_or("Choose the source message")?;
                    draft(&topics, session, source)?
                }
                _ => edit(service, session, dialog.get(ENTRY))?,
            };
        }
        Page::Draft(message) => {
            let id = service
                .propose_knowledge(
                    Advice {
                        kind: EntryKind::Decision,
                        topic: dialog.get(TOPIC).to_owned(),
                        title: dialog.get(TITLE).to_owned(),
                        applicability: dialog.get(APPLICABILITY).to_owned(),
                        version_scope: String::new(),
                        environment_scope: String::new(),
                        guidance: dialog.get(GUIDANCE).to_owned(),
                        reusable_because: dialog.get(REUSE).to_owned(),
                    },
                    source::Kind::Discussion,
                    format!("{}/{message}", session.task),
                )
                .map_err(|error| error.to_string())?;
            crate::runner::observer::ensure(paths);
            *dialog = edit(service, session, &id)?;
        }
        Page::Edit { id, pending } => {
            let share = dialog.get(SCOPE) == Scope::Instance.label();
            let change = Save {
                share,
                title: Some(dialog.get(TITLE).to_owned()),
                guidance: Some(dialog.get(GUIDANCE).to_owned()),
                applicability: Some(dialog.get(APPLICABILITY).to_owned()),
                reusable_because: Some(dialog.get(REUSE).to_owned()),
                role: share.then(|| Audience::parse(dialog.get(ROLE)).expect("role choice")),
                category: share.then(|| dialog.get(CATEGORY).to_owned()),
                keywords: None,
                exceptions: None,
                reason: dialog.get(REASON).to_owned(),
            };
            if let Some(previous) = pending
                && previous.change == change
            {
                match service.save_knowledge(id, &change, &previous.token) {
                    Ok(_) => {
                        crate::runner::observer::ensure(paths);
                        *dialog = open(service, session.task, session.topic, "Knowledge saved")?;
                        return Ok(());
                    }
                    Err(error) => {
                        dialog.kind = DialogKind::Knowledge(Box::new(Session {
                            page: Page::Edit {
                                id: id.clone(),
                                pending: None,
                            },
                            ..**session
                        }));
                        dialog.title = "Edit guidance".into();
                        return Err(error.to_string());
                    }
                }
            }
            let preview = service
                .preview_knowledge_save(id, &change)
                .map_err(|error| error.to_string())?;
            dialog.body = preview_body(&preview);
            dialog.title = if preview.overlapping_publications.is_empty() {
                "Knowledge preview"
            } else {
                "Knowledge preview · overlapping guidance"
            }
            .into();
            dialog.kind = DialogKind::Knowledge(Box::new(Session {
                page: Page::Edit {
                    id: id.clone(),
                    pending: Some(Box::new(Pending {
                        change,
                        token: preview.token,
                    })),
                },
                ..**session
            }));
        }
    }
    Ok(())
}

fn draft(topics: &[Topic], session: &Session, source: i64) -> Result<Dialog, String> {
    let (topic, message) = topics
        .iter()
        .find_map(|topic| {
            topic
                .messages
                .iter()
                .find(|message| message.id == source)
                .map(|message| (topic, message))
        })
        .ok_or("Choose the source message")?;
    let title = topic.title.chars().take(120).collect::<String>();
    let guidance = message.body.chars().take(900).collect::<String>();
    Ok(session.dialog(
        Page::Draft(source),
        "Draft reusable knowledge",
        "Choose the wording supported by the selected message.",
        vec![
            Field::text(TOPIC, ""),
            Field::text(TITLE, title.trim_end()),
            Field::text(APPLICABILITY, ""),
            Field::multiline(GUIDANCE, guidance.trim_end()),
            Field::text(REUSE, ""),
        ],
    ))
}

fn edit(service: &Service, session: &Session, id: &str) -> Result<Dialog, String> {
    let Editable {
        advice,
        scope,
        role,
        category,
        publication_status,
    } = service
        .editable_knowledge(id)
        .map_err(|error| error.to_string())?;
    let roles: Vec<_> = Audience::ALL.iter().map(|role| role.as_str()).collect();
    let mut body = String::new();
    if let Some(status) = publication_status {
        body.push_str(&format!("Publication · {status}\n"));
    }
    body.push_str(&format!(
        "{}\nScope choices · {} or {}",
        advice.title,
        Scope::Project.label(),
        Scope::Instance.label()
    ));
    Ok(session.dialog(
        Page::Edit {
            id: id.into(),
            pending: None,
        },
        "Edit guidance",
        &body,
        vec![
            Field::choice(SCOPE, &Scope::LABELS, scope.label()),
            Field::multiline(GUIDANCE, &advice.guidance),
            Field::text(APPLICABILITY, &advice.applicability),
            Field::text(REASON, ""),
            Field::choice(ROLE, &roles, role.as_str()),
            Field::text(CATEGORY, &category),
            Field::text(TITLE, &advice.title),
            Field::text(REUSE, &advice.reusable_because),
        ],
    ))
}

fn preview_body(preview: &Preview) -> String {
    let scope = preview.scope_label;
    let title = &preview.advice.title;
    let topic = format!("Topic {} · {}", preview.advice.topic, preview.advice.kind);
    let mut body = if let Some(status @ (PublicationStatus::Active | PublicationStatus::Conflicted)) =
        preview.current_publication_status
        && preview.scope == Scope::Project
    {
        format!("{scope} · Saving will withdraw the {status} publication.\n{topic}\n{title}")
    } else {
        format!("{scope} · {title}\n{topic}")
    };
    if !preview.advice.version_scope.is_empty() || !preview.advice.environment_scope.is_empty() {
        body.push_str(&format!(
            "\nVersion · {}   Environment · {}",
            preview.advice.version_scope, preview.advice.environment_scope
        ));
    }
    if !preview.overlapping_publications.is_empty() {
        body.push_str("\nOverlapping publications will be flagged for resolution.");
    }
    body
}
