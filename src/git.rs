//! Git in the project's own clone. A task is one branch, delivered as one commit.
use crate::{
    files::{Delivery, Project},
    process::capture,
};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub struct Repo {
    work: PathBuf,
    base: String,
    deliver: Delivery,
}

pub enum Delivered {
    Commit(String),
    /// The base branch got new commits; integrate and check again.
    Moved,
}

impl Repo {
    /// The project's clone, made on first use from the owner's repository.
    pub fn open(project: &Project) -> Result<Self> {
        let work = project.work();
        let root = &project.settings.root;
        let repo = Self {
            work: work.clone(),
            base: project.settings.base.clone(),
            deliver: project.settings.deliver,
        };
        // The runner and a reply of the Lead can both come first.
        let lock = std::fs::File::create(project.dir.join("clone.lock"))?;
        lock.lock()?;
        let new = !work.join(".git").exists();
        if new {
            let (from, to) = (root.to_string_lossy(), work.to_string_lossy());
            capture(
                &project.dir,
                "git",
                &["clone", "--quiet", "--no-checkout", &from, &to],
            )
            .context("The project could not be cloned")?;
            if let Ok(url) = capture(root, "git", &["remote", "get-url", "origin"]) {
                repo.git(&["remote", "set-url", "origin", &url])?;
            } else if repo.deliver == Delivery::Push {
                bail!(
                    "{} has no remote named origin, so nothing can be pushed. Use deliver: local.",
                    root.display()
                );
            }
            copy_identity(root, &work)?;
            let bundle = project.dir.join(crate::transfer::BUNDLE);
            if bundle.exists() {
                let file = bundle.to_string_lossy();
                repo.git(&[
                    "fetch",
                    "--quiet",
                    &file,
                    "refs/heads/mk4/*:refs/heads/mk4/*",
                ])?;
                std::fs::remove_file(&bundle)?;
            }
        }
        repo.fetch()?;
        if new {
            repo.git(&[
                "checkout",
                "--quiet",
                "--force",
                "--detach",
                &repo.base_ref(),
            ])?;
        }
        Ok(repo)
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        capture(&self.work, "git", args)
    }

    /// Where accepted work is. With local delivery this is a branch of the clone.
    fn base_ref(&self) -> String {
        match self.deliver {
            Delivery::Push => format!("origin/{}", self.base),
            Delivery::Local => format!("mk4/{}", self.base),
        }
    }

    fn fetch(&self) -> Result<()> {
        if self.deliver == Delivery::Push {
            self.git(&["fetch", "--quiet", "origin"])?;
        } else if self
            .git(&["rev-parse", "--verify", "--quiet", &self.base_ref()])
            .is_err()
        {
            // `base` can name a branch, a tag or a commit: the point a trial starts from.
            let start = self
                .git(&[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("origin/{}", self.base),
                ])
                .or_else(|_| self.git(&["rev-parse", "--verify", &self.base]))?;
            self.git(&["branch", &self.base_ref(), &start])?;
        }
        Ok(())
    }

    fn branch(task: i64) -> String {
        format!("mk4/task-{task}")
    }

    /// Checks out the task's branch, new from the base or as it was left.
    pub fn start(&self, task: i64) -> Result<()> {
        let branch = Self::branch(task);
        if self
            .git(&["symbolic-ref", "--short", "HEAD"])
            .is_ok_and(|head| head == branch)
        {
            return Ok(());
        }
        if self
            .git(&["rev-parse", "--verify", "--quiet", &branch])
            .is_ok()
        {
            self.git(&["checkout", "--quiet", "--force", &branch])?;
        } else {
            self.git(&[
                "checkout",
                "--quiet",
                "--force",
                "-B",
                &branch,
                &self.base_ref(),
            ])?;
        }
        // Leftovers of another task; ignored files such as build output stay.
        self.git(&["clean", "-qfd"])?;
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
        self.git(&["checkout", "--quiet", "--force", "--detach", &base])?;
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

    /// What lies in the clone without being part of the project: everything Git ignores or does
    /// not know, with a folder named once.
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
        if self
            .git(&["rev-parse", "--verify", "--quiet", &branch])
            .is_ok()
        {
            self.git(&["checkout", "--quiet", "--force", "--detach"])?;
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

    /// Writes the tasks' branches and what was delivered locally into one file.
    pub fn bundle(&self, file: &Path) -> Result<()> {
        if !self.git(&["branch", "--list", "mk4/*"])?.is_empty() {
            let file = file.to_string_lossy();
            self.git(&["bundle", "create", "--quiet", &file, "--branches=mk4/*"])?;
        }
        Ok(())
    }

    /// Records the current files on the task's branch.
    pub fn save(&self, task: i64) -> Result<()> {
        let branch = Self::branch(task);
        if self
            .git(&["symbolic-ref", "--short", "HEAD"])
            .ok()
            .as_deref()
            != Some(&branch)
        {
            // The developer changed branches: what they have now is the work.
            self.git(&["checkout", "--quiet", "-B", &branch])?;
        }
        self.git(&["add", "--all"])?;
        if !self.git(&["status", "--porcelain"])?.is_empty() || self.merging() {
            self.git(&["commit", "--quiet", "--no-verify", "-m", "Work in progress"])?;
        }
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

    /// Files that still contain conflict markers.
    pub fn markers(&self) -> Result<String> {
        Ok(self
            .git(&["grep", "-lE", "^(<<<<<<<|>>>>>>>) ", "HEAD"])
            .unwrap_or_default()
            .replace("HEAD:", ""))
    }

    /// Makes one commit on the base branch and publishes it.
    pub fn deliver(&self, message: &str) -> Result<Delivered> {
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
        if self
            .git(&["merge-base", "--is-ancestor", &base, "HEAD"])
            .is_err()
        {
            return Ok(Delivered::Moved);
        }
        self.git(&["reset", "--quiet", "--soft", &base])?;
        // The project's own hooks run here, as they would for the owner.
        if let Err(error) = self.git(&["commit", "--quiet", "-m", message]) {
            self.git(&["reset", "--quiet", "--soft", &saved])?;
            return Err(error.context("The commit was refused"));
        }
        let commit = self.git(&["rev-parse", "HEAD"])?;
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

/// The owner's name and hook choices for this repository live in its local settings.
fn copy_identity(root: &Path, work: &Path) -> Result<()> {
    let listed = capture(
        root,
        "git",
        &[
            "config",
            "--local",
            "--get-regexp",
            "^(user|hooks|commit|gpg)\\.",
        ],
    );
    for line in listed.unwrap_or_default().lines() {
        if let Some((key, value)) = line.split_once(' ') {
            capture(work, "git", &["config", "--local", key, value])?;
        }
    }
    Ok(())
}
