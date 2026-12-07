//! Forms both workspaces offer with the same fields. Each workspace reads fields by label.
use crate::{
    app::{Action, View},
    application::{ModelConfig, limits},
    dialog::{Dialog, DialogKind, Field},
    presentation::{Kind, Settings, Task},
};

pub const TITLE: &str = "Title";
pub const GOAL: &str = "Goal";
pub const CHECK: &str = "Acceptance criteria (one per line)";
pub const KIND: &str = "Kind";
pub const CATEGORY: &str = "Work category";
/// The category choice that follows the task kind: code for AI, documents for Docs.
pub const DEFAULT_CATEGORY: &str = "Default";
/// The position field; dialogs that have it preview where the task lands.
pub const BEFORE: &str = "Before task ID";
pub const MODEL: &str = "Execution provider/model";
pub const EFFORT: &str = "Execution effort (optional)";
const EXECUTION_DEFAULT_HINT: &str = "Blank model uses the project default. Entered effort overrides any default. With a custom model, blank effort means none.";
pub const REASON: &str = "Reason (optional)";
pub const REPLACED_BY: &str = "Replaced by task IDs (comma separated)";
pub const COPY_BEFORE: &str = "Before task ID (blank = end of Queue)";
pub const ANSWER: &str = "Answer";
pub const REQUEST: &str = "Request";
pub const REJECT_REASON: &str = "Reason";
pub const ATTEMPT_LIMIT: &str = "Attempt limit (blank = unlimited)";
pub const TASK_TIME: &str = "Task time limit (all attempts)";
pub const STAGE_TIME: &str = "Stage time limit (one agent turn)";
pub const SOURCE: &str = "Source";
pub const DESTINATION: &str = "Destination";
pub const SCOPE: &str = "Scope";
pub const MOUSE: &str = "Mouse";
pub const PLANNER_APPROVAL: &str = "Planner approval";

/// Add, Insert or Edit: task text, kind and (for Insert) a position.
pub fn task(action: Action, task: Option<&Task>, body: &str, criteria: Field) -> Dialog {
    let edit = action == Action::Edit;
    let insert = action == Action::Insert;
    let definition = task.map(Task::definition);
    let mut fields = vec![
        Field::text(TITLE, definition.map_or("", |d| d.title.as_str())),
        Field::multiline(GOAL, definition.map_or("", |d| d.goal.as_str())),
        criteria,
        Field::choice(
            KIND,
            &Kind::LABELS,
            definition.map_or("AI", |d| d.kind.label()),
        ),
    ];
    if insert {
        fields.push(Field::text(BEFORE, ""));
    }
    Dialog::new(
        DialogKind::Task {
            id: task.map(|t| t.id),
            insert,
        },
        if edit {
            "Edit task"
        } else if insert {
            "Insert task"
        } else {
            "Add task"
        },
        body,
        fields,
    )
}

pub fn execution_fields(model: &str, effort: &str) -> Vec<Field> {
    vec![Field::text(MODEL, model), Field::text(EFFORT, effort)]
}

pub fn execution_preview(default: Option<(&str, Option<&str>)>) -> String {
    let execution = crate::presentation::role_model("Default execution", default);
    format!("{execution}\n{EXECUTION_DEFAULT_HINT}")
}

pub fn set_task_execution_model(
    default: Option<ModelConfig>,
    pinned: Option<ModelConfig>,
    identifier: &str,
    effort: &str,
) -> Result<Option<ModelConfig>, String> {
    let identifier = identifier.trim();
    let effort = effort.trim();
    if !identifier.is_empty() {
        // An imported revision can contain a model spelling the form parser would trim.
        if pinned.as_ref().is_some_and(|model| {
            model.identifier().trim() == identifier
                && model.effort.as_deref().unwrap_or_default() == effort
        }) {
            return Ok(pinned);
        }
        return ModelConfig::from_fields(identifier, effort);
    }
    match default {
        Some(mut model) => {
            if !effort.is_empty() {
                model.effort = Some(effort.into());
            }
            Ok(Some(model))
        }
        None => ModelConfig::from_fields(identifier, effort),
    }
}

/// The attempt, task and stage limit fields of a Models form.
pub fn limit_fields(settings: &Settings) -> Vec<Field> {
    let mut fields = vec![Field::text(
        ATTEMPT_LIMIT,
        &if settings.attempt_limit == 0 {
            String::new()
        } else {
            settings.attempt_limit.to_string()
        },
    )];
    for (label, current, standard) in [
        (TASK_TIME, settings.timeout_ms, limits::TASK_LIMIT_MS),
        (
            STAGE_TIME,
            settings.stage_timeout_ms,
            limits::STAGE_LIMIT_MS,
        ),
    ] {
        let current = (current > 0).then_some(current as i64);
        let choices = limits::choices(current, standard);
        fields.push(Field::choice(
            label,
            &choices.iter().map(String::as_str).collect::<Vec<_>>(),
            &limits::label(current),
        ));
    }
    fields
}

