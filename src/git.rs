//! Git in the project's folder. A task is one branch, delivered as one commit.
use crate::{
    files::{Delivery, Home, Project},
    process::capture,
    shutdown,
};
use anyhow::{Context, Result, bail};
use std::{
    fs::File,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub struct Repo {
    home: Home,
    work: PathBuf,
    base: String,
    deliver: Delivery,
}

pub enum Delivered {
    Commit(String),
    /// The base branch got new commits; integrate and check again.
    Moved,
    /// The files of the commit have not been checked. Nothing is published.
    Unchecked,
}

impl Repo {
    /// The project's folder. ktask-mk4 works there itself, one task at a time, on a branch per task.
    pub fn open(project: &Project) -> Result<Self> {
        let repo = Self::offline(project)?;
        if repo.deliver == Delivery::Push && repo.git(&["remote", "get-url", "origin"]).is_err() {
            bail!(
                "{} has no remote named origin, so nothing can be pushed. Use deliver: local.",
                repo.work.display()
            );
        }
        repo.fetch()?;
        Ok(repo)
    }

    /// The same for what is in the folder already: it asks nothing of origin.
    pub fn offline(project: &Project) -> Result<Self> {
        let repo = Self {
            home: project.home.clone(),
            work: project.work(),
            base: project.settings.base.clone(),
            deliver: project.settings.deliver,
        };
        repo.git(&["rev-parse", "--git-dir"])
            .with_context(|| format!("{} is not a Git repository", repo.work.display()))?;
        // Unfinished work that came with an imported project.
        let bundle = project.dir.join(crate::transfer::BUNDLE);
        if bundle.exists() {
            let file = bundle.to_string_lossy();
            repo.git(&[
                "fetch",
                "--quiet",
                &file,
                "refs/heads/ktask-mk4/*:refs/heads/ktask-mk4/*",
            ])?;
            std::fs::remove_file(&bundle)?;
        }
        Ok(repo)
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        capture(&self.work, "git", args)
    }

    /// Where accepted work is: on origin, or with local delivery on the folder's own branch.
    fn base_ref(&self) -> String {
        match self.deliver {
            Delivery::Push => format!("origin/{}", self.base),
            Delivery::Local => self.base.clone(),
        }
    }

    fn fetch(&self) -> Result<()> {
        if self.deliver == Delivery::Push {
            self.download()?;
        }
        self.git(&["rev-parse", "--verify", "--quiet", &self.base_ref()])
            .with_context(|| format!("There is no branch {}", self.base_ref()))?;
        Ok(())
    }

    /// Waits for a server, so unlike other Git commands it ends with a shutdown.
    fn download(&self) -> Result<()> {
        // A helper may keep stderr open after Git exits. Capture to a regular file so
        // neither a successful fetch nor a refusal has to wait for the last writer.
        let stderr = File::from(nix::sys::memfd::memfd_create(
            "git-fetch",
            nix::sys::memfd::MFdFlags::MFD_CLOEXEC,
        )?);
        let mut child = Command::new("git")
            .args(["fetch", "--quiet", "origin"])
            .current_dir(&self.work)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr.try_clone()?)
            .spawn()?;
        if !shutdown::wait_for(&self.home, &mut child)?.success() {
            let mut said = vec![0; usize::try_from(stderr.metadata()?.len())?];
            stderr.read_exact_at(&mut said, 0)?;
            bail!("git fetch: {}", String::from_utf8_lossy(&said).trim());
        }
        Ok(())
    }

    fn exists(&self, branch: &str) -> bool {
        self.git(&["rev-parse", "--verify", "--quiet", branch])
            .is_ok()
    }

    fn on_branch(&self) -> Option<String> {
        self.git(&["symbolic-ref", "--short", "HEAD"]).ok()
    }

    fn branch(task: i64) -> String {
        format!("ktask-mk4/task-{task}")
    }

    /// Checks out the task's branch, new from the base or as it was left. Changes that nobody
    /// committed are never thrown away: those of another task go onto its branch, and anything
    /// else is the owner's and stops the work.
    pub fn start(&self, task: i64) -> Result<()> {
        let branch = Self::branch(task);
        let now = self.on_branch().unwrap_or_default();
        if now == branch {
            return Ok(());
        }
        if let Some(other) = now
            .strip_prefix("ktask-mk4/task-")
            .and_then(|n| n.parse().ok())
        {
            self.save(other)?;
        }
        let changed = self.changes()?;
        if !changed.is_empty() {
            let files: Vec<&str> = changed
                .lines()
                .take(3)
                .map(|line| line[2..].trim())
                .collect();
            bail!(
                "{} has changes that are not committed, such as {}. ktask-mk4 works in this folder: commit them or move them away, then run again.",
                self.work.display(),
                files.join(", ")
            );
        }
        if self.exists(&branch) {
            self.git(&["checkout", "--quiet", &branch])?;
        } else {
            self.git(&["checkout", "--quiet", "-B", &branch, &self.base_ref()])?;
        }
        Ok(())
    }

    /// The files that are not committed, one per line with what happened to each.
    pub fn changes(&self) -> Result<String> {
        self.git(&["status", "--porcelain"])
    }

    /// Leaves the folder on the base branch, with everything that is delivered.
    fn rest(&self) -> Result<()> {
        let delivered = self.base_ref();
        let behind = || {
            self.git(&["merge-base", "--is-ancestor", &self.base, &delivered])
                .is_ok()
        };
        if self.deliver == Delivery::Local {
            self.git(&["checkout", "--quiet", &self.base])?;
        } else if !self.exists(&self.base) || behind() {
            self.git(&["checkout", "--quiet", "-B", &self.base, &delivered])?;
        } else {
            // The folder's branch has commits that origin does not have. They stay as they are.
            self.git(&["checkout", "--quiet", "--detach", &delivered])?;
        }
        Ok(())
    }

    /// Removes the branches of a task whose work is in the base branch, earlier attempts
    /// included. Work that was never delivered keeps its branch.
    pub fn finish(&self, task: i64) -> Result<()> {
        let branch = Self::branch(task);
        let base = self.base_ref();
        if self
            .git(&["merge-base", "--is-ancestor", &branch, &base])
            .is_err()
        {
            return Ok(());
        }
        self.rest()?;
        let attempts = format!("refs/heads/{branch}-attempt-*");
        let listed = self.git(&[
            "for-each-ref",
            "--format=%(refname:short)",
            &format!("refs/heads/{branch}"),
            &attempts,
        ])?;
        for name in listed.lines() {
            self.git(&["branch", "--quiet", "-D", name])?;
        }
        Ok(())
    }

    /// What lies in the folder without being part of the project: everything Git ignores or
    /// does not know, with a folder named once.
    pub fn untracked(&self) -> Result<Vec<String>> {
        let listed = self.git(&["ls-files", "--others", "--directory", "-z"])?;
        Ok(listed
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Forgets the branch, so the next attempt starts from the base. The work stays reachable.
    pub fn restart(&self, task: i64, run: i64) -> Result<()> {
        let branch = Self::branch(task);
        if self.exists(&branch) {
            if self.on_branch().as_deref() == Some(&branch) {
                self.save(task)?;
            }
            self.git(&["checkout", "--quiet", "--detach"])?;
            self.git(&[
                "branch",
                "--force",
                "-m",
                &branch,
                &format!("{branch}-attempt-{run}"),
            ])?;
        }
        Ok(())
    }

    /// Writes the branches of unfinished tasks into one file.
    pub fn bundle(&self, file: &Path) -> Result<()> {
        if !self.git(&["branch", "--list", "ktask-mk4/*"])?.is_empty() {
            let file = file.to_string_lossy();
            self.git(&[
                "bundle",
                "create",
                "--quiet",
                &file,
                "--branches=ktask-mk4/*",
            ])?;
        }
        Ok(())
    }

    /// Records the current files on the task's branch.
    pub fn save(&self, task: i64) -> Result<()> {
        let branch = Self::branch(task);
        if self.on_branch().as_deref() != Some(&branch) {
            // The developer changed branches: what they have now is the work.
            self.git(&["checkout", "--quiet", "-B", &branch])?;
        }
        self.git(&["add", "--all"])?;
        if !self.changes()?.is_empty() || self.merging() {
            self.git(&["commit", "--quiet", "--no-verify", "-m", "Work in progress"])?;
        }
        Ok(())
    }

    /// Records what nobody has recorded yet, if the folder is on the task's branch. Otherwise the
    /// branch is the work, as it is for the next Run: after an import the folder is still on the
    /// base branch.
    pub fn save_if_there(&self, task: i64) -> Result<()> {
        if self.on_branch() == Some(Self::branch(task)) {
            self.save(task)?;
        }
        Ok(())
    }

    /// Whether the project's folder holds the task's work: it is on the task's branch. A folder
    /// that is gone, or no repository, holds none.
    pub fn holds(project: &Project, task: i64) -> bool {
        capture(&project.work(), "git", &["symbolic-ref", "--short", "HEAD"])
            .is_ok_and(|branch| branch == Self::branch(task))
    }

    /// Whether the work changes any file of the commit it is compared with.
    pub fn changes_anything(&self) -> Result<bool> {
        Ok(!self
            .git(&["diff", "--name-only", &self.base()?, "HEAD"])?
            .is_empty())
    }

    /// Leaves a merge that `integrate` could not finish, with the work as it was before.
    pub fn abandon_merge(&self) -> Result<()> {
        self.git(&["merge", "--abort"])?;
        Ok(())
    }

    fn merging(&self) -> bool {
        self.git(&["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])
            .is_ok()
    }

    /// The commit the change is compared with.
    pub fn base(&self) -> Result<String> {
        self.git(&["merge-base", "HEAD", &self.base_ref()])
    }

    pub fn tree(&self) -> Result<String> {
        self.git(&["rev-parse", "HEAD^{tree}"])
    }

    pub fn diffstat(&self) -> Result<String> {
        self.git(&["diff", "--stat=100", &self.base()?, "HEAD"])
    }

    /// What the task changes in `paths`. Empty when it leaves them alone.
    pub fn change_in(&self, paths: &[String]) -> Result<String> {
        if paths.is_empty() {
            return Ok(String::new());
        }
        let base = self.base()?;
        let mut args = vec!["diff", "--no-ext-diff", "--no-renames", "--stat", "--patch"];
        args.extend([base.as_str(), "HEAD", "--"]);
        args.extend(paths.iter().map(String::as_str));
        self.git(&args)
    }

    /// Brings the base branch into the task's branch. Returns the conflict, if there is one.
    pub fn integrate(&self) -> Result<Option<String>> {
        self.fetch()?;
        if self.merging() {
            return self.conflicts();
        }
        if self
            .git(&[
                "merge",
                "--quiet",
                "--no-edit",
                "--no-verify",
                &self.base_ref(),
            ])
            .is_ok()
        {
            return Ok(None);
        }
        if !self.merging() {
            // Not a conflict: report what Git says.
            self.git(&["merge", "--no-edit", "--no-verify", &self.base_ref()])?;
        }
        self.conflicts()
    }

    fn conflicts(&self) -> Result<Option<String>> {
        Ok(Some(self.git(&[
            "diff",
            "--name-only",
            "--diff-filter=U",
        ])?))
    }

    /// Files that still contain conflict markers, except those the work has not changed: a file
    /// that is as the base branch has it can hold nothing of the work, so a conflict example that
    /// a project keeps on purpose does not stop its other tasks. A file the work changed that has
    /// marker lines is named, whether or not the marker lines are its own.
    pub fn markers(&self) -> Result<String> {
        // `capture` does not give the status, and only the status says what the search found.
        let search = Command::new("git")
            .args(["grep", "--no-color", "-lzE", "^(<<<<<<<|>>>>>>>) ", "HEAD"])
            .current_dir(&self.work)
            .output()?;
        let found = match search.status.code() {
            Some(0) => String::from_utf8_lossy(&search.stdout).into_owned(),
            // Nothing found, whatever else Git printed.
            Some(1) => return Ok(String::new()),
            // The search did not happen, or a signal ended it.
            _ => bail!(
                "git grep: {}",
                String::from_utf8_lossy(&search.stderr).trim()
            ),
        };
        // Both lists are read the same way, so a name that is not text matches itself.
        let changed = self.git(&[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            &self.base()?,
            "HEAD",
        ])?;
        let changed: Vec<&str> = changed.split('\0').collect();
        Ok(found
            .split('\0')
            .filter_map(|file| file.strip_prefix("HEAD:"))
            .filter(|file| changed.contains(file))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Makes one commit on the base branch and publishes it, if `checked` accepts its tree. It
    /// is asked about the commit itself: the project's hooks can change files while it is made.
    pub fn deliver(
        &self,
        message: &str,
        checked: impl Fn(&str) -> Result<bool>,
    ) -> Result<Delivered> {
        self.fetch()?;
        let base = self.git(&["rev-parse", &self.base_ref()])?;
        let saved = self.git(&["rev-parse", "HEAD"])?;
        if self
            .git(&["merge-base", "--is-ancestor", &saved, &base])
            .is_ok()
        {
            // Nothing to publish: there is no change, or an interrupted delivery had finished.
            return Ok(Delivered::Commit(saved));
        }
        if self.tree()? == self.git(&["rev-parse", &format!("{base}^{{tree}}")])? {
            // Nothing to publish either: the branch has commits of its own, but the base branch
            // has exactly its files, and Git refuses a commit without a change.
            return Ok(Delivered::Commit(base));
        }
        if self
            .git(&["merge-base", "--is-ancestor", &base, "HEAD"])
            .is_err()
        {
            return Ok(Delivered::Moved);
        }
        // Remember what saving the task left uncommitted, before staging the delivery commit.
        let before = self.changes()?;
        self.git(&["reset", "--quiet", "--soft", &base])?;
        // The project's own hooks run here, as they would for the owner.
        if let Err(error) = self.git(&["commit", "--quiet", "-m", message]) {
            self.git(&["reset", "--quiet", "--soft", &saved])?;
            return Err(error.context("The commit was refused"));
        }
        let after = self.changes()?;
        let left = after
            .lines()
            .filter(|line| !before.lines().any(|old| old == *line))
            .collect::<Vec<_>>()
            .join("\n");
        if !left.is_empty() {
            self.git(&["reset", "--quiet", "--soft", &saved])?;
            bail!(
                "A commit hook left changes out of the commit. They are kept in the task's folder. Review these files and fix the hook if it keeps changing them before trying again:\n{left}"
            );
        }
        let commit = self.git(&["rev-parse", "HEAD"])?;
        if !checked(&self.tree()?)? {
            // Back to the work, with whatever the hooks made of the files.
            self.git(&["reset", "--quiet", "--soft", &saved])?;
            return Ok(Delivered::Unchecked);
        }
        match self.deliver {
            Delivery::Local => {
                self.git(&[
                    "update-ref",
                    &format!("refs/heads/{}", self.base_ref()),
                    &commit,
                    &base,
                ])?;
            }
            Delivery::Push => {
                let target = format!("{commit}:refs/heads/{}", self.base);
                if let Err(error) = self.git(&["push", "--quiet", "origin", &target]) {
                    self.fetch()?;
                    if self.git(&["rev-parse", &self.base_ref()])? != base {
                        return Ok(Delivered::Moved);
                    }
                    return Err(error.context("The push was refused"));
                }
                self.fetch()?;
                if self
                    .git(&["merge-base", "--is-ancestor", &commit, &self.base_ref()])
                    .is_err()
                {
                    bail!("The push ended without an error, but origin does not have the commit.");
                }
            }
        }
        Ok(Delivered::Commit(commit))
    }
}
