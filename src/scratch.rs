use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use tempfile::{Builder, TempDir};

pub(crate) const LEASE_NAME: &str = ".lease";

/// Owns disposable files for one run or test. A kernel lock distinguishes live owners
/// from crashed ones without trusting PIDs or deleting another live run's files.
pub struct Scratch {
    dir: Option<TempDir>,
    _lease: File,
    sweep: File,
}

impl Scratch {
    /// Abandoned scratch is deleted before this returns.
    pub fn new(root: &Path) -> io::Result<Self> {
        let (scratch, abandoned) = Self::claim(root, None)?;
        delete_all(&abandoned);
        Ok(scratch)
    }

    /// Like [`Self::new`] with a chosen directory name starting `run-`, for tests whose
    /// recorded screens show its path. Fails with `AlreadyExists` while another owns it.
    pub fn named(root: &Path, name: &str) -> io::Result<Self> {
        let (scratch, abandoned) = Self::claim(root, Some(name))?;
        delete_all(&abandoned);
        Ok(scratch)
    }

    /// For interactive startup: abandoned scratch, which can hold many thousands of
    /// files, is deleted in the background so the screen appears at once.
    pub fn new_in_background(root: &Path) -> io::Result<Self> {
        let (scratch, abandoned) = Self::claim(root, None)?;
        std::thread::spawn(move || delete_all(&abandoned));
        Ok(scratch)
    }

    /// Deletes every run directory whose owner is gone and reports how many. Live owners
    /// keep their kernel lease, so their files are never touched.
    pub fn reclaim(root: &Path) -> io::Result<usize> {
        match fs::metadata(root) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error),
        }
        let sweep = open_lock(&root.join(".sweep.lock"))?;
        sweep.lock()?;
        let abandoned = reclaimed_entries(root).and_then(|mut found| {
            found.extend(set_aside_abandoned(root)?);
            Ok(found)
        });
        sweep.unlock()?;
        let abandoned = abandoned?;
        Ok(delete_all(&abandoned))
    }

    fn claim(root: &Path, name: Option<&str>) -> io::Result<(Self, Vec<PathBuf>)> {
        fs::create_dir_all(root)?;
        let sweep = open_lock(&root.join(".sweep.lock"))?;
        sweep.lock()?;
        // Creation and sweeping share this lock, so an owner cannot be collected
        // in the short interval between creating its directory and locking its lease.
        // Both ordinary workers and the interactive process retry interrupted deletion.
        // Collect these under the sweep lock so a newly renamed run is included once.
        let mut abandoned = reclaimed_entries(root)?;
        abandoned.extend(set_aside_abandoned(root)?);
        let dir = match name {
            Some(name) => Builder::new().prefix(name).rand_bytes(0).tempdir_in(root),
            None => Builder::new().prefix("run-").tempdir_in(root),
        };
        let dir = match dir {
            Ok(dir) => dir,
            Err(error) => {
                sweep.unlock()?;
                delete_all(&abandoned);
                return Err(error);
            }
        };
        let lease = open_lock(&dir.path().join(LEASE_NAME))?;
        lease.lock()?;
        sweep.unlock()?;
        let scratch = Self {
            dir: Some(dir),
            _lease: lease,
            sweep,
        };
        Ok((scratch, abandoned))
    }

    pub fn path(&self) -> &Path {
        self.dir.as_ref().expect("open scratch directory").path()
    }

    /// Pass a duplicate lease into a supervised child so a killed guardian cannot
    /// reclaim staging while that child still owns an open process tree.
    pub fn child_lease(&self) -> io::Result<File> {
        self._lease.try_clone()
    }

    /// Normal exits report cleanup errors; unwinding also gets TempDir's fallback cleanup.
    pub fn close(mut self) -> io::Result<()> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> io::Result<()> {
        if self.dir.is_none() {
            return Ok(());
        }
        // Removing .lease and its directory must be atomic with respect to the
        // sweeper: otherwise it can recreate .lease during TempDir::close.
        self.sweep.lock()?;
        let dir = self.dir.take().expect("open scratch directory");
        // A stopped process may leave directories it locked, which TempDir cannot remove.
        let result = remove_tree(dir.path()).and_then(|()| match dir.close() {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        });
        let unlocked = self.sweep.unlock();
        result.and(unlocked)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            note!("scratch cleanup failed: {error}");
        }
    }
}