pub fn move_task(queue: &[Task], task: &Task) -> Dialog {
    Dialog::new(
        DialogKind::Move(crate::dialog::QueueMove::new(queue, task)),
        "Move pending task",
        "",
        vec![],
    )
}

pub fn reject_revision(
    task: usize,
    revision: usize,
    has_ready: bool,
    remaining_draft: Option<usize>,
    preview: &str,
) -> Dialog {
    Dialog::new(
        DialogKind::RejectRevision {
            task,
            revision,
            has_ready,
            remaining_draft,
        },
        &format!("Reject revision {revision} · task #{task}"),
        preview,
        vec![Field::text(REJECT_REASON, "")],
    )
}

pub fn answer(id: usize, question: &str) -> Dialog {
    Dialog::new(
        DialogKind::Answer(id),
        "Answer AI question",
        question,
        vec![Field::text(ANSWER, "")],
    )
}

pub fn ask_ops(id: usize, title: &str) -> Dialog {
    Dialog::new(
        DialogKind::OpsRequest,
        &format!("Ask ops · #{id} {title}"),
        "Say what to do with this task: stop, resume, retry or recheck.\nA small model reads your words and ktask runs that one command as ops; anything else changes nothing.",
        vec![Field::text(REQUEST, "")],
    )
}

/// The form for a task control: Enter applies it, Esc changes nothing.
pub fn control(action: Action, task: &Task) -> Option<Dialog> {
    let name = format!("#{} {}", task.id, task.definition().title);
    let reason = || Field::text(REASON, "");
    let (kind, title, body, fields) = match action {
        Action::Stop => (
            DialogKind::Stop(task.id),
            format!("Stop {name}"),
            "The worker stops and this attempt ends. Its uncommitted changes are saved as a git stash (git stash pop restores them).\nThe task returns to Pending; Run starts it fresh with full limits.",
            vec![reason()],
        ),
        Action::Restart => (
            DialogKind::Restart(task.id),
            format!("Restart {name}"),
            "The worker stops and this attempt ends. Uncommitted changes are saved as a named git stash. The task then starts fresh from the current HEAD with required checks, review and validation before delivery.",
            vec![reason()],
        ),
        Action::MarkDone => (
            DialogKind::MarkDone(task.id),
            format!("Mark done {name}"),
            "Records the task as done by your decision and moves it to History.\nA live attempt stops first and its uncommitted changes are stashed; commit them first to keep them in the tree.",
            vec![reason()],
        ),
        Action::CancelTask => (
            DialogKind::CancelTask(task.id),
            format!("Cancel {name}"),
            "The task moves to History as cancelled. Copy to queue brings it back as a new task.",
            vec![reason()],
        ),
        Action::Supersede => (
            DialogKind::Supersede(task.id),
            format!("Supersede {name}"),
            "Name the tasks that replace this one. It moves to History as superseded.",
            vec![Field::text(REPLACED_BY, ""), reason()],
        ),
        Action::CopyToQueue => (
            DialogKind::CopyToQueue(task.id),
            format!("Copy to queue {name}"),
            "Adds a new pending task with the same definition. The original stays in History unchanged.",
            vec![Field::text(COPY_BEFORE, "")],
        ),
        _ => return None,
    };
    Some(Dialog::new(kind, &title, body, fields))
}

/// Import/export scope, History when exporting from History.
pub fn scope(view: View) -> Field {
    Field::choice(
        SCOPE,
        &["Queue", "History", "All"],
        if view == View::History {
            "History"
        } else {
            "Queue"
        },
    )
}

pub fn mouse(enabled: bool) -> Field {
    Field::choice(
        MOUSE,
        &["Enabled", "Disabled"],
        if enabled { "Enabled" } else { "Disabled" },
    )
}

pub fn planner_approval(review_required: bool) -> Field {
    Field::choice(
        PLANNER_APPROVAL,
        &["Automatic", "Review required"],
        if review_required {
            "Review required"
        } else {
            "Automatic"
        },
    )
}

