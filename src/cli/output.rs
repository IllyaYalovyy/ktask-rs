use crate::{
    application::{Definition, ModelConfig, ROLES, Task, retention::LaunchStoragePause},
    presentation::task_text::Detail,
};
use serde_json::{Value, json};

pub struct Reply {
    pub data: Value,
    pub text: String,
}
impl Reply {
    pub fn add_storage_pause(&mut self, pause: &LaunchStoragePause) {
        self.text.push_str(&format!(
            "Storage reserve wait: {}.\n{}\n",
            pause.usage(),
            pause.offer()
        ));
        if pause.can_raise() {
            self.text
                .push_str("Raise and resume with ktask run --raise.\n");
        }
        self.data["storage_pause"] = json!(pause);
    }

    /// Adds a one-line note to the text output and the `note` JSON field.
    pub fn with_note(mut self, note: &str) -> Self {
        self.text = format!("{note}\n{}", self.text);
        if let Some(map) = self.data.as_object_mut() {
            map.insert("note".into(), json!(note));
        }
        self
    }
    /// `raw` prints the stored failure texts in place of ops' sentences.
    pub fn task(task: &Task, defaults: &[Option<ModelConfig>; 4], raw: bool) -> Self {
        let detail = if raw { Detail::Raw } else { Detail::Full };
        let mut text = crate::presentation::task_text::task(task, detail, safe);
        if !raw && task.attempts.iter().any(|a| a.summary.is_some()) {
            text.push_str(&format!("Full text: ktask show {} --raw\n", task.id));
        }
        for cause in &task.causes {
            text.push_str(&format!(
                "Cause: {} ({}) · {}\n",
                cause.cause,
                cause.source,
                safe(&cause.reason)
            ));
        }
        Self {
            data: task_value(task, defaults),
            text,
        }
    }
    pub fn list(tasks: &[Task]) -> Self {
        Self {
            data: json!({"tasks": tasks.iter().map(summary).collect::<Vec<_>>(), "count": tasks.len()}),
            text: if tasks.is_empty() {
                "No tasks.\n".into()
            } else {
                tasks
                    .iter()
                    .map(|t| {
                        format!(
                            "{}\tv{}\t{}\t{}\t{}{}{}\n",
                            t.id,
                            t.version,
                            t.state().label(),
                            t.definition().definition.kind.as_str(),
                            safe(&t.definition().definition.title),
                            if t.stop_after_completion {
                                " [Stop after completion]"
                            } else {
                                ""
                            },
                            latest_summary(t).map_or(String::new(), |s| format!("\t{}", safe(s))),
                        )
                    })
                    .collect()
            },
        }
    }
}
/// Ops' sentence for what the task's latest attempt asks the owner to read.
fn latest_summary(task: &Task) -> Option<&str> {
    task.attempts.last().and_then(|a| a.summary.as_deref())
}
pub fn safe(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}
pub(super) fn definition(d: &Definition, defaults: &[Option<ModelConfig>; 4]) -> Value {
    let models: serde_json::Map<String, Value> = ROLES
        .iter()
        .zip(std::iter::once(&d.executor).chain(&defaults[1..]))
        .map(|(role, model)| ((*role).into(), json!(model)))
        .collect();
    json!({"title":d.title, "goal":d.goal, "kind":d.kind, "category":d.category, "lenses":d.lenses, "criteria":d.criteria, "models":models, "attempt_limit":d.attempt_limit, "timeout_ms":d.timeout_ms, "stage_timeout_ms":d.stage_timeout_ms, "check_runs":d.check_runs})
}
pub fn summary(task: &Task) -> Value {
    let selected = task.definition();
    let pending = task.pending_revision();
    let state = task.state();
    json!({"id":task.id,"version":task.version,"state":state,"summary":latest_summary(task),"actions":state.actions().iter().map(|a| a.label()).collect::<Vec<_>>(),"escalation":task.escalation,"lifecycle":task.lifecycle,"status":task.status,"order_key":task.order_key,"stop_after_completion":task.stop_after_completion,
        "discussion_messages":task.discussion.total,"new_discussion_messages":task.discussion.new,"remediated":task.remediated,
        "title":selected.definition.title,"kind":selected.definition.kind,"category":selected.definition.category,"lenses":selected.definition.lenses,"selected_revision":selected.number,"pending_revision":pending.map(|r| r.number), "attempts_used":task.attempts_used,
        "origin_task_id":task.origin_task_id,"origin_attempt_id":task.origin_attempt_id,"follow_ups":task.follow_ups.iter().map(|(id,title)| json!({"id":id,"title":title})).collect::<Vec<_>>()})
}
fn task_value(task: &Task, defaults: &[Option<ModelConfig>; 4]) -> Value {
    let mut value = summary(task);
    let object = value.as_object_mut().expect("summary object");
    object.insert(
        "definition".into(),
        definition(&task.definition().definition, defaults),
    );
    object.insert(
        "revisions".into(),
        Value::Array(
            task.revisions
                .iter()
                .map(|revision| {
                    let mut value = json!({
                        "number": revision.number,
                        "lifecycle": revision.lifecycle,
                        "actor": revision.actor,
                        "definition": definition(&revision.definition, defaults),
                    });
                    if let Some(preparation) = &revision.preparation {
                        value["preparation"] = json!(preparation);
                    }
                    if let Some(reversal) = &revision.reversal {
                        value["reversal"] = json!(reversal);
                    }
                    value
                })
                .collect(),
        ),
    );
    object.insert("attempts".into(), json!(task.attempts));
    object.insert("causes".into(), json!(task.causes));
    object.insert("interventions".into(), json!(task.owner.interventions));
    object.insert("owner_wait_ms".into(), json!(task.owner.owner_wait_ms));
    object.insert("resolution_reason".into(), json!(task.resolution_reason));
    object.insert("resolved_by".into(), json!(task.resolved_by));
    object.insert("lifecycle_events".into(), json!(task.lifecycle_events));
    object.insert("dependency_history".into(), json!(task.dependency_history));
    object.insert("output_limit_per_attempt".into(), json!(2000));
    value
}