pub(crate) fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

const RECLAIMED: &str = ".reclaimed-";

fn reclaimed_entries(root: &Path) -> io::Result<Vec<PathBuf>> {
    Ok(entries(root, RECLAIMED)?
        .into_iter()
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return false;
            };
            let Some((owner, run)) = name
                .strip_prefix(RECLAIMED)
                .and_then(|name| name.split_once("-run-"))
            else {
                return false;
            };
            owner
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                && !run.is_empty()
                && run.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .collect())
}

fn entries(root: &Path, prefix: &str) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(prefix) && entry.file_type()?.is_dir() {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Renames each run directory whose owner is gone out of the run namespace. A rename is
/// instant, so the sweep lock is never held while thousands of files are deleted.
fn set_aside_abandoned(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut abandoned = Vec::new();
    for path in entries(root, "run-")? {
        let lease = match open_lock(&path.join(LEASE_NAME)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        match lease.try_lock() {
            Ok(()) => {
                let name = path
                    .file_name()
                    .expect("run directory name")
                    .to_string_lossy();
                let mut sequence = 0_u64;
                let aside = loop {
                    let candidate = root.join(format!(
                        "{RECLAIMED}{}-{sequence}-{name}",
                        std::process::id()
                    ));
                    match fs::symlink_metadata(&candidate) {
                        Ok(_) => sequence += 1,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => break candidate,
                        Err(error) => return Err(error),
                    }
                };
                match fs::rename(&path, &aside) {
                    Ok(()) => abandoned.push(aside),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(abandoned)
}

/// Abandoned trees can contain a mount left by a dead worker (such as GVFS).
/// Leave those trees for a later sweep, after the mount disappears. No cleanup
/// diagnostic goes to stderr, which can be the TUI's active terminal.
fn delete_all(paths: &[PathBuf]) -> usize {
    if paths.is_empty() {
        return 0;
    }
    let mounts = fs::read("/proc/self/mountinfo");
    let mut reclaimed = 0;
    for path in paths {
        let result = match &mounts {
            Ok(mounts) => remove_abandoned(path, mounts),
            Err(error) => Err(io::Error::other(format!(
                "cannot read mount table: {error}"
            ))),
        };
        match result {
            Ok(()) => reclaimed += 1,
            Err(error) => record_reclamation_error(path, &error),
        }
    }
    reclaimed
}

fn remove_abandoned(path: &Path, mounts: &[u8]) -> io::Result<()> {
    let tree = match path.canonicalize() {
        Ok(tree) => tree,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    // mountinfo escapes these four bytes in path fields. Compare components so a
    // mount under run-abc123 cannot also protect a sibling named run-abc.
    let mut escaped = Vec::new();
    for byte in tree.as_os_str().as_bytes() {
        match byte {
            b' ' => escaped.extend_from_slice(br"\040"),
            b'\t' => escaped.extend_from_slice(br"\011"),
            b'\n' => escaped.extend_from_slice(br"\012"),
            b'\\' => escaped.extend_from_slice(br"\134"),
            byte => escaped.push(*byte),
        }
    }
    let root = Path::new(std::ffi::OsStr::from_bytes(&escaped));
    if let Some(mount) = mounts
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.split(|byte| *byte == b' ').nth(4))
        .map(|field| Path::new(std::ffi::OsStr::from_bytes(field)))
        .find(|mount| mount.starts_with(root))
    {
        return Err(io::Error::other(format!(
            "waiting for the mount at {} to be released",
            mount.display()
        )));
    }
    remove_tree(path)
}

/// Keep the latest failure in a single file beside the scratch trees. Replace it
/// atomically; repeated sweeps of the same stranded directory need no new write.
fn record_reclamation_error(path: &Path, error: &io::Error) {
    let Some(root) = path.parent() else { return };
    let log = root.join("last-reclamation-error.log");
    let line = format!(
        "Scratch reclamation deferred for {}: {error}\n",
        path.display()
    );
    if fs::symlink_metadata(&log)
        .is_ok_and(|meta| meta.is_file() && meta.len() == line.len() as u64)
        && fs::read(&log).is_ok_and(|saved| saved == line.as_bytes())
    {
        return;
    }
    if let Ok(mut tmp) = tempfile::NamedTempFile::new_in(root)
        && tmp.write_all(line.as_bytes()).is_ok()
    {
        let _ = tmp.persist(&log);
    }
}

/// Removes a scratch tree even when a stopped process left directories without owner
/// permissions (a test fixture with mode 000, for example). A missing tree is success.
pub(crate) fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            unlock_directories(path)?;
            fs::remove_dir_all(path)
        }
        other => other,
    }
    .or_else(|error| match error.kind() {
        io::ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    })
}

/// Gives the owner full access to every directory below `root`, never through a link.
fn unlock_directories(root: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut directories = vec![root.to_path_buf()];
    while let Some(path) = directories.pop() {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {
                if metadata.permissions().mode() & 0o700 != 0o700 {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
                }
            }
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                directories.push(entry.path());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn locked_tree(run: &Path) -> io::Result<()> {
        let locked = run.join("fixture/a/locked");
        fs::create_dir_all(&locked)?;
        fs::write(locked.join("hidden"), b"x")?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
        fs::set_permissions(run.join("fixture"), fs::Permissions::from_mode(0o500))
    }

    #[test]
    fn close_removes_directories_a_process_left_locked() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let scratch = Scratch::new(root.path())?;
        let run = scratch.path().to_path_buf();
        locked_tree(&run)?;
        scratch.close()?;
        assert!(!run.exists());
        Ok(())
    }

    #[test]
    fn reclamation_waits_for_nested_mounts_and_resumes_after_unmount() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let tree = root.path().join("worker scratch");
        let keep = tree.join("sub/run/gvfs/keep");
        fs::create_dir_all(keep.parent().unwrap())?;
        fs::write(&keep, "mounted content")?;
        let mounts = format!(
            "55 1 0:3 / {}/worker\\040scratch/sub/run/gvfs rw - fuse.gvfsd-fuse gvfs rw\n",
            root.path().canonicalize()?.display()
        );

        let deferred = remove_abandoned(&tree, mounts.as_bytes()).unwrap_err();
        record_reclamation_error(&tree, &deferred);
        let note = fs::read_to_string(root.path().join("last-reclamation-error.log"))?;
        assert!(note.contains("sub/run/gvfs") && note.contains("waiting for the mount"));
        assert_eq!(fs::read_to_string(&keep)?, "mounted content");

        let sibling = root.path().join("worker");
        fs::create_dir(&sibling)?;
        remove_abandoned(&sibling, mounts.as_bytes())?;
        assert!(!sibling.exists());
        remove_abandoned(&tree, b"")?;
        assert!(!tree.exists());
        Ok(())
    }

    #[test]
    fn reclaim_removes_abandoned_runs_with_locked_directories() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        // Model a reaped owner on disk. A concurrent fork can inherit a locked file
        // descriptor until exec, even though this test closes its own copy.
        let run = root.path().join("run-abandoned");
        locked_tree(&run)?;
        drop(open_lock(&run.join(LEASE_NAME))?);
        // A link to a locked directory outside the run must leave it untouched.
        let outside = tempfile::tempdir()?;
        let kept = outside.path().join("kept");
        fs::create_dir(&kept)?;
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o000))?;
        std::os::unix::fs::symlink(&kept, run.join("link"))?;

        let reclaimed = Scratch::reclaim(root.path());
        let mode = fs::symlink_metadata(&kept)?.permissions().mode() & 0o777;
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o700))?;
        assert_eq!(reclaimed?, 1);
        assert_eq!(mode, 0o000);
        assert!(entries(root.path(), "run-")?.is_empty());
        assert!(entries(root.path(), RECLAIMED)?.is_empty());
        assert_eq!(Scratch::reclaim(root.path())?, 0);
        Ok(())
    }
}
