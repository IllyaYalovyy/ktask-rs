//! The selected project's local maintenance opt-in, shared with the CLI.
use crate::{
    app::Screen,
    dialog::{BuildCachePlan, Dialog, DialogKind, Field},
    persistent::StoredWorkspace,
};

const COMMAND: &str = "Project command (blank turns it off)";
const TIMEOUT: &str = "Timeout (ms)";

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
        let fields = vec![
            Field::text(COMMAND, saved.command.as_deref().unwrap_or("")),
            Field::text(TIMEOUT, &saved.timeout_ms.to_string()),
        ];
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
                let timeout_ms = dialog
                    .get(TIMEOUT)
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .filter(|&timeout| timeout > 0)
                    .ok_or("Enter a positive timeout in milliseconds")?;
                let (title, detail, saved_message) = match command.as_deref() {
                    _ if command == expected.command => {
                        if timeout_ms == expected.timeout_ms {
                            return Ok(true);
                        }
                        (
                            "Change build cache timeout?",
                            format!("Timeout: {} ms → {timeout_ms} ms", expected.timeout_ms),
                            "Build cache timeout saved",
                        )
                    }
                    Some(command) => (
                        "Enable build cache maintenance?",
                        format!(
                            "Run before fresh tasks from this folder\nTimeout: {timeout_ms} ms\n\n{command}"
                        ),
                        "Build cache maintenance enabled",
                    ),
                    None => (
                        "Disable build cache maintenance?",
                        format!(
                            "Stop running this command\nSaved timeout: {timeout_ms} ms\n\n{}",
                            expected.command.as_deref().unwrap_or("")
                        ),
                        "Build cache maintenance disabled",
                    ),
                };
                let project = format!("Project {}\n{}", expected.project, expected.root.display());
                *dialog = Dialog::new(
                    DialogKind::BuildCacheConfirm(BuildCachePlan {
                        expected: expected.clone(),
                        command,
                        timeout_ms,
                        saved_message,
                    }),
                    title,
                    &format!("{project}\n{detail}"),
                    vec![],
                );
                Ok(false)
            }
            DialogKind::BuildCacheConfirm(plan) => {
                let paths = screen.instance.paths().map_err(|e| e.to_string())?;
                self.service
                    .save_cache_maintenance(
                        &paths,
                        &plan.expected,
                        plan.command.as_deref(),
                        plan.timeout_ms,
                    )
                    .map_err(|e| e.to_string())?;
                screen.message(plan.saved_message);
                Ok(true)
            }
            _ => Ok(true),
        }
    }
}
