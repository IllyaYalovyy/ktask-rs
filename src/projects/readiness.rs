use crate::{
    application::{overview::ReadinessInputs, situation::Readiness},
    instance::Paths,
    runner::registration::{self, ListedProject},
    storage::{Database, Result},
};
use std::{
    collections::{HashMap, HashSet, hash_map},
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

/// The stored facts that invalidate a pending inspection. When launch inspection
/// reads another fact from storage, project it in the overview SELECT and carry
/// it through CurrentTask's ReadinessInputs into this key.
#[derive(PartialEq, Eq)]
struct Pending {
    name: String,
    root: PathBuf,
    task: i64,
    inputs: ReadinessInputs,
}

struct Entry {
    pending: Pending,
    readiness: Readiness,
    checked: Option<Instant>,
    checking: bool,
}

impl Entry {
    fn new(pending: Pending) -> Self {
        Self {
            pending,
            readiness: Readiness::Unknown,
            checked: None,
            checking: false,
        }
    }

    fn invalidate(&mut self) {
        self.checked = None;
        self.checking = false;
    }

    fn complete(&mut self, readiness: Option<&Readiness>) {
        self.invalidate();
        if let Some(readiness) = readiness.filter(|result| **result != Readiness::Unknown) {
            self.readiness = readiness.clone();
            self.checked = Some(Instant::now());
        }
    }
}

#[derive(Default)]
pub(super) struct Inspections {
    entries: HashMap<i64, Entry>,
    worker: Option<JoinHandle<HashMap<i64, Readiness>>>,
    cancelled: Arc<AtomicBool>,
}

impl Inspections {
    pub(super) fn finished(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Whether an inspection is running or finished and not yet taken up by `list`.
    pub(super) fn running(&self) -> bool {
        self.worker.is_some()
    }

    /// Test synchronisation (`crate::sync`): blocks until the running inspection is done.
    pub(super) fn wait(&self) {
        while self
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            thread::yield_now();
        }
    }

    /// Test synchronisation: every periodic recheck is due.
    pub(super) fn expire(&mut self) {
        for entry in self.entries.values_mut() {
            entry.checked = None;
        }
    }

    pub(super) fn list(&mut self, paths: &Paths, db: &Database) -> Result<Vec<ListedProject>> {
        let completed = self.finished().then(|| {
            self.worker
                .take()
                .expect("finished inspection")
                .join()
                .unwrap_or_default()
        });
        let mut due = Vec::new();
        let mut eligible = HashSet::new();
        let rows = registration::listed_with(paths, db, |project, task| {
            eligible.insert(project.id);
            let key = Pending {
                name: project.name.clone(),
                root: project.root.clone(),
                task: task.id,
                inputs: task.readiness.clone(),
            };
            let entry = match self.entries.entry(project.id) {
                hash_map::Entry::Occupied(slot) => {
                    let entry = slot.into_mut();
                    if entry.pending.task != key.task {
                        *entry = Entry::new(key);
                    } else if entry.pending != key {
                        entry.pending = key;
                        entry.invalidate();
                    }
                    entry
                }
                hash_map::Entry::Vacant(slot) => slot.insert(Entry::new(key)),
            };
            // Compare the current inputs before accepting a finished inspection.
            if let Some(results) = completed.as_ref().filter(|_| entry.checking) {
                entry.complete(results.get(&project.id));
                // An inconclusive result retries on the next regular refresh.
            } else if self.worker.is_none()
                && entry
                    .checked
                    .is_none_or(|checked| checked.elapsed() >= RECHECK_INTERVAL)
            {
                due.push((project.id, project.name.clone(), task.id));
            }
            entry.readiness.clone()
        })?;
        let current: HashMap<_, _> = rows
            .iter()
            .filter_map(|row| {
                row.project
                    .current
                    .as_ref()
                    .map(|task| (row.project.id, task.id))
            })
            .collect();
        self.entries.retain(|project, entry| {
            if !eligible.contains(project) {
                entry.invalidate();
            }
            current.get(project) == Some(&entry.pending.task)
        });
        self.schedule(paths, due);
        Ok(rows)
    }

    fn schedule(&mut self, paths: &Paths, due: Vec<(i64, String, i64)>) {
        if due.is_empty() {
            return;
        }
        for (project, _, _) in &due {
            self.entries
                .get_mut(project)
                .expect("due inspection")
                .checking = true;
        }
        let paths = paths.clone();
        let cancelled = Arc::clone(&self.cancelled);
        self.worker = Some(thread::spawn(move || {
            due.into_iter()
                .take_while(|_| !cancelled.load(Ordering::Relaxed))
                .map(|(project, name, task)| {
                    let readiness = registration::pending_readiness(&paths, project, &name, task)
                        .unwrap_or_default();
                    (project, readiness)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        application::{Definition, Kind, Service, situation::Situation},
        scratch::Scratch,
    };

    fn wait_for_inspection(inspections: &Inspections) {
        let deadline = Instant::now() + Duration::from_secs(600);
        while !inspections.finished() {
            assert!(Instant::now() < deadline, "inspection did not finish");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn inconclusive_inspection_preserves_the_last_result_and_retries_on_the_next_list() -> Result<()>
    {
        let sandbox = Scratch::new(&std::env::temp_dir().join("ktask-tests"))?;
        let root = sandbox.path();
        let paths = Paths {
            state: root.join("state"),
            config: root.join("config"),
            cache: root.join("cache"),
            data: root.join("data"),
            runtime: root.join("runtime"),
            executable: std::env::current_exe()?,
        };
        let mut service = Service::open(Database::open(&paths)?, root, Some("project"))?;
        service.create(
            &[Definition {
                title: "Pending work".into(),
                goal: "Inspect the pending task".into(),
                criteria: vec!["Inspect readiness".into()],
                kind: Kind::Ai,
                category: None,
                lenses: None,
                models: [None, None, None, None],
                attempt_limit: Some(1),
                timeout_ms: Some(600_000),
                stage_timeout_ms: None,
                check_runs: 1,
            }],
            None,
            true,
        )?;
        let db = Database::open(&paths)?;
        let mut inspections = Inspections::default();
        assert_eq!(
            inspections.list(&paths, &db)?[0].situation,
            Some(Situation::Queued)
        );
        wait_for_inspection(&inspections);
        let known = inspections.list(&paths, &db)?[0].situation.clone();
        assert!(matches!(known, Some(Situation::Setup(_))));

        service.set_agent_network(false)?;
        let missing = Paths {
            state: root.join("unavailable"),
            ..paths.clone()
        };
        assert_eq!(inspections.list(&missing, &db)?[0].situation, known);
        wait_for_inspection(&inspections);
        assert_eq!(inspections.list(&missing, &db)?[0].situation, known);
        assert!(inspections.worker.is_none(), "wait for the next refresh");

        assert_eq!(inspections.list(&paths, &db)?[0].situation, known);
        wait_for_inspection(&inspections);
        assert_eq!(inspections.list(&paths, &db)?[0].situation, known);
        assert!(inspections.entries[&service.project_id].checked.is_some());
        Ok(())
    }
}
