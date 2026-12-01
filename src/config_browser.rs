//! The Configuration browser targets the same forms as the existing shortcuts.
use crate::{
    app::{Action, Screen},
    application::{
        categories::Scope, profiles::Effective, resource_limits::LimitScope,
        user_defaults::model_text,
    },
    configuration_ui::{
        BASELINE, CHECK_FIRST, DEFAULT_PROFILE, MODE, NETWORK, PLANNER, TIMEOUT, model_label,
    },
    forms::{MOUSE, PLANNER_APPROVAL},
    persistent::StoredWorkspace,
    resource::{Limit, Stored},
    storage::Result,
};
use ratatui::{crossterm::event::KeyCode, widgets::ListState};

pub(crate) const SCOPES: [&str; 3] = [
    "This project",
    "Defaults for new projects",
    "Shared instance",
];

pub(crate) struct Setting {
    pub name: String,
    pub value: String,
    pub action: Action,
    pub field: Option<String>,
    pub warning: Option<String>,
    pub note: Option<&'static str>,
}

impl Setting {
    fn new(name: &str, value: impl Into<String>, action: Action) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            action,
            field: None,
            warning: None,
            note: None,
        }
    }

    fn field(mut self, label: impl Into<String>) -> Self {
        self.field = Some(label.into());
        self
    }
}

#[derive(Default)]
pub(crate) struct Browser {
    pub scope: usize,
    lists: [ListState; SCOPES.len()],
    pub rows: Vec<Setting>,
    pub page: usize,
}

impl Browser {
    pub fn list(&mut self) -> &mut ListState {
        &mut self.lists[self.scope]
    }

    pub fn select(&mut self, index: usize) {
        if index < self.rows.len() {
            self.list().select(Some(index));
        }
    }

    pub fn selected(&self) -> Option<&Setting> {
        self.rows
            .get(self.lists[self.scope].selected().unwrap_or(0))
    }

    pub fn navigate(&mut self, key: KeyCode) {
        let pos = self.list().selected().unwrap_or(0);
        let last = self.rows.len().saturating_sub(1);
        let next = match key {
            KeyCode::Up => pos.saturating_sub(1),
            KeyCode::Down => pos.saturating_add(1),
            KeyCode::PageUp => pos.saturating_sub(self.page),
            KeyCode::PageDown => pos.saturating_add(self.page),
            KeyCode::Home => 0,
            KeyCode::End => last,
            _ => return,
        };
        self.select(next.min(last));
    }
}

fn describe<T>(value: Result<T>, format: impl FnOnce(T) -> String) -> String {
    value.map_or_else(|error| format!("Unavailable · {error}"), format)
}

fn enabled(on: bool) -> String {
    if on { "Enabled" } else { "Disabled" }.into()
}

fn approval(required: bool) -> String {
    if required {
        "Review required"
    } else {
        "Automatic"
    }
    .into()
}

fn models(values: Result<Vec<Effective>>, action: Action) -> Vec<Setting> {
    let (values, error) = match values {
        Ok(values) => (values, String::new()),
        Err(error) => (Vec::new(), format!("Unavailable · {error}")),
    };
    crate::application::configuration::MODEL_ROLES
        .iter()
        .enumerate()
        .map(|(index, role)| {
            let mut name = format!("{role} model");
            name[..1].make_ascii_uppercase();
            let value = values.get(index).map_or_else(
                || error.clone(),
                |row| {
                    format!(
                        "{} [{}]",
                        model_text(row.model.as_ref()),
                        row.source.label()
                    )
                },
            );
            let mut setting = Setting::new(&name, value, action).field(model_label(role));
            if action == Action::UserDefaults {
                setting.note =
                    Some("Also affects existing projects that inherit user default models.");
            }
            setting
        })
        .collect()
}

fn template_sources(scopes: impl IntoIterator<Item = Scope>) -> String {
    let (mut project, mut user, mut built_in) = (0, 0, 0);
    for scope in scopes {
        match scope {
            Scope::Project => project += 1,
            Scope::User => user += 1,
            Scope::BuiltIn => built_in += 1,
        }
    }
    let suffix = if project == 1 { "" } else { "s" };
    format!("{project} project override{suffix} · {user} user · {built_in} built-in")
}

impl StoredWorkspace {
    pub(crate) fn settings(&self, screen: &Screen, scope: usize) -> Vec<Setting> {
        match scope {
            0 => self.project_settings(screen),
            1 => self.new_project_settings(),
            _ => self.shared_settings(),
        }
    }

