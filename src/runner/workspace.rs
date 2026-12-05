use crate::storage::{Error, Result};
use std::{
    collections::{BTreeSet, HashSet},
    fs::File,
    io::Write,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Subjects of the commits ktask makes: a reviewed and validated attempt, and unfinished work
/// committed without review so another task can build on it.
const CHECKPOINT: Subject = Subject("ktask: task #", "");
const PRESERVED: Subject = Subject("ktask: preserve unfinished task #", " for remediation");
const MAX_LISTED_CHANGES: usize = 200;
const OWNER_WORK: &str = "refs/worktree/ktask/owner-work";
const OWNER_TIPS: &str = "refs/worktree/ktask/owner-tips";
const RETURN_BRANCH: &str = "refs/worktree/ktask/return-branch";
const RETURN_HEAD: &str = "refs/worktree/ktask/return-head";

/// A commit subject: prefix, `N, attempt #M`, suffix.
struct Subject(&'static str, &'static str);
impl Subject {
    fn format(&self, task: i64, attempt: i64) -> String {
        format!("{}{task}, attempt #{attempt}{}", self.0, self.1)
    }
    fn matches(&self, subject: &str) -> bool {
        let numbers = subject
            .strip_prefix(self.0)
            .and_then(|rest| rest.strip_suffix(self.1))
            .and_then(|rest| rest.split_once(", attempt #"));
        numbers.is_some_and(|(task, attempt)| {
            [task, attempt]
                .iter()
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
    }
}

/// A checkpoint commit, by whether it holds exactly the verified tree.
#[derive(Debug, PartialEq, Eq)]
pub enum Checkpoint {
    Verified(String),
    /// Commit hooks changed and staged content. The commit and the worktree both hold it,
    /// and it needs its own checks, review and validation before delivery.
    Changed {
        head: String,
        paths: String,
    },
    /// Commit hooks committed content the worktree does not hold, so no check can prove it.
    Diverged {
        head: String,
        reason: String,
    },
}

/// What an independent review must cover: every change from `base` to the verified `tree`.
pub struct ReviewScope {
    base: String,
    tree: String,
    /// Commits of unfinished work that no review has covered yet, oldest first.
    unreviewed: Vec<String>,
    /// `git diff --name-status` from base to tree, at most MAX_LISTED_CHANGES lines.
    changes: Vec<String>,
    truncated: bool,
}
impl ReviewScope {
    /// The commit the reviewed change starts from.
    pub fn base(&self) -> &str {
        &self.base
    }
    pub fn describe(&self) -> String {
        let (base, tree) = (&self.base, &self.tree);
        let mut text = format!(
            "\nReview scope, computed by the supervisor: `git diff {base} {tree}` is the complete change to review, including new files.\n"
        );
        if !self.unreviewed.is_empty() {
            text.push_str(&format!(
                "It includes unfinished work that was committed without review so another task could build on it:\n{}\nReview that work as part of this change. It may be incomplete by design while its own task is still open: judge its quality, not its completeness.\n",
                self.unreviewed.join("\n")
            ));
        }
        if self.changes.is_empty() {
            text.push_str("Changed files: none; nothing changed since the review base.\n");
        } else {
            text.push_str(&format!("Changed files:\n{}\n", self.changes.join("\n")));
            if self.truncated {
                text.push_str("(list truncated; the diff above is complete)\n");
            }
        }
        text
    }
}

pub struct Workspace {
    pub root: PathBuf,
    pub worker_lock: PathBuf,
    _lease: super::process::Lease,
    pub(super) setup_problem: Option<&'static str>,
}
/// Held by an agent fix in the Git common directory for as long as it works: no runner
/// starts and no other ktask command changes the project folder meanwhile. It is not the
/// runner lease, so a fix never shows as a live runner.
const FIX_LOCK: &str = "ktask-fix.lock";

pub(crate) struct FixHold {
    _lease: super::process::Lease,
}

/// Refuses while an agent fix holds the repository, naming it.
fn refuse_during_fix(common: &Path) -> Result<()> {
    let path = common.join(FIX_LOCK);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if super::process::inspect(&file, |_| Ok(()))?.is_some() {
        return Ok(());
    }
    let id = std::fs::read_to_string(&path)?;
    let id = id.trim();
    Err(Error::Conflict(format!(
        "Agent fix #{id} is working in this project folder; wait for it, or end it with ktask agent stop {id}"
    )))
}
pub const GIT_IDENTITY_FIX: &str =
    "git config user.name 'Your Name' && git config user.email 'you@example.com'";
pub(super) const GIT_OPERATION_IN_PROGRESS: &str =
    "A Git operation is already in progress; finish it before starting a fresh task";

pub(super) fn require_no_git_operation(root: &Path) -> Result<()> {
    let directory = git(root, &["rev-parse", "--absolute-git-dir"])?;
    for marker in [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
    ] {
        if Path::new(&directory).join(marker).try_exists()? {
            return Err(Error::Conflict(GIT_OPERATION_IN_PROGRESS.into()));
        }
    }
    Ok(())
}

/// Resolve Git's effective project configuration, including local and included config.
/// Do not allow Git's fallback hostname identity to author supervisor commits.
pub struct GitIdentity {
    pub name: String,
    pub email: String,
}

pub fn git_identity(root: &Path) -> Result<GitIdentity> {
    let name = git(root, &["config", "--get", "user.name"]);
    let email = git(root, &["config", "--get", "user.email"]);
    match (name, email) {
        (Ok(name), Ok(email)) if !name.is_empty() && !email.is_empty() => {
            Ok(GitIdentity { name, email })
        }
        _ => Err(Error::Conflict(format!(
            "Git commit identity is not configured for this project; run {GIT_IDENTITY_FIX}"
        ))),
    }
}
pub fn is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Conflict("Cannot establish Git ancestry".into())),
    }
}
/// Uncommitted work belongs to the task whose attempt started at `base`, also when the
/// owner committed on top of that base while the task was paused or failed.
pub fn retains_work_from(root: &Path, base: Option<&str>, head: &str) -> Result<bool> {
    match base {
        Some(base) => Ok(base == head || is_ancestor(root, base, head)?),
        None => Ok(false),
    }
}
pub fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(Error::Conflict(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8(output.stdout)
        .map_err(std::io::Error::other)?
        .trim()
        .into())
}

