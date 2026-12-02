//! Configuration's resource limits and Current's Raise and resume. Both are forms over the
//! same application commands as `ktask limits` and `ktask run --raise`.
use crate::{
    app::Screen,
    application::resource_limits::{LimitChange, LimitScope, LimitSetting, ResourcePause},
    application::retention::LaunchStoragePause,
    dialog::{Dialog, DialogKind, Field},
    persistent::StoredWorkspace,
    resource::{Effective, Limit, Stored},
};

const CHOOSE: &str = "Limit to edit";
const PROJECT_VALUE: &str = "Project value (blank = inherit)";
const PROJECT_CEILING: &str = "Project ceiling (blank = inherit)";
const INSTANCE_VALUE: &str = "Instance default value (blank = built-in)";
const INSTANCE_CEILING: &str = "Instance default ceiling (blank = built-in)";
const NEW_VALUE: &str = "New value";

pub(crate) fn raise_storage_dialog(pause: &LaunchStoragePause) -> Dialog {
    Dialog::new(
        DialogKind::RaiseStorage(Box::new(pause.clone())),
        "Raise and resume",
        &format!(
            "Storage capacity reserve reached. {}.\n\n{}",
            pause.usage(),
            pause.offer()
        ),
        vec![],
    )
}

fn used(setting: &LimitSetting) -> String {
    setting.high_water.map_or_else(String::new, |need| {
        format!(" · used {}", setting.limit.show(need))
    })
}

pub(crate) fn limit_source(source: &str) -> &'static str {
    match source {
        "project" => "project override",
        "instance" => "instance default",
        "automatic" => "automatic raise",
        "env" => "environment",
        _ => "built-in",
    }
}

fn instance_limit(setting: &LimitSetting, env: (Option<u64>, Option<u64>)) -> Effective {
    setting
        .limit
        .resolve(env, Stored::default(), setting.instance)
}

pub(crate) fn effective_limit(setting: &LimitSetting, scope: LimitScope) -> Effective {
    match scope {
        LimitScope::Project => Effective {
            value: setting.value,
            ceiling: setting.ceiling,
            source: setting.source,
        },
        LimitScope::Instance => instance_limit(
            setting,
            (setting.limit.env_value(), setting.limit.env_ceiling()),
        ),
    }
}

fn describe_limit(limit: Limit, effective: Effective) -> String {
    let source = limit_source(effective.source);
    let value = limit.show(effective.value);
    let ceiling = limit.show(effective.ceiling);
    format!("{value} ({source}) · ceiling {ceiling}")
}

/// Every limit, its value in force and what a successful task needed.
fn overview(settings: &[LimitSetting]) -> String {
    let mut text = String::from(
        "Project values override instance defaults. A change applies to the next step of a paused attempt.\n",
    );
    for setting in settings {
        text.push_str(&format!(
            "{}: {}{}\n",
            setting.limit,
            describe_limit(setting.limit, effective_limit(setting, LimitScope::Project)),
            used(setting)
        ));
    }
    for warning in settings.iter().filter_map(|s| s.warning.as_deref()) {
        text.push_str(&format!("Warning: {warning}\n"));
    }
    text
}

fn scopes(scope: Option<LimitScope>) -> impl DoubleEndedIterator<Item = LimitScope> {
    // The instance default first: it replaces an automatic raise.
    [LimitScope::Instance, LimitScope::Project]
        .into_iter()
        .filter(move |&candidate| scope.is_none_or(|scope| scope == candidate))
}

fn scope_fields(
    setting: &LimitSetting,
    scope: LimitScope,
) -> ((&'static str, &'static str), Stored) {
    match scope {
        LimitScope::Project => ((PROJECT_VALUE, PROJECT_CEILING), setting.project),
        LimitScope::Instance => ((INSTANCE_VALUE, INSTANCE_CEILING), setting.instance),
    }
}

fn edit_form(setting: LimitSetting, scope: Option<LimitScope>) -> Dialog {
    let shown = |value: Option<u64>| value.map_or_else(String::new, |v| v.to_string());
    let fields = scopes(scope)
        .rev()
        .flat_map(|scope| {
            let ((value, ceiling), saved) = scope_fields(&setting, scope);
            [
                Field::text(value, &shown(saved.value)),
                Field::text(ceiling, &shown(saved.ceiling)),
            ]
        })
        .collect();
    let limit = setting.limit;
    let project = effective_limit(&setting, LimitScope::Project);
    let mut body = if scope == Some(LimitScope::Instance) {
        let instance = instance_limit(&setting, (None, None));
        format!(
            "Instance value: {}\nThis project: {}{}",
            describe_limit(limit, instance),
            describe_limit(limit, project),
            used(&setting),
        )
    } else {
        format!(
            "In force: {}{}",
            describe_limit(limit, project),
            used(&setting)
        )
    };
    body.push_str(&format!(
        "\nBuilt-in value: {}.",
        limit.show(setting.default)
    ));
    if limit.env_value().is_some() {
        body.push_str(&format!("\n{} overrides the stored value.", limit.env()));
    }
    if limit.env_ceiling().is_some() {
        body.push_str(&format!(
            "\n{}_CEILING overrides the stored ceiling.",
            limit.env()
        ));
    }
    body.push_str("\nThe ceiling bounds automatic extensions and Raise and resume.");
    let title = format!("Resource limit · {limit}");
    Dialog::new(
        DialogKind::Limit {
            expected: Box::new(setting),
            scope,
        },
        &title,
        &body,
        fields,
    )
}