    fn project_settings(&self, screen: &Screen) -> Vec<Setting> {
        use Action::*;
        let service = &self.service;
        let mut rows = vec![
            Setting::new("Mouse", enabled(screen.mouse_enabled), Configure).field(MOUSE),
            Setting::new(
                "Planner approval",
                approval(self.review_required),
                Configure,
            )
            .field(PLANNER_APPROVAL),
            Setting::new(
                "Agent network",
                describe(service.agent_network(), enabled),
                Configure,
            )
            .field(NETWORK),
            Setting::new(
                "Baseline checks",
                describe(service.check_before_task(), enabled),
                Configure,
            )
            .field(CHECK_FIRST),
            Setting::new(
                "Delivery",
                describe(service.delivery_config(), |value| {
                    if value.remote.is_empty() || value.base_branch.is_empty() {
                        value.mode
                    } else {
                        format!("{} via {}/{}", value.mode, value.remote, value.base_branch)
                    }
                }),
                Delivery,
            ),
            Setting::new(
                "Storage",
                describe(service.retention_policy(), |value| {
                    format!("task output · {} days retention", value.days)
                }),
                Storage,
            ),
            Setting::new(
                "Project checks",
                describe(service.project_checks(), |checks| {
                    let active = checks.iter().filter(|check| check.enabled).count();
                    format!("{active} enabled of {}", checks.len())
                }),
                ProjectChecks,
            ),
            Setting::new(
                "Project profile",
                describe(service.selected_profile(), |profile| {
                    profile.map_or_else(|| "None".into(), |p| p.name)
                }),
                Profiles,
            ),
            Setting::new(
                "Default review lenses",
                describe(service.lens_defaults(), |names| {
                    if names.is_empty() {
                        "None".into()
                    } else {
                        names.join(", ")
                    }
                }),
                ProjectLensDefaults,
            ),
        ];
        rows.extend(models(service.effective_models(), ProjectModels));
        rows.extend([
            Setting::new(
                "Work categories",
                describe(service.categories(), |entries| {
                    template_sources(entries.into_iter().map(|entry| entry.category.scope))
                }),
                Categories,
            ),
            Setting::new(
                "Review lens overrides",
                describe(service.lenses(), |entries| {
                    template_sources(entries.into_iter().map(|entry| entry.lens.scope))
                }),
                Lenses,
            ),
            Setting::new(
                "Build cache",
                describe(service.cache_maintenance(), |cache| {
                    cache.command.unwrap_or_else(|| "Off".into())
                }),
                BuildCache,
            ),
            Setting::new(
                "Report and fix limits",
                describe(
                    service
                        .investigation_limits()
                        .and_then(|report| Ok((report, service.fix_limits()?))),
                    |(report, fix)| {
                        format!(
                            "Report {} min · fix {} min",
                            report.time_limit_ms / 60_000,
                            fix.time_limit_ms / 60_000
                        )
                    },
                ),
                ReportLimits,
            ),
        ]);
        rows.extend(self.limit_settings(false));
        rows
    }

    fn new_project_settings(&self) -> Vec<Setting> {
        use Action::UserDefaults;
        let service = &self.service;
        let defaults = service.user_defaults();
        let value = |format: fn(&crate::application::user_defaults::UserDefaults) -> String| {
            defaults
                .as_ref()
                .map_or_else(|error| format!("Unavailable · {error}"), format)
        };
        let mut rows = vec![
            Setting::new(
                "Agent network",
                value(|d| enabled(d.agent_network)),
                UserDefaults,
            )
            .field(NETWORK),
            Setting::new(
                "Baseline checks",
                value(|d| enabled(d.check_before_task)),
                UserDefaults,
            )
            .field(BASELINE),
            Setting::new(
                "Check timeout",
                value(|d| format!("{} ms", d.check_timeout_ms)),
                UserDefaults,
            )
            .field(TIMEOUT),
            Setting::new(
                "Planner approval",
                value(|d| approval(d.planner_approval.name() == "review_required")),
                UserDefaults,
            )
            .field(PLANNER),
            Setting::new(
                "Git delivery mode",
                value(|d| d.delivery_mode.clone()),
                UserDefaults,
            )
            .field(MODE),
            Setting::new(
                "Default profile",
                value(|d| d.default_profile.clone().unwrap_or_else(|| "None".into())),
                UserDefaults,
            )
            .field(DEFAULT_PROFILE),
        ];
        rows.extend(models(service.new_project_effective(), UserDefaults));
        rows
    }

    fn shared_settings(&self) -> Vec<Setting> {
        use Action::*;
        let service = &self.service;
        let mut rows = vec![
            Setting::new(
                "Model profiles",
                describe(service.profiles(), |profiles| {
                    format!("{} saved", profiles.len())
                }),
                Profiles,
            ),
            Setting::new(
                "Work category templates",
                describe(service.shared_categories(), |entries| {
                    format!("{} available templates", entries.len())
                }),
                SharedCategories,
            ),
            Setting::new(
                "Review lens templates",
                describe(service.shared_lenses(), |entries| {
                    format!("{} available templates", entries.len())
                }),
                SharedLenses,
            ),
        ];
        rows.extend(self.limit_settings(true));
        rows
    }

    fn limit_settings(&self, shared: bool) -> Vec<Setting> {
        Limit::SETTINGS
            .into_iter()
            .map(|limit| {
                let setting = self.service.resource_limit(limit);
                let warning = setting
                    .as_ref()
                    .ok()
                    .and_then(|setting| setting.warning.clone());
                let value = describe(setting, |setting| {
                    let (value, ceiling, source) = if shared {
                        let layer =
                            limit.resolve((None, None), Stored::default(), setting.instance);
                        (layer.value, layer.ceiling, layer.source)
                    } else {
                        (setting.value, setting.ceiling, setting.source)
                    };
                    let source = match source {
                        "project" => "project override",
                        "instance" => "instance default",
                        "default" => "built-in",
                        "automatic" => "automatic raise",
                        _ => "environment",
                    };
                    format!("{value} / {ceiling} [{source}]")
                });
                let scope = if shared {
                    LimitScope::Instance
                } else {
                    LimitScope::Project
                };
                let mut row =
                    Setting::new(limit.name(), value, Action::EditResourceLimit(limit, scope));
                row.warning = warning.filter(|_| !shared);
                row
            })
            .collect()
    }
}