/// Admission and stashing must see files even when the owner's Git status display hides them.
pub(crate) fn is_clean(root: &Path) -> Result<bool> {
    Ok(git(root, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty())
}

impl Workspace {
    pub fn supervisor_alive(root: &Path) -> Result<bool> {
        let Some(common) = Self::common_dir(root)? else {
            return Ok(false);
        };
        Ok(Self::live_lease(&common)?.is_some())
    }

    pub(crate) fn live_lease(common: &Path) -> Result<Option<File>> {
        let path = common.join("ktask-runner.lock");
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok(super::process::inspect(&file, |_| Ok(()))?
            .is_none()
            .then_some(file))
    }

    pub(crate) fn common_dir(root: &Path) -> Result<Option<PathBuf>> {
        let root = match root.canonicalize() {
            Ok(root) => root,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match Self::project_common_dir(&root) {
            Ok(path) => Ok(Some(path)),
            Err(Error::Conflict(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn project_common_dir(root: &Path) -> Result<PathBuf> {
        // A single lookup binds the common directory to the matching project.
        // Git must not fall back to an enclosing repository after this checkout is removed.
        let paths = git(
            root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
            ],
        )?;
        root.to_str()
            .and_then(|root| paths.strip_prefix(root))
            .and_then(|paths| paths.strip_prefix('\n'))
            .map(PathBuf::from)
            .ok_or_else(|| Error::Conflict("Project must be the Git repository root".into()))
    }

    /// Claims the project folder for fix `id`. A runner that already owns it keeps going
    /// until the fix pauses it.
    pub(crate) fn hold_for_fix(root: &Path, id: i64) -> Result<FixHold> {
        let common = Self::common_dir(root)?
            .ok_or_else(|| Error::Conflict("The project is not a Git repository".into()))?;
        let lease = super::process::lock(&common.join(FIX_LOCK))?;
        lease.set_len(0)?;
        std::io::Write::write_all(&mut &*lease, id.to_string().as_bytes())?;
        Ok(FixHold { _lease: lease })
    }

    /// A setup-only workspace can hold the remediator's custody before Git is
    /// initialized or has a baseline. It never admits a project command.
    pub(super) fn for_run(service: &crate::application::Service) -> Result<Self> {
        let root = service.project_root()?.canonicalize()?;
        let setup = service.setup_workspace()?;
        // Reap any setup-only worker that survived its supervisor before acquiring
        // the regular Git lease. The owner may have initialized Git in the meantime.
        let setup_lease = setup
            .is_dir()
            .then(|| Self::claim_leases(root.clone(), &setup))
            .transpose()?;
        if let Some(common) = Self::common_dir(&root)? {
            let mut workspace = Self::claim_leases(root, &common)?;
            refuse_during_fix(&common)?;
            if workspace.head().is_err() {
                workspace.setup_problem = Some(
                    "Git has no baseline commit. Create the initial commit in the project before running the task",
                );
            }
            Ok(workspace)
        } else {
            let mut workspace = match setup_lease {
                Some(workspace) => workspace,
                None => {
                    std::fs::create_dir_all(&setup)?;
                    Self::claim_leases(root, &setup)?
                }
            };
            workspace.setup_problem = Some(
                "The registered project is not a Git repository root. Initialize Git in the project or register the repository root",
            );
            Ok(workspace)
        }
    }

    pub fn acquire(root: &Path) -> Result<Self> {
        let workspace = Self::claim(root)?;
        if let Some(common) = Self::common_dir(&workspace.root)? {
            // Checked after taking the runner lease, which a fix reads after taking its own.
            refuse_during_fix(&common)?;
        }
        Ok(workspace)
    }

    /// The runner lease for the fix that holds `_hold`, to settle what its runner left.
    pub(crate) fn acquire_for_fix(root: &Path, _hold: &FixHold) -> Result<Self> {
        Self::claim(root)
    }

    fn claim(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let top = PathBuf::from(git(&root, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
        if root != top {
            return Err(Error::Conflict(
                "Project must be the Git repository root".into(),
            ));
        }
        let common = Self::project_common_dir(&root)?;
        let workspace = Self::claim_leases(root, &common)?;
        git(&workspace.root,&["rev-parse","--verify","HEAD"]).map_err(|_|Error::Conflict("Repository needs an initial baseline commit before execution; no files were changed".into()))?;
        Ok(workspace)
    }

    /// Take the same custody as a supervisor for settling Pause. This does not
    /// start work, so neither a missing baseline nor a waiting Fix blocks it.
    pub(super) fn claim_for_pause(root: PathBuf) -> Result<Option<Self>> {
        let Some(common) = Self::common_dir(&root)? else {
            return Ok(None);
        };
        Self::claim_leases(root, &common).map(Some)
    }

    fn claim_leases(root: PathBuf, common: &Path) -> Result<Self> {
        let lease = super::process::lock(&common.join("ktask-runner.lock"))?;
        let worker_lock = common.join("ktask-worker.lock");
        // A guardian survives its supervisor long enough to stop/reap workers. Never overlap it.
        let worker = super::process::lock(&worker_lock)?;
        if worker.metadata()?.len() != 0 {
            // A guardian died without cleaning up: stop its workers, then clear its marker.
            let mut marker = Vec::new();
            std::io::Read::read_to_end(&mut &*worker, &mut marker)?;
            super::process::stop_orphaned_workers(&marker)?;
            worker.set_len(0)?;
            worker.sync_all()?;
        }
        drop(worker);
        Ok(Self {
            root,
            worker_lock,
            _lease: lease,
            setup_problem: None,
        })
    }
    pub fn head(&self) -> Result<String> {
        git(&self.root, &["rev-parse", "HEAD"])
    }
    pub fn clean(&self) -> Result<bool> {
        is_clean(&self.root)
    }

    /// Preserve the exact original tip before repositioning the configured direct
    /// delivery branch. Only reviewed commits rooted at the remote can be published.
    pub(super) fn park_owner_tip(&self, branch: &str, head: &str) -> Result<()> {
        let reference = format!("{OWNER_TIPS}/{branch}");
        if let Ok(parked) = git(&self.root, &["rev-parse", "--verify", &reference]) {
            if !is_ancestor(&self.root, &parked, head)? {
                return Err(Error::Conflict(format!(
                    "The branch already has owner history retained at {reference}; inspect before moving its current tip {head}"
                )));
            }
            git(&self.root, &["update-ref", &reference, head, &parked])?;
        } else {
            git(&self.root, &["update-ref", &reference, head, ""])?;
        }
        note!("Retained original local history at {reference} ({head})");
        Ok(())
    }

    pub(super) fn parked_owner_tip(&self, branch: &str) -> Result<String> {
        git(
            &self.root,
            &["rev-parse", "--verify", &format!("{OWNER_TIPS}/{branch}")],
        )
    }

    /// A checkout of the explicitly configured direct branch may temporarily
    /// leave another branch. Record the owner's branch before changing HEAD.
    pub(super) fn remember_checkout(&self, branch: &str) -> Result<()> {
        if branch.is_empty() {
            if git(&self.root, &["rev-parse", "--verify", RETURN_HEAD]).is_err() {
                let head = self.head()?;
                git(&self.root, &["update-ref", RETURN_HEAD, &head, ""])?;
            }
        } else if git(&self.root, &["symbolic-ref", "--quiet", RETURN_BRANCH]).is_err() {
            git(
                &self.root,
                &[
                    "symbolic-ref",
                    RETURN_BRANCH,
                    &format!("refs/heads/{branch}"),
                ],
            )?;
        }
        Ok(())
    }

    pub(super) fn restore_owner_changes(&self) -> Result<()> {
        let pending = git(
            &self.root,
            &["for-each-ref", "--format=%(refname)", "refs/worktree/ktask"],
        )?;
        if !pending.is_empty() {
            require_no_git_operation(&self.root)?;
            self.restore_owner_history()?;
            self.restore_owner_work()?;
        }
        Ok(())
    }

    fn restore_owner_history(&self) -> Result<()> {
        if !self.clean()? {
            return Ok(());
        }
        let branch = git(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
        if let Some(branch) = branch.as_deref() {
            self.restore_owner_tip(branch)?;
        }
        if let Ok(reference) = git(&self.root, &["symbolic-ref", "--quiet", RETURN_BRANCH]) {
            let owner = reference.strip_prefix("refs/heads/").ok_or_else(|| {
                Error::Conflict("Unexpected saved checkout branch reference".into())
            })?;
            if branch.as_deref() != Some(owner) {
                git(
                    &self.root,
                    &[
                        "-c",
                        "core.hooksPath=/dev/null",
                        "switch",
                        "--no-overwrite-ignore",
                        "--",
                        owner,
                    ],
                )?;
            }
            git(&self.root, &["symbolic-ref", "--delete", RETURN_BRANCH])?;
        } else if let Ok(head) = git(&self.root, &["rev-parse", "--verify", RETURN_HEAD]) {
            git(
                &self.root,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "switch",
                    "--no-overwrite-ignore",
                    "--detach",
                    &head,
                ],
            )?;
            git(&self.root, &["update-ref", "-d", RETURN_HEAD, &head])?;
        }
        Ok(())
    }

    fn restore_owner_tip(&self, branch: &str) -> Result<()> {
        let reference = format!("{OWNER_TIPS}/{branch}");
        let Ok(owner) = git(&self.root, &["rev-parse", "--verify", &reference]) else {
            return Ok(());
        };
        let head = self.head()?;
        if !is_ancestor(&self.root, &owner, &head)? {
            let merged = if is_ancestor(&self.root, &head, &owner)? {
                owner.clone()
            } else {
                // merge-tree computes content without entering a conflicted state in
                // the checkout. The owner can recover the exact intact tip if needed.
                let tree = match git(
                    &self.root,
                    &["merge-tree", "--write-tree", "--no-messages", &head, &owner],
                ) {
                    Ok(tree) => tree,
                    Err(error) => {
                        note!(
                            "Local history remains at {reference}; unable to restore it over the new checkout ({error})"
                        );
                        return Ok(());
                    }
                };
                git(
                    &self.root,
                    &[
                        "-c",
                        "commit.gpgsign=false",
                        "commit-tree",
                        &tree,
                        "-p",
                        &head,
                        "-p",
                        &owner,
                        "-m",
                        "ktask: restore local owner history",
                    ],
                )?
            };
            git(
                &self.root,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "merge",
                    "--ff-only",
                    "--no-overwrite-ignore",
                    &merged,
                ],
            )?;
        }
        git(&self.root, &["update-ref", "-d", &reference, &owner])?;
        note!("Restored original local commits for {branch}");
        Ok(())
    }

    /// Preserve unrelated changes before a fresh task can inspect or stage any of
    /// them. The named stash is the recovery copy, including the original index.
    pub(super) fn preserve_owner_work(&self) -> Result<()> {
        self.stash_owner_work(&["--include-untracked"], None)
    }

    /// Git rebase can overwrite ignored files without reporting them as dirty.
    /// Save just the ignored files that a changed tracked path could replace.
    pub(super) fn preserve_ignored_for(&self, target: &str) -> Result<()> {
        let paths = self.ignored_collisions(target)?;
        if paths.is_empty() {
            return Ok(());
        }
        let mut pathspec = Vec::new();
        for path in paths {
            pathspec.extend_from_slice(path.as_os_str().as_bytes());
            pathspec.push(0);
        }
        self.stash_owner_work(
            &["--all", "--pathspec-from-file=-", "--pathspec-file-nul"],
            Some(&pathspec),
        )?;
        if !self.ignored_collisions(target)?.is_empty() {
            return Err(Error::Conflict(
                "Some ignored files still overlap the incoming Git tree; the checkout was left in place".into(),
            ));
        }
        Ok(())
    }

    fn ignored_collisions(&self, target: &str) -> Result<BTreeSet<PathBuf>> {
        let mut candidates = BTreeSet::new();
        for path in self.changed_paths("HEAD", target)? {
            let mut prefix = PathBuf::new();
            for component in path.components() {
                prefix.push(component);
                match self.root.join(&prefix).symlink_metadata() {
                    Ok(metadata) if !metadata.is_dir() || prefix == path => {
                        candidates.insert(prefix);
                        break;
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let candidates: Vec<_> = candidates.into_iter().collect();
        let mut ignored = BTreeSet::new();
        for batch in candidates.chunks(128) {
            let mut command = Self::git_for_index_at(
                &self.root,
                None,
                None,
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "-z",
                    "--",
                ],
            );
            command.args(batch);
            ignored.extend(Self::read_path_records(command)?);
        }
        Ok(ignored)
    }

    fn stash_owner_work(&self, selection: &[&str], paths: Option<&[u8]>) -> Result<()> {
        let old = git(&self.root, &["rev-parse", "--verify", "refs/stash"]).ok();
        let label = format!(
            "ktask: owner work before execution ({})",
            crate::application::now_ms()
        );
        let mut command = Self::git_for_index_at(&self.root, None, None, &[]);
        // Git's unfiltered stash uses its own magic pathspec for cleanup. Literal
        // interpretation is needed only when supplying exact selected filenames.
        if paths.is_some() {
            command.arg("--literal-pathspecs");
        }
        command
            .args(["stash", "push", "--message", &label])
            .args(selection);
        Self::git_output(command, paths, "stash unrelated work")?;
        let oid = git(&self.root, &["rev-parse", "--verify", "refs/stash"])?;
        let subject = git(&self.root, &["log", "-1", "--format=%s", &oid])?;
        if old.as_deref() == Some(&oid) || !subject.ends_with(&format!(": {label}")) {
            return Err(Error::Conflict(
                "Git did not record the expected owner stash".into(),
            ));
        }
        git(
            &self.root,
            &["update-ref", &format!("{OWNER_WORK}/{oid}"), &oid],
        )?;
        note!("Preserved unrelated changes as Git stash {label} ({oid})");
        if !self.clean()? {
            return Err(Error::Conflict(format!(
                "Some unrelated changes could not be stashed; inspect the checkout and owner stash {oid}"
            )));
        }
        Ok(())
    }

    /// The backup remains in the stash list. Never attempt an automatic apply
    /// over task edits or across a path that the task changed.
    fn restore_owner_work(&self) -> Result<()> {
        if !self.clean()? {
            return Ok(());
        }
        let refs = git(
            &self.root,
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                OWNER_WORK,
            ],
        )?;
        for line in refs.lines() {
            let Some((oid, reference)) = line.split_once(' ') else {
                continue;
            };
            let base = format!("{oid}^1");
            let index = format!("{oid}^2");
            let untracked = format!("{oid}^3");
            let mut owner = self.changed_paths(&base, oid)?;
            owner.extend(self.changed_paths(&base, &index)?);
            let untracked =
                self.path_records(&["ls-tree", "-r", "-z", "--name-only", &untracked])?;
            if untracked
                .iter()
                .any(|path| self.root.join(path).symlink_metadata().is_ok())
            {
                note!(
                    "Owner untracked files overlap files in the checkout; retained safely in Git stash {oid}"
                );
                continue;
            }
            owner.extend(untracked);
            let advanced = self.changed_paths(&base, "HEAD")?;
            if owner.iter().any(|path| {
                advanced
                    .iter()
                    .any(|other| path.starts_with(other) || other.starts_with(path))
            }) {
                note!("Owner changes overlap with new commits; retained safely in Git stash {oid}");
                continue;
            }
            // If Git is interrupted after applying, the stash remains recoverable.
            git(&self.root, &["stash", "apply", "--index", oid])?;
            git(&self.root, &["update-ref", "-d", reference, oid])?;
            note!(
                "Restored owner changes and index from Git stash {oid}; backup retained in git stash list"
            );
            if !self.clean()? {
                break;
            }
        }
        Ok(())
    }

    fn changed_paths(&self, before: &str, after: &str) -> Result<Vec<PathBuf>> {
        self.path_records(&[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            before,
            after,
            "--",
        ])
    }

    fn path_records(&self, args: &[&str]) -> Result<Vec<PathBuf>> {
        Self::read_path_records(Self::git_for_index_at(&self.root, None, None, args))
    }

    fn read_path_records(command: Command) -> Result<Vec<PathBuf>> {
        let raw = Self::git_output(command, None, "inspect paths for owner work restoration")?;
        Ok(raw
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| PathBuf::from(std::ffi::OsString::from_vec(path.to_vec())))
            .collect())
    }

    /// Hash the exact tracked/untracked content a checkpoint would include, without
    /// changing the user's index. Git's tree identity includes paths, modes and bytes.
    pub fn fingerprint(&self, scratch_root: &Path) -> Result<String> {
        Self::fingerprint_at(&self.root, scratch_root)
    }
    /// The guardian holds the worker lease while archiving, so it must fingerprint
    /// without trying to acquire the supervisor's separate runner lease.
    pub(crate) fn fingerprint_at(root: &Path, scratch_root: &Path) -> Result<String> {
        let scratch = crate::scratch::Scratch::new(scratch_root)?;
        let index = git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?;
        let index = Path::new(&index);
        if index.exists() {
            std::fs::copy(index, scratch.path().join("index"))?;
        }
        let tree = Self::stage_tree_at(
            root,
            Some(&scratch.path().join("index")),
            Some(scratch.path()),
        )?;
        scratch.close()?;
        Ok(tree)
    }
    fn git_for_index_at(
        root: &Path,
        index: Option<&Path>,
        scratch: Option<&Path>,
        args: &[&str],
    ) -> Command {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args);
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        if let Some(scratch) = scratch {
            command.env("TMPDIR", scratch);
        }
        command
    }
    fn git_output(mut command: Command, input: Option<&[u8]>, action: &str) -> Result<Vec<u8>> {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn()?;
        let written = input.map_or(Ok(()), |input| child.stdin.take().unwrap().write_all(input));
        let output = child.wait_with_output()?;
        written?;
        if !output.status.success() {
            return Err(Error::Conflict(format!(
                "Cannot {action}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(output.stdout)
    }
    /// Stage current bytes using Git's ordinary clean-filter behavior. Git can
    /// trust stale index stat data after a rapid same-size edit; raw blob hashes
    /// identify only those entries that need their content staged explicitly.
    fn stage_tree(&self, index: Option<&Path>, scratch: Option<&Path>) -> Result<String> {
        Self::stage_tree_at(&self.root, index, scratch)
    }
    fn stage_tree_at(root: &Path, index: Option<&Path>, scratch: Option<&Path>) -> Result<String> {
        Self::git_output(
            Self::git_for_index_at(root, index, scratch, &["add", "--all"]),
            None,
            "stage worktree",
        )?;
        let listing = Self::git_output(
            Self::git_for_index_at(
                root,
                index,
                scratch,
                &["ls-files", "--stage", "-z", "--sparse"],
            ),
            None,
            "list staged files",
        )?;
        let flags = Self::git_output(
            Self::git_for_index_at(root, index, scratch, &["ls-files", "-t", "-z", "--sparse"]),
            None,
            "read staged file flags",
        )?;
        let excluded: HashSet<&[u8]> = flags
            .split(|byte| *byte == 0)
            .filter_map(|record| record.strip_prefix(b"S "))
            .collect();
        for record in listing
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
        {
            let tab = record
                .iter()
                .position(|byte| *byte == b'\t')
                .ok_or_else(|| Error::Conflict("Invalid staged file record".into()))?;
            let header = std::str::from_utf8(&record[..tab]).map_err(std::io::Error::other)?;
            let mut fields = header.split_whitespace();
            let (Some(mode), Some(staged_oid), Some("0")) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if mode == "160000" || mode == "040000" {
                continue;
            }
            let path = PathBuf::from(std::ffi::OsString::from_vec(record[tab + 1..].to_vec()));
            let file = root.join(&path);
            let metadata = match std::fs::symlink_metadata(&file) {
                Ok(metadata) => metadata,
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && excluded.contains(path.as_os_str().as_bytes()) =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let link = metadata.file_type().is_symlink();
            let link_target = if link {
                Some(std::fs::read_link(&file)?)
            } else {
                None
            };
            let raw = if let Some(target) = &link_target {
                Self::git_output(
                    Self::git_for_index_at(
                        root,
                        index,
                        scratch,
                        &["hash-object", "--no-filters", "--stdin"],
                    ),
                    Some(target.as_os_str().as_bytes()),
                    "hash symlink",
                )?
            } else {
                let mut command = Self::git_for_index_at(
                    root,
                    index,
                    scratch,
                    &["hash-object", "--no-filters", "--"],
                );
                command.arg(&path);
                Self::git_output(command, None, "hash worktree file")?
            };
            if raw.strip_suffix(b"\n").unwrap_or(&raw) == staged_oid.as_bytes() {
                continue;
            }
            let converted = if let Some(target) = &link_target {
                Self::git_output(
                    Self::git_for_index_at(
                        root,
                        index,
                        scratch,
                        &["hash-object", "-w", "--no-filters", "--stdin"],
                    ),
                    Some(target.as_os_str().as_bytes()),
                    "stage symlink target",
                )?
            } else {
                let mut command =
                    Self::git_for_index_at(root, index, scratch, &["hash-object", "-w", "--path"]);
                command.arg(&path).arg("--").arg(&path);
                Self::git_output(command, None, "stage changed file")?
            };
            let converted =
                std::str::from_utf8(converted.strip_suffix(b"\n").unwrap_or(&converted))
                    .map_err(std::io::Error::other)?;
            if converted != staged_oid {
                let mut entry = format!("{mode} {converted}\t").into_bytes();
                entry.extend_from_slice(path.as_os_str().as_bytes());
                entry.push(0);
                Self::git_output(
                    Self::git_for_index_at(
                        root,
                        index,
                        scratch,
                        &["update-index", "-z", "--index-info"],
                    ),
                    Some(&entry),
                    "update changed file",
                )?;
            }
        }
        let tree = Self::git_output(
            Self::git_for_index_at(root, index, scratch, &["write-tree"]),
            None,
            "write staged tree",
        )?;
        Ok(String::from_utf8(tree)
            .map_err(std::io::Error::other)?
            .trim()
            .to_owned())
    }
    /// The paths two trees differ in, on one line for logs: `A new.txt, M changed.txt`.
    pub fn tree_difference(&self, expected: &str, observed: &str) -> Result<String> {
        let paths = git(
            &self.root,
            &["diff", "--name-status", "--no-renames", expected, observed],
        )?;
        if paths.is_empty() {
            Ok("none (tree identities differ without a path diff)".into())
        } else {
            Ok(paths.replace('\t', " ").replace('\n', ", "))
        }
    }
    /// The review of an attempt that started at `attempt_base` covers its own work and any
    /// unfinished work committed without review since the last checkpoint, which every
    /// successful review covers in full.
    pub fn review_scope(&self, attempt_base: &str, tree: &str) -> Result<ReviewScope> {
        let history = git(
            &self.root,
            &[
                "log",
                "--first-parent",
                "--fixed-strings",
                "--grep=ktask: ",
                "--format=%H %P%x09%s",
                attempt_base,
            ],
        )?;
        let mut base = attempt_base.to_owned();
        let mut unreviewed = Vec::new();
        for line in history.lines() {
            let (ids, subject) = line.split_once('\t').unwrap_or((line, ""));
            if CHECKPOINT.matches(subject) {
                break;
            }
            let mut ids = ids.split(' ');
            if let (Some(commit), Some(parent)) = (ids.next(), ids.next())
                && PRESERVED.matches(subject)
            {
                base = parent.to_owned();
                unreviewed.insert(0, format!("{commit} {subject}"));
            }
        }
        let mut changes: Vec<String> = git(&self.root, &["diff", "--name-status", &base, tree])?
            .lines()
            .map(String::from)
            .collect();
        let truncated = changes.len() > MAX_LISTED_CHANGES;
        changes.truncate(MAX_LISTED_CHANGES);
        Ok(ReviewScope {
            base,
            tree: tree.to_owned(),
            unreviewed,
            changes,
            truncated,
        })
    }
    /// Commits the verified tree as the attempt's checkpoint, amending the attempt's own
    /// checkpoint when allowed, and reports what the resulting commit holds.
    pub fn checkpoint(
        &self,
        task: i64,
        attempt: i64,
        expected_head: &str,
        verified_tree: &str,
        allow_amend: bool,
    ) -> Result<Checkpoint> {
        if self.head()? != expected_head {
            return Err(Error::Conflict(format!(
                "HEAD changed after checkpoint intent: expected HEAD {expected_head}; current HEAD {}. Work retained; run `ktask restart {task}` to recover",
                self.head()?
            )));
        }
        if allow_amend
            && git(&self.root, &["log", "-1", "--format=%s"])? == CHECKPOINT.format(task, attempt)
        {
            let staged = self.stage_tree(None, None)?;
            if staged != verified_tree {
                return Err(Error::Conflict(
                    "Worktree changed after validation; verification must run again".into(),
                ));
            }
            if staged != git(&self.root, &["rev-parse", "HEAD^{tree}"])? {
                self.git_commit(&["commit", "--amend", "--no-edit", "--reset-author"])?;
            }
        } else {
            self.commit(
                expected_head,
                &CHECKPOINT.format(task, attempt),
                Some(verified_tree),
            )?;
        }
        self.committed(verified_tree)
    }
    /// Commit hooks may change and stage content, so the checkpoint's own tree is compared
    /// with the verified one. Changed content can be verified only when the worktree holds
    /// exactly what was committed; otherwise checks would prove other content.
    fn committed(&self, verified_tree: &str) -> Result<Checkpoint> {
        let head = self.head()?;
        let tree = git(&self.root, &["rev-parse", "HEAD^{tree}"])?;
        if tree == verified_tree {
            return Ok(Checkpoint::Verified(head));
        }
        let paths = self.tree_difference(verified_tree, &tree)?;
        if self.stage_tree(None, None)? != tree {
            let reason = format!(
                "Commit hooks committed {head} with tree {tree}, which differs from both the verified tree {verified_tree} and the worktree; differing paths: {paths}. The commit is kept and nothing was published; make the hooks leave the worktree holding what they commit, then Resume"
            );
            return Ok(Checkpoint::Diverged { head, reason });
        }
        Ok(Checkpoint::Changed { head, paths })
    }
    pub fn preserve(&self, task: i64, attempt: i64, base: &str) -> Result<String> {
        self.commit(base, &PRESERVED.format(task, attempt), None)
    }
    fn commit(&self, base: &str, message: &str, verified_tree: Option<&str>) -> Result<String> {
        if self.head()? != base {
            return Err(Error::Conflict(
                "Agent changed HEAD; preserve work and inspect before continuing".into(),
            ));
        }
        let staged = self.stage_tree(None, None)?;
        if let Some(expected) = verified_tree
            && staged != expected
        {
            return Err(Error::Conflict(
                "Worktree changed after validation; work retained, verification must run again"
                    .into(),
            ));
        }
        if staged != git(&self.root, &["rev-parse", "HEAD^{tree}"])? {
            self.git_commit(&["commit", "-m", message])?;
        }
        self.head()
    }
    fn git_commit(&self, args: &[&str]) -> Result<()> {
        let identity = git_identity(&self.root)?;
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_AUTHOR_NAME", &identity.name)
            .env("GIT_AUTHOR_EMAIL", &identity.email)
            .env("GIT_COMMITTER_NAME", &identity.name)
            .env("GIT_COMMITTER_EMAIL", &identity.email)
            .output()?;
        if !output.status.success() {
            return Err(Error::Conflict(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod fingerprint_tests {
    use super::*;

    /// The head of a checkpoint that must hold exactly the verified tree.
    fn verified(checkpoint: Checkpoint) -> String {
        match checkpoint {
            Checkpoint::Verified(head) => head,
            other => panic!("checkpoint does not hold the verified tree: {other:?}"),
        }
    }

    fn fingerprint(workspace: &Workspace) -> Result<String> {
        let scratch_root = tempfile::tempdir()?;
        workspace.fingerprint(scratch_root.path())
    }

    fn run(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn staging_same_bytes_keeps_reset_identity_and_new_edit_changes_it() -> Result<()> {
        let project = tempfile::Builder::new()
            .prefix("ktask-reset-test-")
            .tempdir()?;
        let root = project.path();
        run(root, &["init", "-q"]);
        std::fs::write(root.join("tracked.txt"), "baseline\n")?;
        run(root, &["add", "tracked.txt"]);
        run(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "baseline",
            ],
        );
        run(root, &["config", "user.name", "Test"]);
        run(root, &["config", "user.email", "test@example.com"]);
        let workspace = Workspace::acquire(root)?;
        std::fs::write(root.join("tracked.txt"), "reset bytes\n")?;
        std::fs::write(root.join("new.txt"), "new bytes\n")?;
        let saved = fingerprint(&workspace)?;
        let index_before = std::fs::read(root.join(".git/index"))?;
        run(root, &["add", "tracked.txt", "new.txt"]);
        let staged_index = std::fs::read(root.join(".git/index"))?;
        assert_ne!(index_before, staged_index);
        assert_eq!(fingerprint(&workspace)?, saved);
        assert_eq!(std::fs::read(root.join(".git/index"))?, staged_index);
        std::fs::write(root.join("new.txt"), "newer bytes\n")?;
        assert_ne!(fingerprint(&workspace)?, saved);
        Ok(())
    }

    #[test]
    fn same_size_edit_with_preserved_mtime_changes_fingerprint_without_changing_real_index()
    -> Result<()> {
        let project = tempfile::Builder::new()
            .prefix("ktask-fingerprint-test-")
            .tempdir()?;
        let root = project.path();
        run(root, &["init", "-q"]);
        run(root, &["config", "core.trustctime", "false"]);
        let file = root.join("result.txt");
        std::fs::write(&file, "verified 1\n")?;
        let original_mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800);
        std::fs::File::options()
            .write(true)
            .open(&file)?
            .set_times(std::fs::FileTimes::new().set_modified(original_mtime))?;
        run(root, &["add", "result.txt"]);
        run(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "baseline",
            ],
        );
        let baseline = git(root, &["rev-parse", "HEAD^{tree}"])?;
        let head = git(root, &["rev-parse", "HEAD"])?;
        run(root, &["config", "user.name", "Test"]);
        run(root, &["config", "user.email", "test@example.com"]);
        let real_index = std::fs::read(root.join(".git/index"))?;
        std::fs::write(&file, "verified 2\n")?;
        std::fs::File::options()
            .write(true)
            .open(&file)?
            .set_times(std::fs::FileTimes::new().set_modified(original_mtime))?;
        let workspace = Workspace::acquire(root)?;
        let first = fingerprint(&workspace)?;
        assert_ne!(first, baseline, "same-size edit must be hashed");
        assert_eq!(fingerprint(&workspace)?, first);
        assert_eq!(std::fs::read(root.join(".git/index"))?, real_index);
        let committed = verified(workspace.checkpoint(1, 1, &head, &first, false)?);
        assert_eq!(workspace.head()?, committed);
        assert_eq!(git(root, &["rev-parse", "HEAD^{tree}"])?, first);
        assert_eq!(git(root, &["show", "HEAD:result.txt"])?, "verified 2");
        Ok(())
    }

    #[test]
    fn attributes_change_keeps_ordinary_crlf_blobs_through_checkpoint_and_amendment() -> Result<()>
    {
        let project = tempfile::Builder::new()
            .prefix("ktask-attributes-test-")
            .tempdir()?;
        let repo = project.path().join("repo");
        std::fs::create_dir(&repo)?;
        let root = repo.as_path();
        run(root, &["init", "-q"]);
        run(root, &["config", "user.name", "Test"]);
        run(root, &["config", "user.email", "test@example.com"]);
        run(root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("source.txt"), b"original\r\n")?;
        run(root, &["add", "source.txt"]);
        run(root, &["commit", "-qm", "baseline"]);
        let workspace = Workspace::acquire(root)?;
        let base = workspace.head()?;

        std::fs::write(root.join(".gitattributes"), "*.txt text=auto\n")?;
        let index_before = std::fs::read(root.join(".git/index"))?;
        let tree = workspace.fingerprint(project.path())?;
        assert_eq!(std::fs::read(root.join(".git/index"))?, index_before);
        let committed = verified(workspace.checkpoint(1, 1, &base, &tree, false)?);
        assert_eq!(git(root, &["rev-parse", "HEAD^{tree}"])?, tree);
        let committed_blob = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["show", "HEAD:source.txt"])
            .output()?;
        assert!(committed_blob.status.success());
        assert_eq!(committed_blob.stdout, b"original\r\n");
        assert_eq!(std::fs::read(root.join("source.txt"))?, b"original\r\n");

        std::fs::write(
            root.join(".gitattributes"),
            "*.txt text=auto\n# unchanged source\n",
        )?;
        let index_before = std::fs::read(root.join(".git/index"))?;
        let amended_tree = workspace.fingerprint(project.path())?;
        assert_eq!(std::fs::read(root.join(".git/index"))?, index_before);
        let amended = verified(workspace.checkpoint(1, 1, &committed, &amended_tree, true)?);
        assert_ne!(amended, committed);
        assert_eq!(git(root, &["rev-parse", "HEAD^{tree}"])?, amended_tree);
        let amended_blob = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["show", "HEAD:source.txt"])
            .output()?;
        assert!(amended_blob.status.success());
        assert_eq!(amended_blob.stdout, b"original\r\n");

        assert_eq!(
            verified(workspace.checkpoint(1, 1, &amended, &amended_tree, true)?),
            amended
        );
        assert_eq!(
            verified(workspace.checkpoint(2, 1, &amended, &amended_tree, false)?),
            amended
        );
        std::fs::write(root.join("source.txt"), b"changed!\r\n")?;
        assert!(
            workspace
                .checkpoint(1, 1, &amended, &amended_tree, true)
                .unwrap_err()
                .to_string()
                .contains("Worktree changed after validation")
        );
        Ok(())
    }

    fn sparse_project(sparse_index: bool) -> Result<(tempfile::TempDir, PathBuf)> {
        let project = tempfile::Builder::new()
            .prefix("ktask-sparse-test-")
            .tempdir()?;
        let repo = project.path().join("repo");
        std::fs::create_dir(&repo)?;
        run(&repo, &["init", "-q"]);
        run(&repo, &["config", "user.name", "Test"]);
        run(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::create_dir(repo.join("kept"))?;
        std::fs::create_dir(repo.join("excluded"))?;
        std::fs::write(repo.join("kept/visible.txt"), "first\n")?;
        std::fs::write(repo.join("excluded/hidden.txt"), "preserved\n")?;
        std::fs::write(repo.join("excluded/line\nbreak.txt"), "also preserved\n")?;
        run(&repo, &["add", "--all"]);
        run(&repo, &["commit", "-qm", "baseline"]);
        run(
            &repo,
            &[
                "sparse-checkout",
                "set",
                "--cone",
                if sparse_index {
                    "--sparse-index"
                } else {
                    "--no-sparse-index"
                },
                "kept",
            ],
        );
        let entries = git(&repo, &["ls-files", "--stage", "--sparse"])?;
        assert!(
            entries.contains(if sparse_index {
                "excluded/"
            } else {
                "excluded/hidden.txt"
            }),
            "{entries}"
        );
        Ok((project, repo))
    }

    fn assert_excluded_blobs(root: &Path) -> Result<()> {
        assert_eq!(
            git(root, &["show", "HEAD:excluded/hidden.txt"])?,
            "preserved"
        );
        assert_eq!(
            git(root, &["show", "HEAD:excluded/line\nbreak.txt"])?,
            "also preserved"
        );
        assert!(!root.join("excluded/hidden.txt").exists());
        assert!(!root.join("excluded/line\nbreak.txt").exists());
        Ok(())
    }

    #[test]
    fn sparse_checkout_preserves_absent_blobs_with_ordinary_and_sparse_indexes() -> Result<()> {
        for sparse_index in [false, true] {
            let (project, repo) = sparse_project(sparse_index)?;
            let root = repo.as_path();
            assert_excluded_blobs(root)?;
            let workspace = Workspace::acquire(root)?;
            let base = workspace.head()?;
            let baseline = git(root, &["rev-parse", "HEAD^{tree}"])?;
            let real_index = std::fs::read(root.join(".git/index"))?;
            assert_eq!(workspace.fingerprint(project.path())?, baseline);
            assert_eq!(workspace.fingerprint(project.path())?, baseline);
            assert_eq!(std::fs::read(root.join(".git/index"))?, real_index);
            assert_excluded_blobs(root)?;

            std::fs::write(root.join("kept/visible.txt"), "second\n")?;
            let tree = workspace.fingerprint(project.path())?;
            assert_ne!(tree, baseline);
            assert_eq!(workspace.fingerprint(project.path())?, tree);
            assert_eq!(std::fs::read(root.join(".git/index"))?, real_index);
            let committed = verified(workspace.checkpoint(1, 1, &base, &tree, false)?);
            assert_eq!(git(root, &["rev-parse", "HEAD^{tree}"])?, tree);
            assert_excluded_blobs(root)?;

            std::fs::write(root.join("kept/visible.txt"), "third\n")?;
            let amended_tree = workspace.fingerprint(project.path())?;
            assert_ne!(amended_tree, tree);
            let amended = verified(workspace.checkpoint(1, 1, &committed, &amended_tree, true)?);
            assert_ne!(amended, committed);
            assert_eq!(git(root, &["rev-parse", "HEAD^{tree}"])?, amended_tree);
            assert_excluded_blobs(root)?;
        }
        Ok(())
    }

    #[test]
    fn checkpoint_and_amend_respect_commit_hooks() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let project = tempfile::tempdir()?;
        let root = project.path();
        run(root, &["init", "-q"]);
        run(root, &["config", "user.name", "Illya Yalovyy"]);
        run(root, &["config", "user.email", "yalovoy@gmail.com"]);
        std::fs::write(root.join("tracked.txt"), "baseline\n")?;
        run(root, &["add", "tracked.txt"]);
        run(root, &["commit", "-qm", "Create baseline"]);
        let hooks = root.join(".git/test-hooks");
        std::fs::create_dir(&hooks)?;
        run(root, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        let hook = hooks.join("commit-msg");
        std::fs::write(&hook, "#!/bin/sh\necho hook-rejected >&2\nexit 1\n")?;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
        let workspace = Workspace::acquire(root)?;
        let base = workspace.head()?;
        std::fs::write(root.join("tracked.txt"), "first\n")?;
        let tree = fingerprint(&workspace)?;
        let error = workspace.checkpoint(1, 1, &base, &tree, false).unwrap_err();
        assert!(error.to_string().contains("hook-rejected"));
        assert_eq!(workspace.head()?, base);
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n")?;
        let committed = verified(workspace.checkpoint(1, 1, &base, &tree, false)?);
        std::fs::write(&hook, "#!/bin/sh\necho hook-rejected >&2\nexit 1\n")?;
        std::fs::write(root.join("tracked.txt"), "second\n")?;
        let tree = fingerprint(&workspace)?;
        let error = workspace
            .checkpoint(1, 1, &committed, &tree, true)
            .unwrap_err();
        assert!(error.to_string().contains("hook-rejected"));
        assert_eq!(workspace.head()?, committed);
        Ok(())
    }

    #[test]
    fn checkpoint_reports_content_that_commit_hooks_change_for_new_and_amended_commits()
    -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let project = tempfile::Builder::new()
            .prefix("ktask-hook-change-test-")
            .tempdir()?;
        let root = project.path();
        run(root, &["init", "-q"]);
        run(root, &["config", "user.name", "Test"]);
        run(root, &["config", "user.email", "test@example.com"]);
        std::fs::write(root.join("tracked.txt"), "baseline\n")?;
        run(root, &["add", "tracked.txt"]);
        run(root, &["commit", "-qm", "baseline"]);
        let hooks = root.join(".git/test-hooks");
        std::fs::create_dir(&hooks)?;
        run(root, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        let hook = |body: &str| -> Result<()> {
            let path = hooks.join("pre-commit");
            std::fs::write(&path, format!("#!/bin/sh\nset -e\n{body}\n"))?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            Ok(())
        };
        let head_tree = || git(root, &["rev-parse", "HEAD^{tree}"]);
        let workspace = Workspace::acquire(root)?;
        let base = workspace.head()?;
        hook("printf 'hooked\\n' >> hooked.txt\ngit add hooked.txt")?;

        // A new checkpoint: the hook's staged change is reported, kept and matches the worktree.
        std::fs::write(root.join("tracked.txt"), "first\n")?;
        let tree = fingerprint(&workspace)?;
        let Checkpoint::Changed { head, paths } =
            workspace.checkpoint(1, 1, &base, &tree, false)?
        else {
            panic!("a mutating hook must not yield a verified checkpoint");
        };
        assert_eq!(paths, "A hooked.txt");
        assert_eq!(head, workspace.head()?);
        assert_ne!(head_tree()?, tree);
        assert_eq!(fingerprint(&workspace)?, head_tree()?);
        assert!(workspace.clean()?);
        // Verifying the hook's output needs no new commit, so the hook does not run again.
        let reverified = fingerprint(&workspace)?;
        assert_eq!(
            verified(workspace.checkpoint(1, 1, &head, &reverified, true)?),
            head
        );
        assert_eq!(
            std::fs::read_to_string(root.join("hooked.txt"))?,
            "hooked\n"
        );

        // An amendment: the hook changes content again and the amended commit is reported.
        std::fs::write(root.join("tracked.txt"), "second\n")?;
        let tree = fingerprint(&workspace)?;
        let Checkpoint::Changed {
            head: amended,
            paths,
        } = workspace.checkpoint(1, 1, &head, &tree, true)?
        else {
            panic!("a mutating hook must not yield a verified amendment");
        };
        assert_eq!(paths, "M hooked.txt");
        assert_ne!(amended, head);
        assert_eq!(git(root, &["rev-parse", "HEAD^"])?, base);
        assert_eq!(fingerprint(&workspace)?, head_tree()?);

        // A hook that runs without changing content leaves the checkpoint verified.
        hook("touch .git/unchanged-hook-ran")?;
        std::fs::write(root.join("tracked.txt"), "third\n")?;
        let tree = fingerprint(&workspace)?;
        let unchanged = verified(workspace.checkpoint(1, 1, &amended, &tree, true)?);
        assert_ne!(unchanged, amended);
        assert_eq!(head_tree()?, tree);
        assert!(root.join(".git/unchanged-hook-ran").exists());

        // A hook that commits content the worktree lacks cannot be verified by any check.
        hook("printf 'staged only\\n' > diverged.txt\ngit add diverged.txt\nrm diverged.txt")?;
        std::fs::write(root.join("tracked.txt"), "fourth\n")?;
        let tree = fingerprint(&workspace)?;
        let Checkpoint::Diverged { head, reason } =
            workspace.checkpoint(1, 1, &unchanged, &tree, true)?
        else {
            panic!("content absent from the worktree must block the checkpoint");
        };
        assert_eq!(head, workspace.head()?);
        assert!(reason.contains("A diverged.txt"), "{reason}");
        assert_eq!(git(root, &["show", "HEAD:diverged.txt"])?, "staged only");
        assert!(!root.join("diverged.txt").exists());
        Ok(())
    }

    #[test]
    fn amended_checkpoint_uses_current_project_author_and_committer() -> Result<()> {
        let private = tempfile::Builder::new()
            .prefix("ktask-identity-test-")
            .tempdir()?;
        let root = private.path().join("project");
        std::fs::create_dir(&root)?;
        run(&root, &["init", "-q"]);
        run(&root, &["config", "user.name", "First Author"]);
        run(&root, &["config", "user.email", "first@example.com"]);
        std::fs::write(root.join("tracked.txt"), "baseline\n")?;
        run(&root, &["add", "tracked.txt"]);
        run(&root, &["commit", "-qm", "baseline"]);
        let workspace = Workspace::acquire(&root)?;
        let base = workspace.head()?;
        std::fs::write(root.join("tracked.txt"), "first version\n")?;
        let tree = workspace.fingerprint(private.path())?;
        let first = verified(workspace.checkpoint(1, 1, &base, &tree, false)?);
        assert_eq!(
            git(&root, &["log", "-1", "--format=%an <%ae>|%cn <%ce>"])?,
            "First Author <first@example.com>|First Author <first@example.com>"
        );
        run(&root, &["config", "user.name", "Current Author"]);
        run(&root, &["config", "user.email", "current@example.com"]);
        std::fs::write(root.join("tracked.txt"), "verified amendment\n")?;
        let tree = workspace.fingerprint(private.path())?;
        let amended = verified(workspace.checkpoint(1, 1, &first, &tree, true)?);
        assert_ne!(amended, first);
        assert_eq!(
            git(&root, &["log", "-1", "--format=%an <%ae>|%cn <%ce>"])?,
            "Current Author <current@example.com>|Current Author <current@example.com>"
        );
        Ok(())
    }
}