fn number(dialog: &Dialog, label: &str) -> Result<Option<u64>, String> {
    let text = dialog.get(label).trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<u64>()
        .ok()
        .filter(|&value| value > 0)
        .map(Some)
        .ok_or_else(|| format!("{label}: enter a positive integer or leave it blank"))
}

/// Only the fields the owner changed, so an untouched value is never rewritten.
fn change(
    dialog: &Dialog,
    (value, ceiling): (&str, &str),
    saved: Stored,
) -> Result<Option<LimitChange>, String> {
    let (value, ceiling) = (number(dialog, value)?, number(dialog, ceiling)?);
    let change = LimitChange {
        value: (value != saved.value).then_some(value),
        ceiling: (ceiling != saved.ceiling).then_some(ceiling),
    };
    Ok((change.value.is_some() || change.ceiling.is_some()).then_some(change))
}

fn raise_body(task: usize, pause: &ResourcePause, refusal: Option<&str>) -> String {
    let explanation = refusal.map_or_else(
        || {
            format!(
                "Task #{task} is paused on a resource limit: {}.",
                pause.describe()
            )
        },
        str::to_owned,
    );
    let action = pause.blocked.clone().unwrap_or_else(|| {
        format!(
            "Raise this project's {} (ceiling {}) and resume the same attempt. Recorded results are not repeated.",
            pause.limit, pause.ceiling
        )
    });
    format!("{explanation}\n{action}")
}

impl StoredWorkspace {
    pub(crate) fn limit_editor(&self, limit: Limit, scope: LimitScope) -> Result<Dialog, String> {
        let setting = self
            .service
            .resource_limit(limit)
            .map_err(|error| error.to_string())?;
        Ok(edit_form(setting, Some(scope)))
    }

    pub(crate) fn limits_dialog(&mut self) -> Result<Dialog, String> {
        let settings = self.service.resource_limits().map_err(|e| e.to_string())?;
        let names: Vec<_> = Limit::SETTINGS.iter().map(|limit| limit.name()).collect();
        Ok(Dialog::new(
            DialogKind::Limits(settings.clone()),
            "Resource limits",
            &overview(&settings),
            vec![Field::choice(CHOOSE, &names, names[0])],
        ))
    }

    pub(crate) fn save_limits_form(
        &mut self,
        screen: &mut Screen,
        dialog: &mut Dialog,
    ) -> Result<bool, String> {
        match &dialog.kind {
            DialogKind::Limits(settings) => {
                let chosen = dialog.get(CHOOSE);
                let setting = settings
                    .iter()
                    .find(|setting| setting.limit.name() == chosen)
                    .ok_or("Select a limit")?;
                *dialog = edit_form(setting.clone(), None);
                Ok(false)
            }
            DialogKind::Limit { expected, scope } => {
                let mut changes = Vec::new();
                for scope in scopes(*scope) {
                    let (labels, saved) = scope_fields(expected, scope);
                    if let Some(change) = change(dialog, labels, saved)? {
                        changes.push((scope, change));
                    }
                }
                if changes.is_empty() {
                    screen.message("Resource limit unchanged");
                    return Ok(true);
                }
                let saved = self
                    .service
                    .set_resource_limits(expected.limit, &changes, Some(expected))
                    .map_err(|e| e.to_string())?;
                let effective = effective_limit(&saved, scope.unwrap_or(LimitScope::Project));
                self.committed(
                    screen,
                    &format!(
                        "Saved {}: {} in force ({})",
                        saved.limit,
                        saved.limit.show(effective.value),
                        limit_source(effective.source)
                    ),
                );
                Ok(true)
            }
            _ => Err("Not a resource limit form".into()),
        }
    }

    /// The Raise and resume dialog of the current paused task, with a refused Resume's
    /// explanation when there is one.
    pub(crate) fn raise_dialog(
        &mut self,
        task: usize,
        refusal: Option<&str>,
    ) -> Result<Dialog, String> {
        let pause = self
            .stored
            .get(&task)
            .and_then(|task| task.attempts.last())
            .and_then(|attempt| attempt.resource_pause.clone())
            .ok_or("This task is not paused on a resource limit")?;
        let proposal = pause.proposal.map_or_else(String::new, |to| to.to_string());
        Ok(Dialog::new(
            DialogKind::RaiseLimit(task),
            "Raise and resume",
            &raise_body(task, &pause, refusal),
            vec![Field::text(NEW_VALUE, &proposal)],
        ))
    }

    pub(crate) fn raise_and_resume(
        &mut self,
        screen: &mut Screen,
        dialog: &mut Dialog,
        task: usize,
    ) -> Result<bool, String> {
        let to = number(dialog, NEW_VALUE)?;
        let (limit, from, to) = self
            .service
            .raise_paused_limit(task as i64, to)
            .map_err(|e| e.to_string())?;
        self.reload(screen)?;
        screen.message(format!("Raised {limit} from {from} to {to}"));
        self.run(screen);
        Ok(true)
    }
}
