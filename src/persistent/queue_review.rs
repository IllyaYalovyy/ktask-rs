use super::{AtomicBool, Ordering, Screen, StoredWorkspace};
use crate::{
    application::Service,
    dialog::{Dialog, DialogKind},
    presentation::queue_review_text,
    runner::queue_review::{Request, Response, continue_queue},
    storage::{Database, Error, Result},
};
use std::{sync::Arc, thread::JoinHandle};

pub(super) struct Job {
    cancelled: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<Response>>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl StoredWorkspace {
    pub(super) fn start_queue_review(
        &mut self,
        screen: &Screen,
    ) -> std::result::Result<Dialog, String> {
        let paths = screen.instance.paths().map_err(|error| error.to_string())?;
        let request = Request::prepare(&self.service, &paths).map_err(|error| error.to_string())?;
        let progress = request.progress();
        let project = self.service.project_id;
        let name = self.service.project_name.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        self.queue_review = Some(Job {
            cancelled,
            handle: Some(std::thread::spawn(move || {
                let db = Database::open_existing(&paths)?
                    .ok_or_else(|| Error::Conflict("The ktask database is gone".into()))?;
                let service = Service::for_inspection(db, project, name);
                request.run(&service, &paths, || Ok(!stop.load(Ordering::Relaxed)))
            })),
        });
        Ok(Dialog::new(
            DialogKind::QueueReviewPending,
            "Reviewing queue",
            &format!("{progress}\nCancel stops the request."),
            vec![],
        ))
    }

    pub(super) fn poll_queue_review(&mut self, screen: &mut Screen) -> bool {
        let Some(job) = &mut self.queue_review else {
            return false;
        };
        if !screen
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, DialogKind::QueueReviewPending))
        {
            self.queue_review.take();
            return true;
        }
        if !job
            .handle
            .as_ref()
            .expect("queue review worker")
            .is_finished()
        {
            return false;
        }
        let handle = job.handle.take().expect("queue review worker");
        self.queue_review.take();
        let result = handle
            .join()
            .unwrap_or_else(|_| Err(Error::Conflict("Queue review worker panicked".into())))
            .and_then(|response| {
                // Read before publication so a concurrent queue edit always triggers refresh.
                let data_version = self.service.data_version()?;
                let paths = screen.instance.paths()?;
                let reviewed = response.finish(&mut self.service, &paths)?;
                continue_queue(&mut self.service, &paths, &reviewed);
                for receipt in &reviewed.discussion {
                    if let Err(error) = self.brief_in_background(screen, receipt.task_id) {
                        screen.message(error);
                    }
                }
                if let Err(error) = self.check_reversals_in_background(screen) {
                    screen.message(error);
                }
                let body = queue_review_text::review(&reviewed);
                // Outcomes, filed tasks and posted questions change the queue behind the
                // report.
                if (!reviewed.outcomes.is_empty()
                    || !reviewed.reversals.is_empty()
                    || !reviewed.discussion.is_empty())
                    && let Err(error) = self.reload(screen)
                {
                    screen.message(format!("Review applied, but queue refresh failed: {error}"));
                }
                Ok(Dialog::new(
                    DialogKind::QueueReview {
                        snapshot: reviewed.current_snapshot,
                        data_version,
                        stale: reviewed.stale,
                        may_approve: reviewed.may_approve,
                    },
                    "Queue review",
                    &body,
                    vec![],
                ))
            });
        screen.dialog = None;
        match result {
            Ok(dialog) => screen.dialog = Some(dialog),
            Err(error) => screen.message(error.to_string()),
        }
        true
    }
}

pub(super) fn refresh(service: &Service, dialog: &mut Dialog) -> bool {
    let DialogKind::QueueReview {
        snapshot,
        data_version,
        stale,
        may_approve,
    } = &mut dialog.kind
    else {
        return false;
    };
    if *stale {
        return false;
    }
    match service.data_version().and_then(|updated| {
        if updated != *data_version {
            *stale = service.read_queue_review(false, *may_approve)?.id() != *snapshot;
            *data_version = updated;
        }
        Ok(())
    }) {
        Ok(()) if *stale => {
            dialog.error = queue_review_text::STALE.into();
            true
        }
        Ok(()) => !std::mem::take(&mut dialog.error).is_empty(),
        Err(error) => {
            let error = error.to_string();
            if dialog.error == error {
                return false;
            }
            dialog.error = error;
            true
        }
    }
}
