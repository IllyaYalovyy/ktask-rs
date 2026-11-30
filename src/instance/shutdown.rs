//! Every long-lived ktask process of an instance (a TUI window, an MCP server) registers a
//! session here, so `shutdown` can ask it to end and wait until it has.
use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use super::Paths;
use crate::scratch::{LEASE_NAME, Scratch, open_lock};

const REQUEST: &str = "close";

// Keep the kernel lease until process exit, after normal terminal and scratch cleanup.
// The installer cannot replace the executable while any process still runs from it.
static PROCESS_LEASE: OnceLock<File> = OnceLock::new();

/// Where sessions register. It is under the state directory because every process of an
/// instance shares that directory, whatever environment started it: a client such as an
/// editor may start `ktask mcp` without `XDG_RUNTIME_DIR`, and a shutdown from a shell must
/// still find it.
fn registry(paths: &Paths) -> PathBuf {
    paths.state.join("run").join("tui")
}

/// Every place a running session may have registered: the registry, and the runtime
/// directory that versions before 0.70.2 used when `XDG_RUNTIME_DIR` was set, so a shutdown
/// before an upgrade reaches them too.
fn registries(paths: &Paths) -> Vec<PathBuf> {
    let mut roots = vec![registry(paths)];
    let earlier = paths.runtime.join("tui");
    if !roots.contains(&earlier) {
        roots.push(earlier);
    }
    roots
}

pub(crate) struct Session(Scratch);

impl Session {
    pub(crate) fn register(paths: &Paths) -> io::Result<Self> {
        let root = registry(paths);
        fs::create_dir_all(&root)?;
        let gate = open_lock(&root.join(".shutdown.lock"))?;
        match gate.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::other(
                    "Instance shutdown is in progress; start ktask again when it finishes",
                ));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
        let session = Scratch::new_in_background(&root)?;
        PROCESS_LEASE
            .set(session.child_lease()?)
            .map_err(|_| io::Error::other("This process already registered a session"))?;
        Ok(Self(session))
    }

    pub(crate) fn close_requested(&self) -> io::Result<bool> {
        self.0.path().join(REQUEST).try_exists()
    }

    pub(crate) fn close(self) -> io::Result<()> {
        self.0.close()
    }
}

/// The instance gate serializes shutdowns and prevents new registrations while shutdown is
/// in progress. Existing sessions own separate lifetime leases.
pub(crate) struct Shutdown {
    _gates: Vec<File>,
    sessions: Vec<File>,
}

impl Shutdown {
    pub(crate) fn request(paths: &Paths) -> io::Result<Self> {
        let mut gates = Vec::new();
        let mut sessions = Vec::new();
        for root in registries(paths) {
            fs::create_dir_all(&root)?;
            let gate = open_lock(&root.join(".shutdown.lock"))?;
            wait_for_lock(
                || gate.try_lock(),
                Instant::now() + crate::runner::control::PATIENCE,
                "Timed out waiting for the shutdown gate",
            )?;
            gates.push(gate);
            Scratch::reclaim(&root)?;
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                if !entry.file_name().to_string_lossy().starts_with("run-") {
                    continue;
                }
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => sessions.extend(request_close(&entry.path())?),
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(Self {
            _gates: gates,
            sessions,
        })
    }

    /// How many live sessions were asked to end.
    pub(crate) fn sessions(&self) -> usize {
        self.sessions.len()
    }

    pub(crate) fn wait(&self) -> io::Result<()> {
        let deadline = Instant::now() + crate::runner::control::PATIENCE;
        for lease in &self.sessions {
            wait_for_lock(
                || lease.try_lock_shared(),
                deadline,
                "Timed out waiting for a ktask window or MCP server to close",
            )?;
        }
        Ok(())
    }
}

fn wait_for_lock(
    lock: impl Fn() -> Result<(), TryLockError>,
    deadline: Instant,
    timeout: &str,
) -> io::Result<()> {
    loop {
        match lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, timeout));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

fn request_close(path: &Path) -> io::Result<Option<File>> {
    let lease = match File::open(path.join(LEASE_NAME)) {
        Ok(lease) => lease,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match fs::write(path.join(REQUEST), []) {
        Ok(()) => Ok(Some(lease)),
        // The session can end naturally while shutdown is taking its snapshot.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(lease)),
        Err(error) => Err(error),
    }
}
