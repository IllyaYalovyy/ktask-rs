use crate::{
    application::situation::Readiness,
    instance::Paths,
    runner::registration::{self, ListedProject},
    storage::{Database, Result},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

// Git, tool availability and workspace locks can change without a database write.
// Recheck them on a slower schedule than the list and runner liveness.
const RECHECK_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, PartialEq, Eq, Hash)]
struct Pending {
    project: i64,
    name: String,
    root: PathBuf,
    task: i64,
    version: i64,
    has_enabled_check: bool,
}

#[derive(Default)]
struct Entry {
    result: Option<(Instant, Readiness)>,
    checking: bool,
}

#[derive(Default)]
pub(super) struct Inspections {
    entries: HashMap<Pending, Entry>,
    worker: Option<JoinHandle<Vec<(Pending, Readiness)>>>,
    cancelled: Arc<AtomicBool>,
}

impl Inspections {
    pub(super) fn finished(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    pub(super) fn list(&mut self, paths: &Paths, db: &Database) -> Result<Vec<ListedProject>> {
        self.collect();
        let mut pending = HashSet::new();
        let rows = registration::listed_with(paths, db, |project, task| {
            let key = Pending {
                project: project.id,
                name: project.name.clone(),
                root: project.root.clone(),
                task: task.id,
                version: task.version,
                has_enabled_check: task.has_enabled_check,
            };
            let readiness = self
                .entries
                .get(&key)
                .and_then(|entry| entry.result.as_ref())
                .map_or(Readiness::Unknown, |(_, readiness)| readiness.clone());
            pending.insert(key);
            readiness
        })?;
        self.entries.retain(|key, _| pending.contains(key));
        for key in pending {
            self.entries.entry(key).or_default();
        }
        self.schedule(paths);
        Ok(rows)
    }

    fn collect(&mut self) {
        if !self.finished() {
            return;
        }
        let worker = self.worker.take().expect("finished inspection");
        let now = Instant::now();
        for (key, readiness) in worker.join().unwrap_or_default() {
            // A task, checkout or check setting may have changed during the inspection.
            if let Some(entry) = self.entries.get_mut(&key).filter(|entry| entry.checking) {
                entry.result = Some((now, readiness));
            }
        }
        for entry in self.entries.values_mut() {
            entry.checking = false;
        }
    }

    fn schedule(&mut self, paths: &Paths) {
        if self.worker.is_some() {
            return;
        }
        let due: Vec<_> = self
            .entries
            .iter_mut()
            .filter(|(_, entry)| {
                entry
                    .result
                    .as_ref()
                    .is_none_or(|(checked, _)| checked.elapsed() >= RECHECK_INTERVAL)
            })
            .map(|(key, entry)| {
                entry.checking = true;
                key.clone()
            })
            .collect();
        if due.is_empty() {
            return;
        }
        let paths = paths.clone();
        let cancelled = Arc::clone(&self.cancelled);
        self.worker = Some(thread::spawn(move || {
            due.into_iter()
                .take_while(|_| !cancelled.load(Ordering::Relaxed))
                .map(|key| {
                    let readiness =
                        registration::pending_readiness(&paths, key.project, &key.name, key.task)
                            .unwrap_or_default();
                    (key, readiness)
                })
                .collect()
        }));
    }
}

impl Drop for Inspections {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
