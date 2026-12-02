//! The Configuration browser targets the same forms as the existing shortcuts.
use crate::{
    app::{Action, Screen},
    application::{
        categories::Scope,
        preferences::PlannerApproval,
        profiles::{Effective, Source},
        resource_limits::{LimitScope, LimitSetting},
        user_defaults::model_text,
    },
    configuration_ui::{
        BASELINE, CHECK_FIRST, DEFAULT_PROFILE, MODE, NETWORK, PLANNER, TIMEOUT, delivery_label,
        model_label, switch_label,
    },
    forms::{MOUSE, PLANNER_APPROVAL},
    limits_ui::{effective_limit, limit_source},
    persistent::StoredWorkspace,
    report_ui::minutes,
    resource::Limit,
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
    pub detail: Option<String>,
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
            detail: None,
        }
    }

    fn field(mut self, label: impl Into<String>) -> Self {
        self.field = Some(label.into());
        self
    }
}

pub(crate) struct Settings {
    pub rows: Vec<Setting>,
    pub warning_count: usize,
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

fn describe<T, E: std::fmt::Display>(
    value: std::result::Result<T, E>,
    format: impl FnOnce(T) -> String,
) -> String {
    value.map_or_else(|error| format!("Unavailable · {error}"), format)
}

fn enabled(on: bool) -> String {
    if on { "Enabled" } else { "Disabled" }.into()
}

fn approval(value: PlannerApproval) -> String {
    if value == PlannerApproval::ReviewRequired {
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
                setting.note = Some(match values.get(index).map(|row| &row.source) {
                    Some(Source::Profile(_)) => {
                        "The profile supplies this value. The form edits the user fallback."
                    }
                    _ => "Also affects existing projects that inherit user default models.",
                });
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
    pub(crate) fn settings(&self, screen: &Screen, scope: usize) -> Settings {
        let mut rows = match scope {
            0 => self.project_settings(screen),
            1 => self.new_project_settings(),
            _ => self.shared_settings(),
        };
        let limits: Vec<_> = Limit::SETTINGS
            .into_iter()
            .map(|limit| (limit, self.service.resource_limit(limit)))
            .collect();
        let warning_count = limits
            .iter()
            .filter(|(_, setting)| {
                setting
                    .as_ref()
                    .is_ok_and(|setting| setting.warning.is_some())
            })
            .count();
        match scope {
            0 => rows.extend(limit_settings(LimitScope::Project, limits)),
            1 => {}
            _ => rows.extend(limit_settings(LimitScope::Instance, limits)),
        }
        Settings {
            rows,
            warning_count,
        }
    }

    fn project_settings(&self, screen: &Screen) -> Vec<Setting> {
        use Action::*;
        let service = &self.service;
        let preferences = screen
            .instance
            .paths()
            .map_err(Into::into)
            .and_then(|paths| service.preferences(&paths.config));
        let mut rows = vec![
            Setting::new(
                MOUSE,
                describe(preferences.as_ref(), |saved| enabled(saved.mouse)),
                Configure,
            )
            .field(MOUSE),
            Setting::new(
                PLANNER_APPROVAL,
                describe(preferences, |saved| approval(saved.planner_approval)),
                Configure,
            )
            .field(PLANNER_APPROVAL),
            Setting::new(
                NETWORK,
                describe(service.agent_network(), |on| switch_label(on).into()),
                Configure,
            )
            .field(NETWORK),
            Setting::new(
                CHECK_FIRST,
                describe(service.check_before_task(), |on| switch_label(on).into()),
                Configure,
            )
            .field(CHECK_FIRST),
            Setting::new(
                "Delivery",
                describe(service.delivery_config(), |value| {
                    let mode = delivery_label(&value.mode);
                    if value.mode == "local" {
                        mode.into()
                    } else if value.remote.is_empty() || value.base_branch.is_empty() {
                        format!("{mode} · remote or base branch not set")
                    } else {
                        format!("{mode} via {}/{}", value.remote, value.base_branch)
                    }
                }),
                Delivery,
            ),
            {
                let mut storage = Setting::new(
                    "Storage",
                    describe(service.retention_policy(), |value| {
                        format!("task output · {} days retention", value.days)
                    }),
                    Storage,
                );
                storage.detail = Some(format!(
                    "{}\n{}",
                    storage.value,
                    describe(
                        service.effective_storage_budget(),
                        |(bytes, files)| format!(
                            "Effective budget: {bytes} bytes · {files} files/directories"
                        )
                    )
                ));
                storage
            },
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
                ProjectProfile,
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
                ProjectCategories,
            ),
            Setting::new(
                "Review lens overrides",
                describe(service.lenses(), |entries| {
                    template_sources(entries.into_iter().map(|entry| entry.lens.scope))
                }),
                ProjectLenses,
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
                            minutes(report.time_limit_ms),
                            minutes(fix.time_limit_ms)
                        )
                    },
                ),
                ReportLimits,
            ),
        ]);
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
                NETWORK,
                value(|d| switch_label(d.agent_network).into()),
                UserDefaults,
            )
            .field(NETWORK),
            Setting::new(
                BASELINE,
                value(|d| switch_label(d.check_before_task).into()),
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
                PLANNER,
                value(|d| approval(d.planner_approval)),
                UserDefaults,
            )
            .field(PLANNER),
            Setting::new(
                "Git delivery mode",
                value(|d| delivery_label(&d.delivery_mode).into()),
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
        vec![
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
        ]
    }
}

fn limit_settings(scope: LimitScope, limits: Vec<(Limit, Result<LimitSetting>)>) -> Vec<Setting> {
    limits
        .into_iter()
        .map(|(limit, setting)| {
            let action = Action::EditResourceLimit(limit, scope);
            let setting = match setting {
                Ok(setting) => setting,
                Err(error) => {
                    return Setting::new(limit.name(), format!("Unavailable · {error}"), action);
                }
            };
            let effective = effective_limit(&setting, scope);
            let value = limit.show(effective.value);
            let ceiling = limit.show(effective.ceiling);
            let source = limit_source(effective.source);
            let ceiling_override = if limit.env_ceiling().is_some() {
                " [environment]"
            } else {
                ""
            };
            let mut row = Setting::new(limit.name(), format!("{value} [{source}]"), action);
            row.detail = Some(format!(
                "Value: {value} [{source}] · Ceiling: {ceiling}{ceiling_override}"
            ));
            if limit.env_ceiling().is_some() && effective.source != "env" {
                row.value.push_str(" · ceiling from environment");
            }
            if scope == LimitScope::Project {
                row.warning = setting.warning;
            }
            row
        })
        .collect()
}
