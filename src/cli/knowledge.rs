use super::{
    Failure, Result,
    args::{KnowledgeAction, KnowledgeKind, KnowledgeScope, KnowledgeSource},
    output::Reply,
};
use crate::application::{
    Service,
    knowledge::{Advice, Bundle, EntryKind, Save as SaveRequest, source::Kind},
    now_ms, transfer,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Lookup {
    Search { query: String, limit: u32 },
    Get { id: String },
    ProposeDiscussion { advice: Advice, source: String },
}

impl Lookup {
    fn read(&self, service: &Service, all: bool) -> crate::storage::Result<Value> {
        match self {
            Self::Search { query, limit } => Ok(json!({
                "project": service.project_name,
                "entries": service.search_knowledge(query, *limit, all)?,
            })),
            Self::Get { id } => Ok(json!(service.get_knowledge(id, all)?)),
            Self::ProposeDiscussion { .. } => Err(crate::storage::Error::Conflict(
                "A knowledge proposal is not a lookup".into(),
            )),
        }
    }

    pub(crate) fn execute(
        &self,
        service: &mut Service,
        task: i64,
        attempt: i64,
        token: &str,
    ) -> crate::storage::Result<Value> {
        service.require_knowledge_worker(task, attempt, token)?;
        match self {
            Self::ProposeDiscussion { advice, source } => {
                let id = service.propose_worker_knowledge(
                    task,
                    attempt,
                    token,
                    advice.clone(),
                    source,
                )?;
                Ok(json!({"id":id, "scope":"project"}))
            }
            Self::Search { .. } | Self::Get { .. } => self.read(service, false),
        }
    }
}

pub(super) fn worker_lookup(action: &KnowledgeAction) -> Option<Lookup> {
    match action {
        KnowledgeAction::Search {
            query,
            limit,
            all: false,
        } => Some(Lookup::Search {
            query: query.clone(),
            limit: *limit,
        }),
        KnowledgeAction::Get { id, all: false } => Some(Lookup::Get { id: id.clone() }),
        _ => None,
    }
}

pub(super) fn worker_action(action: &KnowledgeAction) -> Option<Lookup> {
    if let Some(lookup) = worker_lookup(action) {
        return Some(lookup);
    }
    let KnowledgeAction::Propose {
        source_kind: KnowledgeSource::Discussion,
        source,
        ..
    } = action
    else {
        return None;
    };
    Some(Lookup::ProposeDiscussion {
        advice: proposal(action)?,
        source: source.clone(),
    })
}

fn proposal(action: &KnowledgeAction) -> Option<Advice> {
    let KnowledgeAction::Propose {
        kind,
        topic,
        title,
        applicability,
        version_scope,
        environment_scope,
        guidance,
        reusable_because,
        ..
    } = action
    else {
        return None;
    };
    Some(Advice {
        kind: match kind {
            KnowledgeKind::Decision => EntryKind::Decision,
            KnowledgeKind::Fix => EntryKind::Fix,
        },
        topic: topic.clone(),
        title: title.clone(),
        applicability: applicability.clone(),
        version_scope: version_scope.clone(),
        environment_scope: environment_scope.clone(),
        guidance: guidance.clone(),
        reusable_because: reusable_because.clone(),
    })
}

pub(super) fn lookup_reply(data: Value) -> Result<Reply> {
    if data.is_null() {
        return Err(Failure::missing(
            "Knowledge entry is unavailable in this project",
        ));
    }
    reply(data)
}

fn reply(data: Value) -> Result<Reply> {
    let text = serde_json::to_string_pretty(&data).map_err(std::io::Error::other)?;
    Ok(Reply {
        text: format!("{text}\n"),
        data,
    })
}

pub(super) fn command(service: &mut Service, action: &KnowledgeAction) -> Result<Reply> {
    use KnowledgeAction::*;
    match action {
        Search { query, limit, all } => lookup_reply(
            Lookup::Search {
                query: query.clone(),
                limit: *limit,
            }
            .read(service, *all)?,
        ),
        Get { id, all } => {
            let mut diagnostic = None;
            let detail = service.get_knowledge_reporting(id, *all, |message| {
                diagnostic = Some(message);
            })?;
            let mut reply = lookup_reply(json!(detail));
            if let Some(message) = diagnostic {
                match &mut reply {
                    Ok(_) => note!("{message}"),
                    // Keep JSON errors as a single stderr record.
                    Err(failure) => {
                        failure.message.push('\n');
                        failure.message.push_str(&message);
                    }
                }
            }
            reply
        }
        Propose {
            source_kind,
            source,
            ..
        } => {
            let source_kind = match source_kind {
                KnowledgeSource::File => Kind::File,
                KnowledgeSource::Commit => Kind::Commit,
                KnowledgeSource::Discussion => Kind::Discussion,
            };
            let id = service.propose_knowledge(
                proposal(action).expect("proposal action"),
                source_kind,
                source.clone(),
            )?;
            lookup_reply(json!(service.get_knowledge(&id, true)?))
        }
        Revert { id, reason } => lookup_reply(json!(service.revert_knowledge(id, reason)?)),
        Approve { id, reason } | Archive { id, reason } => lookup_reply(json!(
            service.decide_knowledge(id, matches!(action, Approve { .. }), reason)?
        )),
        Save {
            id,
            scope,
            title,
            guidance,
            applicability,
            reusable_because,
            role,
            category,
            keywords,
            except_project,
            clear_exceptions,
            reason,
            apply,
        } => {
            let change = SaveRequest {
                share: matches!(scope, KnowledgeScope::Instance),
                title: title.clone(),
                guidance: guidance.clone(),
                applicability: applicability.clone(),
                reusable_because: reusable_because.clone(),
                role: *role,
                category: category.clone(),
                keywords: keywords.clone(),
                exceptions: (*clear_exceptions || !except_project.is_empty())
                    .then(|| except_project.clone()),
                reason: reason.clone(),
            };
            match apply {
                Some(token) => lookup_reply(json!(service.save_knowledge(id, &change, token)?)),
                None => reply(json!(service.preview_knowledge_save(id, &change)?)),
            }
        }
        Export { file, ids } => {
            let bundle = service.export_knowledge(ids)?;
            let data = bundle.encode()?;
            transfer::replace(file, &data, None)?;
            reply(json!({"project":service.project_name,"file":file.to_string_lossy(),"ids":ids}))
        }
        Import {
            file,
            apply,
            keep_both,
        } => {
            let bundle = Bundle::decode(&transfer::read(file)?)?;
            let report = service.import_knowledge(bundle, *apply, *keep_both)?;
            if *apply && !report.applied {
                return Err(crate::storage::Error::Conflict(format!(
                    "Divergent knowledge edits for {}. Preview the import or apply with --keep-both.",
                    report.conflicts.join(", ")
                )).into());
            }
            reply(json!(report))
        }
        Schedule { hours } => {
            let schedule = match hours {
                Some(hours) => service.set_knowledge_schedule(hours * 3_600_000, now_ms())?,
                None => service.knowledge_schedule()?,
            };
            reply(json!({"project":service.project_name,"schedule":schedule}))
        }
    }
}