/// Keyboard help; `note` says what runs and what is simulated.
pub fn help(note: &str) -> Dialog {
    Dialog::new(
        DialogKind::Help,
        "Keyboard help",
        &format!(
            "1 Current  2 Queue  3 History  9 Config  0 Projects\nTab / Shift-Tab: next / previous screen · Config: h About\n\
            Glyphs: ! needs owner (header) · ! Remediator took over (History)\n\
            Click tabs, rows, buttons, and fields; wheel scrolls.\nF8 opens More. Use shown keys or arrows and Enter. Esc closes.\nDrag body text to select; click Copy or press F6 for OSC 52.\nCtrl-Shift-C copies selection when terminal reports modifiers.\nF2 selects a text pane; F2 again moves to the next pane.\nShift-arrows extend selection; Enter copies; Esc clears.\nF7 releases mouse capture for native terminal selection.\nCurrent: r Run / Resume / Retry / Answer, p pause, s stop (back to Pending)\nCurrent: D mark done, x cancel, R supersede pending, O ask ops\nCurrent: c models/limits, e edit, b break down; v approve, n reject\nCurrent: w answer, o results / raw log, u readiness, B stop after completion\nQueue: a add, i insert, e edit, m move, b break down, r run current\nQueue: s stop, D mark done, x cancel, R supersede, o import, E export\nQueue: c models/limits, B stop after completion, v approve, n reject\nQueue/History: / search, f filter, Esc clear · !: full summary text\nHistory: C copy to queue, V reviews, F failures\nj/k or arrows: move/scroll; PgUp/PgDn: page\nHome/End: first/last; End follows current output\nEnter: inspect selected task; [ / ]: inspect attempts\nDetails: s summary, v reviews, f failures, g results, o output, t transcripts\nDetails: n/p step, Left/Right section, < / > evidence page\nHistory Details: h overview, u check PR, {{ / }} chunk, , / . transcript\nS: project statistics; l: events; a: add; ?: help; q: quit\nForms: Tab/Shift-Tab focus · Space cycles choices\nTask forms: Ctrl-T switches task text/settings · Ctrl-S saves\nGoal/criteria: arrows move · PgUp/PgDn page · Enter adds a line\nCtrl-A clears the whole field · Enter applies outside multiline editors\nEsc cancels dialogs/search; Ctrl-C copies selection or quits\nSearch: Enter applies; Esc restores previous query\n{note}"
        ),
        vec![],
    )
}

/// Task IDs typed by the owner: digits separated by commas or spaces, at least one.
pub fn task_ids(text: &str) -> Result<Vec<usize>, String> {
    let ids = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.trim_start_matches('#')
                .parse::<usize>()
                .map_err(|_| format!("{part} is not a task ID"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if ids.is_empty() {
        return Err("Name at least one replacing task".into());
    }
    Ok(ids)
}

/// The `stop` hint and a control receipt agree on these words for Stop and Mark done.
pub fn control_done(action: Action) -> &'static str {
    if matches!(action, Action::Stop | Action::Restart) {
        "stopped · back to Pending"
    } else {
        "marked done"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ids_accept_hashes_commas_and_spaces() {
        assert_eq!(task_ids("#3, 4 5").unwrap(), [3, 4, 5]);
        assert!(task_ids(" , ").is_err());
        assert_eq!(task_ids("x").unwrap_err(), "x is not a task ID");
    }

    #[test]
    fn only_insert_takes_a_position() {
        let criteria = || Field::multiline(CHECK, "");
        let insert = task(Action::Insert, None, "", criteria());
        assert_eq!(insert.position_field(), Some(4));
        let existing = Task::pending(5, "Existing");
        let edit = task(Action::Edit, Some(&existing), "", criteria());
        assert_eq!(edit.get(TITLE), "Existing");
        assert_eq!(edit.position_field(), None);
    }

    #[test]
    fn task_execution_fields_override_the_current_default() {
        let default = ModelConfig::from_fields("codex/default", "medium").unwrap();
        assert_eq!(
            set_task_execution_model(default.clone(), None, "  ", "  "),
            Ok(default.clone())
        );
        assert_eq!(
            set_task_execution_model(default.clone(), None, "", " high "),
            ModelConfig::from_fields("codex/default", "high")
        );
        assert_eq!(
            set_task_execution_model(default, None, "codex/custom", ""),
            ModelConfig::from_fields("codex/custom", "")
        );
        assert_eq!(set_task_execution_model(None, None, "", ""), Ok(None));
        assert_eq!(
            set_task_execution_model(None, None, "", "high"),
            Err("Effort requires a provider/model".into())
        );
        assert!(set_task_execution_model(None, None, "worker", "high").is_err());
    }

    #[test]
    fn an_unchanged_execution_model_preserves_imported_spelling() {
        let pinned = Some(ModelConfig {
            provider: "codex".into(),
            model: "imported ".into(),
            effort: Some("high".into()),
        });
        assert_eq!(
            set_task_execution_model(None, pinned.clone(), "codex/imported", "high"),
            Ok(pinned.clone())
        );
        assert_eq!(
            set_task_execution_model(None, pinned, "codex/imported", "low"),
            ModelConfig::from_fields("codex/imported", "low")
        );
    }
}
