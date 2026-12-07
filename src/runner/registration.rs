//! Instance-local ownership for supervisor startup, execution, and shutdown.
use crate::{
    application::{
        Service,
        overview::{Attention, CurrentTask, Project},
        situation::{Readiness, Situation},
    },
    instance::Paths,
    scratch::open_lock,
    storage::{Error, Result},
};
use std::{
    fs::{self, File, TryLockError},
    io,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

pub(crate) struct Registration {
    admission: Option<File>,
    _lease: super::process::Lease,
}

impl Registration {
    pub(crate) fn start(paths: &Paths, project: i64) -> Result<Self> {
        let admission = gate(paths)?;
        match admission.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(Error::Conflict(
                    "Instance shutdown is in progress; run again when it finishes".into(),
                ));
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        Ok(Self {
            admission: Some(admission),
            _lease: super::process::lock(&lease_path(paths, project))?,
        })
    }

    /// Shutdown can now see the running scheduler and request its pause.
    pub(crate) fn admitted(&mut self) {
        self.admission.take();
    }
}

pub(super) fn observer_admission(paths: &Paths) -> Result<Option<File>> {
    let gate = gate(paths)?;
    match gate.try_lock_shared() {
        Ok(()) => Ok(Some(gate)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(crate) fn close_admission(paths: &Paths, deadline: Instant) -> Result<File> {
    let gate = gate(paths)?;
    loop {
        match gate.try_lock() {
            Ok(()) => return Ok(gate),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Timed out waiting for supervisor startup or another shutdown",
                )
                .into());
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

pub(crate) fn active(paths: &Paths, project: i64) -> Result<Option<File>> {
    held(&lease_path(paths, project))
}

pub(super) fn held(path: &std::path::Path) -> Result<Option<File>> {
    let lease = match File::open(path) {
        Ok(lease) => lease,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(super::process::inspect(&lease, |_| Ok(()))?
        .is_none()
        .then_some(lease))
}

pub(crate) fn observer_alive(paths: &Paths) -> Result<bool> {
    Ok(held(&paths.state.join("runners/.observer.lock"))?.is_some())
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ListedProject {
    pub project: Project,
    pub runner_alive: bool,
    pub situation: Option<Situation>,
}

impl ListedProject {
    pub fn attention(&self) -> Attention {
        Attention::of(!self.project.root.is_dir(), self.situation.as_ref())
    }

    pub fn label(&self) -> &str {
        if self.attention() == Attention::Missing {
            return "Missing folder";
        }
        self.situation.as_ref().map_or("Idle", Situation::label)
    }
}

/// The CLI listing runs the read-only launch inspection inline.
pub(crate) fn listed(paths: &Paths, db: &crate::storage::Database) -> Result<Vec<ListedProject>> {
    listed_with(paths, db, |project, current| {
        pending_readiness(paths, project.id, &project.name, current.id).unwrap_or_default()
    })
}

/// Projects and CLI use the same liveness and read-only launch inspection as Current.
/// Projects supplies readiness from its background cache.
pub(crate) fn listed_with(
    paths: &Paths,
    db: &crate::storage::Database,
    mut readiness: impl FnMut(&Project, &CurrentTask) -> Readiness,
) -> Result<Vec<ListedProject>> {
    let observer = observer_alive(paths)?;
    crate::application::overview::projects(db)?
        .into_iter()
        .map(|project| {
            let mut runner_alive = active(paths, project.id)?.is_some();
            let situation = if let Some(current) = &project.current {
                let initial = current.situation(runner_alive, observer, &Readiness::Unknown);
                if initial == Situation::Queued && project.root.is_dir() {
                    let readiness = readiness(&project, current);
                    runner_alive = active(paths, project.id)?.is_some();
                    Some(current.situation(runner_alive, observer, &readiness))
                } else {
                    Some(initial)
                }
            } else {
                None
            };
            Ok(ListedProject {
                project,
                runner_alive,
                situation,
            })
        })
        .collect()
}

pub(crate) fn pending_readiness(
    paths: &Paths,
    project: i64,
    name: &str,
    task: i64,
) -> Result<Readiness> {
    let Some(db) = crate::storage::Database::open_existing(paths)? else {
        return Ok(Readiness::Unknown);
    };
    let mut service = Service::for_inspection(db, project, name.to_owned());
    Ok(service
        .pending_for_readiness(task)?
        .map_or(Readiness::Unknown, |task| {
            crate::readiness::inspect(&service, Some(&task), None).summary()
        }))
}

/// The project's runner lease, held so no runner starts; None while one is alive.
pub(crate) struct Claim(#[allow(dead_code)] File);

pub(crate) fn claim(paths: &Paths, project: i64) -> Result<Option<Claim>> {
    fs::create_dir_all(paths.state.join("runners"))?;
    let lease = open_lock(&lease_path(paths, project))?;
    match lease.try_lock() {
        Ok(()) => Ok(Some(Claim(lease))),
        Err(TryLockError::WouldBlock) => {
            // A status check holds the lease shared for an instant; a runner holds it exclusively.
            thread::sleep(Duration::from_millis(50));
            match lease.try_lock() {
                Ok(()) => Ok(Some(Claim(lease))),
                Err(TryLockError::WouldBlock) => Ok(None),
                Err(TryLockError::Error(error)) => Err(error.into()),
            }
        }
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(crate) fn lease_file(paths: &Paths, project: i64) -> PathBuf {
    lease_path(paths, project)
}

fn gate(paths: &Paths) -> io::Result<File> {
    let root = paths.state.join("runners");
    fs::create_dir_all(&root)?;
    open_lock(&root.join(".shutdown.lock"))
}

fn lease_path(paths: &Paths, project: i64) -> PathBuf {
    paths.state.join("runners").join(format!("{project}.lock"))
}
