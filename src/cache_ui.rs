//! The selected project's local maintenance opt-in, shared with the CLI.
use crate::{
    app::Screen,
    dialog::{BuildCachePlan, Dialog, DialogKind, Field},
    persistent::StoredWorkspace,
};

const COMMAND: &str = "Project command (blank turns it off)";

impl StoredWorkspace {
    pub(crate) fn open_build_cache(&self) -> Result<Dialog, String> {
        let saved = self
            .service
            .cache_maintenance()
            .map_err(|e| e.to_string())?;
        let body = format!(
            "Project {}\n{}\nMaintenance: {}\nThe command runs from this folder before fresh tasks. The project owns its cache and coordinates with other builds.",
            saved.project,
            saved.root.display(),
            if saved.command.is_some() { "On" } else { "Off" },
        );
        let fields = vec![Field::text(COMMAND, saved.command.as_deref().unwrap_or(""))];
        Ok(Dialog::new(
            DialogKind::BuildCache(saved),
            "Build cache",
            &body,
            fields,
        ))
    }

    pub(crate) fn save_build_cache(
        &self,
        screen: &mut Screen,
        dialog: &mut Dialog,
    ) -> Result<bool, String> {
        match &dialog.kind {
            DialogKind::BuildCache(expected) => {
                let input = dialog.get(COMMAND);
                let command = (!input.trim().is_empty()).then(|| input.to_owned());
                if command == expected.command {
                    return Ok(true);
                }
                let project = format!("Project {}\n{}", expected.project, expected.root.display());
                let (title, body) = match &command {
                    Some(command) => (
                        "Enable build cache maintenance?",
                        format!("{project}\nRun before fresh tasks from this folder\n\n{command}"),
                    ),
                    None => (
                        "Disable build cache maintenance?",
                        format!(
                            "{project}\nStop running this command\n\n{}",
                            expected.command.as_deref().unwrap_or("")
                        ),
                    ),
                };
                *dialog = Dialog::new(
                    DialogKind::BuildCacheConfirm(BuildCachePlan {
                        expected: expected.clone(),
                        command,
                    }),
                    title,
                    &body,
                    vec![],
                );
                Ok(false)
            }
            DialogKind::BuildCacheConfirm(plan) => {
                let paths = screen.instance.paths().map_err(|e| e.to_string())?;
                self.service
                    .save_cache_maintenance(&paths, &plan.expected, plan.command.as_deref())
                    .map_err(|e| e.to_string())?;
                screen.message(if plan.command.is_some() {
                    "Build cache maintenance enabled"
                } else {
                    "Build cache maintenance disabled"
                });
                Ok(true)
            }
            _ => Ok(true),
        }
    }
}
