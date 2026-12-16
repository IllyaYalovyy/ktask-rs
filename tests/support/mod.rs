//! A private mk4 with fake agents and real Git, sandbox, database and processes.
#![allow(dead_code)]
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::TempDir;

pub struct World {
    pub dir: TempDir,
}

impl World {
    /// A repository `toy` with a remote, registered with mk4 and delivering by push.
    pub fn new() -> Self {
        Self::with_checks("test -f ok", "test -f ok")
    }

    pub fn with_checks(focused: &str, full: &str) -> Self {
        let world = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        for folder in ["bin", "fake", "home"] {
            fs::create_dir(world.path(folder)).unwrap();
        }
        let agent = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_agent.py");
        for name in ["claude", "codex"] {
            let file = world.path(&format!("bin/{name}"));
            fs::copy(agent, &file).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(
            world.path("home/.gitconfig"),
            "[user]\nname = Test\nemail = test@example.com\n[init]\ndefaultBranch = main\n",
        )
        .unwrap();
        world.git(".", &["init", "--quiet", "--bare", "origin.git"]);
        world.git(".", &["init", "--quiet", "toy"]);
        fs::write(world.path("toy/README.md"), "toy\n").unwrap();
        world.git("toy", &["add", "--all"]);
        world.git("toy", &["commit", "--quiet", "-m", "Start"]);
        let origin = world.path("origin.git");
        world.git(
            "toy",
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        world.git("toy", &["push", "--quiet", "-u", "origin", "main"]);
        let toy = world.path("toy");
        world.ok(&[
            "init",
            toy.to_str().unwrap(),
            "--deliver",
            "push",
            "--focused",
            focused,
            "--full",
            full,
        ]);
        world
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn environment(&self) -> Vec<(&'static str, String)> {
        let path = std::env::var("PATH").unwrap();
        let text = |name: &str| self.path(name).to_string_lossy().into_owned();
        vec![
            ("PATH", format!("{}:{path}", text("bin"))),
            ("HOME", text("home")),
            ("MK4_HOME", text("mk4")),
            ("FAKE", text("fake")),
            ("EDITOR", text("bin/editor")),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ]
    }

    pub fn command(&self, program: &str, folder: &str) -> Command {
        let mut command = Command::new(program);
        command
            .envs(self.environment())
            .current_dir(self.path(folder));
        command.env_remove("VISUAL").env_remove("XDG_CONFIG_HOME");
        command
    }

    pub fn mk4(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_mk4"), "toy")
            .args(args)
            .output()
            .unwrap()
    }

    /// Runs mk4, expects success and returns what it printed.
    pub fn ok(&self, args: &[&str]) -> String {
        let output = self.mk4(args);
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "mk4 {args:?}: {error}\n{text}");
        text
    }

    pub fn refused(&self, args: &[&str]) -> String {
        let output = self.mk4(args);
        assert!(!output.status.success(), "mk4 {args:?} should be refused");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    pub fn git(&self, folder: &str, args: &[&str]) -> String {
        let output = self.command("git", folder).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// Sets what an agent does or answers: `fake("work.1.sh", "touch ok")`.
    pub fn fake(&self, name: &str, content: &str) {
        fs::write(self.path("fake").join(name), content).unwrap();
    }

    /// What an agent was asked, or an empty text if that turn never took place.
    pub fn prompt(&self, name: &str) -> String {
        fs::read_to_string(self.path("fake").join(format!("{name}.prompt"))).unwrap_or_default()
    }

    /// A file on origin's main branch.
    pub fn published(&self, file: &str) -> Option<String> {
        let output = self
            .command("git", "origin.git")
            .args(["show", &format!("main:{file}")])
            .output()
            .unwrap();
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }
}
