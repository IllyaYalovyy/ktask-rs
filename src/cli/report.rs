//! `ktask report`: the factory reports, their threshold, and writing the one that is due.
use super::{Failure, Result, args::ReportAction, output::Reply};
use crate::{
    application::Service,
    instance::Paths,
    runner::report::{self, Outcome},
};
use serde_json::json;
use std::sync::atomic::AtomicBool;

pub(super) fn report(service: &mut Service, paths: &Paths, action: &ReportAction) -> Result<Reply> {
    match action {
        ReportAction::List => {
            let overview = service.factory_overview()?;
            let mut text = format!(
                "A report falls due every {} delivered task(s), across all projects. Delivered now: {} · next at {}\n",
                overview.every, overview.delivered, overview.next_at
            );
            if overview.reports.is_empty() {
                text.push_str("No report has been written yet.\n");
            }
            for report in &overview.reports {
                text.push_str(&format!(
                    "#{}\t{}\t{} delivered\t{}\n",
                    report.id,
                    if report.error.is_some() {
                        "failed"
                    } else {
                        "ready"
                    },
                    report.delivered,
                    match &report.error {
                        Some(error) => super::output::safe(error),
                        None => format!(
                            "{} trap(s), {} task(s) filed, {} earlier improvement(s) checked",
                            report.traps.len(),
                            report.filed.len(),
                            report.effects.len()
                        ),
                    }
                ));
            }
            Ok(Reply {
                data: json!({"every": overview.every, "delivered": overview.delivered, "next_at": overview.next_at, "reports": overview.reports}),
                text,
            })
        }
        ReportAction::Show { id } => {
            let report = service.factory_report(*id)?.ok_or_else(|| {
                Failure::missing(match id {
                    Some(id) => format!("No factory report #{id}; list them with `report list`"),
                    None => "No factory report has been written yet".to_owned(),
                })
            })?;
            Ok(Reply {
                text: report.text(),
                data: json!({"report": report}),
            })
        }
        ReportAction::Interval { every } => {
            if let Some(every) = every {
                service.set_factory_report_every(*every)?;
            }
            let every = service.factory_report_every()?;
            Ok(Reply {
                data: json!({"every": every}),
                text: format!(
                    "A report falls due every {every} delivered task(s), across all projects.\n"
                ),
            })
        }
        ReportAction::Run => {
            let outcome = report::run_due(paths, &AtomicBool::new(false))?;
            let (name, text) = match &outcome {
                Outcome::Idle => ("idle", "No report is due.\n".to_owned()),
                Outcome::Written(id) => ("written", format!("Factory report #{id} written.\n")),
                Outcome::Failed(error) => (
                    "failed",
                    format!(
                        "The report could not be written and is noted; the next one falls due at the next threshold: {}\n",
                        super::output::safe(error)
                    ),
                ),
                Outcome::Stopped => (
                    "stopped",
                    "Stopped before the report was written.\n".to_owned(),
                ),
            };
            let id = match outcome {
                Outcome::Written(id) => Some(id),
                _ => None,
            };
            Ok(Reply {
                data: json!({"outcome": name, "report": id}),
                text,
            })
        }
    }
}
