//! Durable application storage. UI state and deterministic execution fixtures do not belong here.
pub mod execution;
mod migrations;
pub(crate) mod output_reference;
pub(crate) use output_reference::OutputReference;
pub mod ordering;
pub mod usage;

use std::{
    fmt, fs,
    fs::TryLockError,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use rusqlite::{
    Connection, OpenFlags,
    trace::{TraceEvent, TraceEventCodes},
};

use crate::{instance::Paths, startup::Progress};

/// Why this process could not remove the retired investigations folder, until it is shown.
static OPEN_WARNING: Mutex<Option<String>> = Mutex::new(None);

/// The warning of a failed removal at open, handed over once: the TUI shows it at startup and
/// a command prints it when it ends. Background processes never show one.
pub(crate) fn take_open_warning() -> Option<String> {
    OPEN_WARNING.lock().unwrap().take()
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Sql(rusqlite::Error),
    Incompatible(String),
    Conflict(String),
    /// A storage limit stopped its producer; the supervisor diagnoses it before pausing.
    Breach(Box<crate::resource::Breach>),
    /// The shared storage budget refused a write; nothing of it was stored.
    Capacity(Box<crate::resource::StorageRefusal>),
}

impl Error {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Conflict(message) => message,
            Self::Breach(breach) => breach.reason,
            Self::Capacity(refusal) => refusal.reason,
            other => other.to_string(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(out, "storage: {error}"),
            Self::Sql(error) => write!(out, "database: {error}"),
            Self::Incompatible(message) => write!(out, "incompatible database: {message}"),
            Self::Conflict(message) => write!(out, "command conflict: {message}"),
            Self::Breach(breach) => write!(out, "command conflict: {}", breach.reason),
            Self::Capacity(refusal) => write!(out, "command conflict: {}", refusal.reason),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sql(error) => Some(error),
            Self::Incompatible(_) | Self::Conflict(_) | Self::Breach(_) | Self::Capacity(_) => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// How long a connection waits for another's write. Every project's supervisor and TUI share
/// one database file and commits are flushed to disk, so under many projects' output a writer
/// can queue for seconds; it waits rather than failing its attempt.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// The wait a fixture set in place of [`BUSY_TIMEOUT`], in milliseconds; 0 when none did.
static FIXTURE_BUSY_TIMEOUT_MS: AtomicU64 = AtomicU64::new(0);

/// Has every connection this process opens from now on wait only `wait` for another's
/// write, for an integration fixture that holds the store locked. Only a process of the
/// Development instance calls it. It changes how soon a wait gives up, never what is stored.
pub(crate) fn set_fixture_busy_timeout(wait: Duration) {
    let wait = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX).max(1);
    FIXTURE_BUSY_TIMEOUT_MS.store(wait, Ordering::Relaxed);
}

fn busy_timeout() -> Duration {
    match FIXTURE_BUSY_TIMEOUT_MS.load(Ordering::Relaxed) {
        0 => BUSY_TIMEOUT,
        wait => Duration::from_millis(wait),
    }
}

/// An empty instance held in memory, for reading what a first command would find without
/// creating storage.
pub(crate) fn empty_instance() -> Result<Connection> {
    let mut connection = Connection::open_in_memory()?;
    migrations::apply(&mut connection, migrations::ALL)?;
    connection.pragma_update(None, "foreign_keys", true)?;
    Ok(connection)
}

pub struct Database {
    connection: Connection,
    state_dir: fs::File,
}

impl Database {
    /// Resolve files belonging to this opened instance, independent of the process environment.
    pub(crate) fn state_file(&self, name: &str) -> Result<std::path::PathBuf> {
        Ok(fs::read_link(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            self.state_dir.as_raw_fd()
        ))?
        .join(name))
    }

    /// CLI inspection must not create an empty application database or state directory.
    pub fn open_existing(paths: &Paths) -> Result<Option<Self>> {
        Self::existing_connection(paths, OpenFlags::SQLITE_OPEN_READ_WRITE)?
            .map(|db| Self::configure(db.connection, db.state_dir, None))
            .transpose()
    }

    /// Inspect one snapshot of existing storage without initializing or upgrading it.
    pub(crate) fn inspect_existing<T>(
        paths: &Paths,
        inspect: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<Option<T>> {
        let Some(mut db) = Self::existing_connection(paths, OpenFlags::SQLITE_OPEN_READ_ONLY)?
        else {
            return Ok(None);
        };
        db.connection.busy_timeout(busy_timeout())?;
        db.connection.pragma_update(None, "trusted_schema", false)?;
        let tx = db.connection.transaction()?;
        let identity: i64 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        if identity == 0
            && tx.query_row(
                "SELECT count(*) = 0 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(None);
        }
        if identity != migrations::APPLICATION_ID {
            return Err(Error::Incompatible("file is not a ktask database".into()));
        }
        let result = inspect(&tx)?;
        tx.commit()?;
        Ok(Some(result))
    }

    fn existing_connection(paths: &Paths, flags: OpenFlags) -> Result<Option<Self>> {
        let state_dir = match Self::open_directory(&paths.state) {
            Ok(directory) => directory,
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let database_identity = match Self::database_identity(&state_dir, false) {
            Ok(file) => file,
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let connection = Self::open_connection(&state_dir, database_identity, flags)?;
        Ok(Some(Self {
            connection,
            state_dir,
        }))
    }
    /// One database per explicit instance state root; projects are rows, not directories.
    pub fn open(paths: &Paths) -> Result<Self> {
        Self::open_in(&paths.state)
    }

    /// Also used by tests with a managed, disposable state directory.
    pub fn open_in(state_root: &Path) -> Result<Self> {
        Self::open_at(state_root, None)
    }

    pub(crate) fn open_for_startup(paths: &Paths, progress: &Progress) -> Result<Self> {
        Self::open_at(&paths.state, Some(progress))
    }

    fn open_at(state_root: &Path, progress: Option<&Progress>) -> Result<Self> {
        if !state_root.is_absolute() {
            return Err(Error::Incompatible("state root must be absolute".into()));
        }
        fs::create_dir_all(state_root)?;
        let state_dir = Self::open_directory(state_root)?;
        let database_identity = Self::database_identity(&state_dir, true)?;
        let connection = Self::open_connection(
            &state_dir,
            database_identity,
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        Self::configure(connection, state_dir, progress)
    }

    fn open_directory(path: &Path) -> Result<fs::File> {
        Ok(fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
            .open(path)?)
    }

    fn database_identity(directory: &fs::File, create: bool) -> Result<(u64, u64)> {
        let path = format!(
            "/proc/{}/fd/{}/ktask.sqlite3",
            std::process::id(),
            directory.as_raw_fd()
        );
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
                // Do not open/close extra descriptors to an existing SQLite database:
                // doing so could release this process's POSIX database locks.
                match fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .custom_flags(nix::libc::O_NOFOLLOW)
                    .open(&path)
                {
                    Ok(file) => drop(file),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
                fs::symlink_metadata(&path)?
            }
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() {
            return Err(Error::Conflict("Database is not a regular file".into()));
        }
        Ok((metadata.dev(), metadata.ino()))
    }

    fn open_connection(
        directory: &fs::File,
        expected: (u64, u64),
        flags: OpenFlags,
    ) -> Result<Connection> {
        let path = format!(
            "/proc/{}/fd/{}/ktask.sqlite3",
            std::process::id(),
            directory.as_raw_fd()
        );
        let connection = Connection::open_with_flags(&path, flags)?;
        let actual = fs::metadata(
            connection
                .path()
                .ok_or_else(|| Error::Conflict("Missing database path".into()))?,
        )?;
        let current = Self::database_identity(directory, false)?;
        if (actual.dev(), actual.ino()) != expected || current != expected {
            return Err(Error::Conflict(
                "Database identity changed while opening storage".into(),
            ));
        }
        Ok(connection)
    }

    fn configure(
        mut connection: Connection,
        state_dir: fs::File,
        progress: Option<&Progress>,
    ) -> Result<Self> {
        if let Some(progress) = progress {
            progress.watch(&mut connection, busy_timeout())?;
        } else {
            connection.busy_timeout(busy_timeout())?;
        }
        // The TUI's refresh alone reuses more statements than the default cache of 16 holds.
        connection.set_prepared_statement_cache_capacity(64);
        connection.pragma_update(None, "foreign_keys", true)?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        if let Some(progress) = progress {
            progress.step("Checking database schema");
        }
        Self::lock_schema(&state_dir, progress, false)?;
        let (current, wal) = Self::schema_state(&mut connection)?;
        state_dir.unlock()?;
        if !current || !wal {
            if let Some(progress) = progress {
                progress.step(if current {
                    "Enabling database WAL"
                } else {
                    "Updating database"
                });
            }
            Self::prepare_schema(&mut connection, &state_dir, progress)?;
        }
        Self::discard_retired_investigations(&state_dir);
        Ok(Self {
            connection,
            state_dir,
        })
    }

    /// Task #459 retired agent reports and fixes; their folder is removed at every open,
    /// because an earlier build may have dropped the tables and left the files.
    fn discard_retired_investigations(state_dir: &fs::File) {
        // Resolved under the opened state directory. A symlink is unlinked, never followed.
        let path = format!("/proc/self/fd/{}/investigations", state_dir.as_raw_fd());
        if let Err(error) = fs::remove_dir_all(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            // Housekeeping never stops the open: the next open tries again.
            *OPEN_WARNING.lock().unwrap() = Some(format!(
                "Could not remove the retired investigations folder ({error}). Will retry on the next open."
            ));
        }
    }

    /// A single read snapshot answers the usual open without reserving the writer.
    fn schema_state(connection: &mut Connection) -> Result<(bool, bool)> {
        let transaction = connection.transaction()?;
        let current = migrations::current(&transaction, migrations::ALL)?;
        let mode: String = transaction.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        transaction.commit()?;
        Ok((current, mode == "wal"))
    }

    fn prepare_schema(
        connection: &mut Connection,
        state_dir: &fs::File,
        progress: Option<&Progress>,
    ) -> Result<()> {
        // Serialize upgrades and the initial switch to WAL. Recheck after a concurrent
        // opener takes its turn, since it may have completed the work.
        Self::lock_schema(state_dir, progress, true)?;
        let (current, wal) = Self::schema_state(connection)?;
        // Validate identity/version before changing the persistent journal mode.
        if !current {
            let empty: bool = connection.query_row(
                "SELECT count(*) = 0 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'",
                [],
                |r| r.get(0),
            )?;
            if empty {
                // Incremental vacuum can return deleted output pages to the filesystem.
                connection.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
            }
            migrations::apply(connection, migrations::ALL)?;
        }
        if !wal {
            if let Some(progress) = progress {
                progress.step("Enabling database WAL");
            }
            let mode: String =
                connection.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
            if mode != "wal" {
                return Err(Error::Incompatible(format!("WAL unavailable: {mode}")));
            }
        }
        state_dir.unlock()?;
        Ok(())
    }

    fn lock_schema(
        state_dir: &fs::File,
        progress: Option<&Progress>,
        exclusive: bool,
    ) -> Result<()> {
        if let Some(progress) = progress {
            let started = Instant::now();
            loop {
                let lock = if exclusive {
                    state_dir.try_lock()
                } else {
                    state_dir.try_lock_shared()
                };
                match lock {
                    Ok(()) => break,
                    Err(TryLockError::WouldBlock) if progress.wait(started, BUSY_TIMEOUT) => {}
                    Err(error) => return Err(std::io::Error::from(error).into()),
                }
            }
            progress.end_wait();
        } else if exclusive {
            state_dir.lock()?;
        } else {
            state_dir.lock_shared()?;
        }
        Ok(())
    }

    pub(crate) fn finish_startup(&mut self) -> Result<()> {
        self.connection.progress_handler(0, None::<fn() -> bool>)?;
        self.connection
            .trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)?;
        self.connection.busy_handler(None::<fn(i32) -> bool>)?;
        self.connection.busy_timeout(busy_timeout())?;
        Ok(())
    }

    /// Storage-level access, not the task command API. Callers must use transactions for
    /// cross-table changes. TUI/CLI command authorization belongs in their shared service.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }

    pub fn state_dir(&self) -> &fs::File {
        &self.state_dir
    }
}
