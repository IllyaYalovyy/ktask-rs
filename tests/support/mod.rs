//! A private ktask-mk4 with fake agents and real Git, sandbox, database and processes.
#![allow(dead_code)]
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::TempDir;

/// Set where a test runs again beside its own disk: the folder of the world there.
const OWN_DISK: &str = "KTASK_TEST_OWN_DISK";

/// A developer's script that leaves the project's own disk far above the default limit.
pub const FILLS_THE_DISK: &str = "touch ok; head -c 90000000 /dev/zero > fill";

/// What `stats` printed, without what depends on the day it is asked: the weeks in which nothing
/// was delivered, which exist only once their Monday has begun, and this week's growth of the
/// backlog under "All tasks". Two reads on either side of a Monday differ in them although the
/// project is the same.
pub fn stats_without_the_day(stats: &str) -> String {
    let mut groups: Vec<Vec<&str>> = Vec::new();
    for line in stats.split_inclusive('\n') {
        match groups.last_mut() {
            Some(group) if line.starts_with(' ') => group.push(line),
            _ => groups.push(vec![line]),
        }
    }
    groups
        .into_iter()
        .filter(|group| {
            let idle = group
                .iter()
                .any(|line| line.starts_with("  Delivered") && line.trim_end().ends_with(" 0"));
            !(idle && group[0].starts_with("Week of "))
        })
        .flat_map(|group| {
            let all = group[0].starts_with("All tasks");
            group
                .into_iter()
                .filter(move |line| !(all && line.starts_with("  Backlog growth, week")))
        })
        .collect()
}

pub struct World {
    pub dir: PathBuf,
    /// Where ktask-mk4 keeps its state: `mk4` in the folder of the world, unless a test puts it
    /// elsewhere.
    state: PathBuf,
    /// Removes the folder, unless a test that runs beside its own disk left that to its caller.
    temp: Option<TempDir>,
    /// Removes the state folder of a world that keeps it under /tmp.
    _state: Option<TempDir>,
    /// Whether every Git command, the program's own too, is run with Git's tracing on.
    git_trace: bool,
}

impl World {
    /// A repository `toy` with a remote, registered with ktask-mk4 and delivering by push. `other`
    /// is another developer's clone of the same remote.
    pub fn new() -> Self {
        Self::with_checks("test -f ok", "test -f ok")
    }

    /// The same, with the workflow in which the Lead decides about every finding.
    pub fn reviewed() -> Self {
        let world = Self::new();
        world.setting("default_workflow: end-to-end", "default_workflow: reviewed");
        world
    }

    /// Changes one line of the settings.
    pub fn setting(&self, from: &str, to: &str) {
        let config = self.ok(&["files", "show", "config.yaml"]);
        assert!(config.contains(from), "{config}");
        fs::write(self.state.join("config.yaml"), config.replace(from, to)).unwrap();
    }

    /// Changes one line of the project's own settings.
    pub fn project_setting(&self, from: &str, to: &str) {
        let file = self.state.join("projects/toy/project.yaml");
        let settings = fs::read_to_string(&file).unwrap();
        assert!(settings.contains(from), "{settings}");
        fs::write(file, settings.replace(from, to)).unwrap();
    }

    /// Another project, `other`, with `percent` as its disk limit, which the owner wrote into
    /// its file.
    pub fn other_project(&self, percent: u16) -> PathBuf {
        let folder = self.path("other");
        let folder = folder.to_str().unwrap();
        self.ok(&["init", folder, "--deliver", "local"]);
        let file = self.path("mk4/projects/other/project.yaml");
        let settings = fs::read_to_string(&file).unwrap();
        let limit = format!("disk_limit_percent: {percent}");
        fs::write(&file, settings.replace("disk_limit_percent: 75", &limit)).unwrap();
        file
    }

    /// A copy of an exported project with `percent` as its disk limit.
    pub fn archive_with_disk_limit(&self, archive: &str, percent: u16) -> String {
        let sed = format!("s/^disk_limit_percent: .*/disk_limit_percent: {percent}/");
        self.changed_archive(archive, "project.yaml", &sed)
    }

    /// A copy of an exported project in which `sed` changed one file.
    pub fn changed_archive(&self, archive: &str, file: &str, sed: &str) -> String {
        let script = format!(
            "rm -rf repacked && mkdir repacked && tar -xzf \"$1\" -C repacked && \
             sed -i '{sed}' repacked/{file} && tar -czf repacked.tar.gz -C repacked ."
        );
        let done = self
            .command("sh", ".")
            .args(["-c", &script, "sh", archive])
            .status()
            .unwrap();
        assert!(done.success(), "{script}");
        self.path("repacked.tar.gz").to_string_lossy().into_owned()
    }

    /// A script for a developer that changes the disk limit while its task runs.
    pub fn sets_disk_limit(percent: u8) -> String {
        format!(
            r#"sed -i 's/^disk_limit_percent: .*/disk_limit_percent: {percent}/' "$KTASK_MK4_HOME/projects/toy/project.yaml""#
        )
    }

    /// The project's full check passes on the code as it is. A task that changes something
    /// must make `full` pass as well.
    pub fn with_checks(focused: &str, full: &str) -> Self {
        Self::with_exact_checks(focused, &Self::passing_at_the_start(full))
    }

    fn passing_at_the_start(full: &str) -> String {
        format!(r#"{{ {full}; }} || git diff --quiet "$KTASK_MK4_BASE_COMMIT" HEAD"#)
    }

    /// The same with `full` as the whole check, which the code as it is may fail.
    pub fn with_exact_checks(focused: &str, full: &str) -> Self {
        let temp = Self::temporary();
        let mut world = Self::build(temp.path().into(), None, focused, full);
        world.temp = Some(temp);
        // How full the disk of the build folder is must not decide a test.
        world.project_setting("disk_limit_percent: 75", "disk_limit_percent: 0");
        world
    }

    /// The same, with the state folder of ktask-mk4 under /tmp, outside everything the agents may
    /// write to, as an owner can set it up with KTASK_MK4_HOME.
    pub fn with_state_under_tmp() -> Self {
        let temp = Self::temporary();
        let state = tempfile::tempdir().unwrap();
        let mut world = Self::build(
            temp.path().into(),
            Some(state),
            "test -f ok",
            &Self::passing_at_the_start("test -f ok"),
        );
        world.temp = Some(temp);
        world.project_setting("disk_limit_percent: 75", "disk_limit_percent: 0");
        world
    }

    // Not under /tmp: a step has a /tmp of its own and would not see the fake agents.
    fn temporary() -> TempDir {
        tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
    }

    /// Runs a journey on a project whose folder is a disk of its own of 100 MB, with the default
    /// limit. Only the test and its tasks fill it. The test runs again inside the sandbox that
    /// has the disk, so that it, the runner and the screens see the same files and usage.
    pub fn on_own_disk(journey: fn(&World)) {
        if let Some(dir) = std::env::var_os(OWN_DISK) {
            let check = "test -f ok";
            let world = Self::build(dir.into(), None, check, &Self::passing_at_the_start(check));
            // What fills the disk is no part of the project.
            fs::write(world.path("toy/.git/info/exclude"), "fill\n").unwrap();
            return journey(&world);
        }
        let temp = Self::temporary();
        // With a space, and too long for one row of any screen.
        let name = format!("own disk {}", "long".repeat(45));
        let dir = temp.path().canonicalize().unwrap().join(name);
        fs::create_dir_all(dir.join("toy")).unwrap();
        let test = std::thread::current();
        // The processes stay visible to all: a runner removes the temporary folders in /tmp of
        // those it cannot see.
        let output = Command::new("bwrap")
            .args(["--dev-bind", "/", "/", "--die-with-parent"])
            .args(["--size", "104857600", "--tmpfs"])
            .arg(dir.join("toy"))
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([test.name().unwrap(), "--exact", "--nocapture"])
            .env(OWN_DISK, &dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Fills the project's own disk until exactly `percent` of it is in use.
    pub fn fill(&self, percent: u64) {
        let file = self.path("toy/fill");
        fs::remove_file(&file).ok();
        let disk = nix::sys::statvfs::statvfs(&self.path("toy")).unwrap();
        let more = disk.blocks() * percent / 100 - (disk.blocks() - disk.blocks_free());
        fs::write(file, vec![1; (more * disk.fragment_size()) as usize]).unwrap();
    }

    /// How full the project's disk is, as `df` says it, such as `80%`.
    pub fn used_percent(&self) -> String {
        let df = self
            .command("df", "toy")
            .args(["--output=pcent", "."])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&df.stdout);
        said.lines().last().unwrap().trim().to_owned()
    }

    fn build(dir: PathBuf, state: Option<TempDir>, focused: &str, full: &str) -> Self {
        let world = Self {
            state: state
                .as_ref()
                .map_or_else(|| dir.join("mk4"), |s| s.path().into()),
            dir,
            temp: None,
            _state: state,
            git_trace: false,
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
        // Where another developer works.
        world.git(".", &["clone", "--quiet", "origin.git", "other"]);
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
        // The fake agents keep what they were asked beside the project.
        let own = format!("writable:\n  - {}", world.dir.display());
        world.setting("writable:", &own);
        world
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub fn environment(&self) -> Vec<(&'static str, String)> {
        let path = std::env::var("PATH").unwrap();
        let text = |name: &str| self.path(name).to_string_lossy().into_owned();
        vec![
            ("PATH", format!("{}:{path}", text("bin"))),
            ("HOME", text("home")),
            ("LANG", "C.UTF-8".into()),
            ("KTASK_MK4_HOME", self.state.to_string_lossy().into_owned()),
            ("FAKE", text("fake")),
            ("EDITOR", text("bin/editor")),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ]
        .into_iter()
        .chain(self.git_trace.then(|| ("GIT_TRACE", "1".into())))
        .collect()
    }

    /// From now on Git prints a line of trace beside whatever it does, as an owner who looks into
    /// a delivery can ask it to.
    pub fn trace_git(&mut self) {
        self.git_trace = true;
    }

    pub fn command(&self, program: &str, folder: &str) -> Command {
        let mut command = Command::new(program);
        // No access to desktop launchers, personal editors or askpass helpers.
        command
            .env_clear()
            .envs(self.environment())
            .current_dir(self.path(folder));
        command
    }

    pub fn mk4(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
            .args(args)
            .output()
            .unwrap()
    }

    /// The same as `ok` on another computer, which shares no ktask-mk4 files with this one.
    pub fn there(&self, args: &[&str]) -> String {
        let output = self
            .command(env!("CARGO_BIN_EXE_ktask-mk4"), "moved")
            .env("KTASK_MK4_HOME", self.path("mk4-there"))
            .args(args)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "ktask-mk4 {args:?} there: {error}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Runs ktask-mk4, expects success and returns what it printed.
    pub fn ok(&self, args: &[&str]) -> String {
        let output = self.mk4(args);
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "ktask-mk4 {args:?}: {error}\n{text}"
        );
        text
    }

    pub fn refused(&self, args: &[&str]) -> String {
        let output = self.mk4(args);
        assert!(
            !output.status.success(),
            "ktask-mk4 {args:?} should be refused"
        );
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

    /// Lets an agent's turn end at a usage limit that resets in a day.
    pub fn limit(&self, turn: &str) {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        self.fake(&format!("{turn}.limit"), &(now + 86_400).to_string());
    }

    /// A runner of its own, for a test to end as a crash would.
    pub fn runner(&self) -> std::process::Child {
        self.command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
            .arg("run")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    /// An export that stays busy, holding the project, until the caller reads the archive to
    /// its end.
    pub fn busy_export(&self) -> (std::process::Child, std::process::ChildStdout) {
        // Too much to fit in a pipe.
        let mut noise = vec![0; 1 << 20];
        let mut random = fs::File::open("/dev/urandom").unwrap();
        std::io::Read::read_exact(&mut random, &mut noise).unwrap();
        fs::write(self.path("mk4/projects/toy/artifacts/noise"), noise).unwrap();
        let mut export = self
            .command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
            .args(["export", "-"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut archive = export.stdout.take().unwrap();
        // Once it writes, it has the project.
        std::io::Read::read_exact(&mut archive, &mut [0; 1]).unwrap();
        (export, archive)
    }

    /// The project's database, for a test to set what only time could bring about.
    pub fn db(&self) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(self.path("mk4/projects/toy/project.db")).unwrap();
        db.busy_timeout(std::time::Duration::from_secs(20)).unwrap();
        db
    }

    /// Waits until the clock of `count` steps stands still: they have begun to wait.
    pub fn clocks_stopped(&self, count: i64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let stopped = "SELECT count(*) FROM waits WHERE until IS NULL";
        while self
            .db()
            .query_row(stopped, [], |r| r.get::<_, i64>(0))
            .unwrap()
            != count
        {
            assert!(
                std::time::Instant::now() < deadline,
                "{count} clocks never stopped: {}",
                self.ok(&["show", "1"])
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Puts in place of the project's database what an earlier version wrote, see
    /// `tests/fixtures`.
    pub fn left_by(&self, dump: &str) {
        let file = self.path("mk4/projects/toy/project.db");
        for end in ["", "-wal", "-shm"] {
            fs::remove_file(file.with_extension(format!("db{end}"))).ok();
        }
        let db = self.db();
        // A dump lists its tables in no order that their references allow.
        db.pragma_update(None, "foreign_keys", false).unwrap();
        db.execute_batch(dump).unwrap();
    }

    /// The bundled workflow with its developer step named `reply`, as 0.8.0 had it when it wrote
    /// the fixtures.
    pub fn name_the_developer_step_reply(&self) {
        let workflow = self.ok(&["files", "show", "workflows/end-to-end.yaml"]);
        assert!(workflow.contains("- id: implement"), "{workflow}");
        fs::create_dir_all(self.path("mk4/workflows")).unwrap();
        fs::write(
            self.path("mk4/workflows/end-to-end.yaml"),
            workflow.replace("- id: implement", "- id: reply"),
        )
        .unwrap();
    }

    /// Waits until a command prints `text` and returns what it printed.
    pub fn until(&self, args: &[&str], text: &str) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let printed = self.ok(args);
            if printed.contains(text) {
                return printed;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{args:?} never printed {text:?}:\n{printed}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Waits for an agent's turn to begin, which the fake agent marks with a file. The step is
    /// recorded as running before that, so a test that ends the runner waits for this.
    pub fn began(&self, turn: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while self.prompt(turn).is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "{turn} never began: {}",
                self.ok(&["status"])
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// What the `m`-th command of an agent printed: `output("work.1", 1)`.
    pub fn output(&self, turn: &str, m: usize) -> String {
        fs::read_to_string(self.path("fake").join(format!("{turn}.output.{m}"))).unwrap_or_default()
    }

    /// What an agent was asked, or an empty text if that turn never took place.
    pub fn prompt(&self, name: &str) -> String {
        fs::read_to_string(self.path("fake").join(format!("{name}.prompt"))).unwrap_or_default()
    }

    /// The command line of everything that runs for this world, in and out of the sandbox.
    pub fn processes(&self) -> Vec<String> {
        let own = format!("FAKE={}", self.path("fake").display());
        let mut found = Vec::new();
        for entry in fs::read_dir("/proc").unwrap().flatten() {
            let read = |name: &str| {
                let text = fs::read(entry.path().join(name)).unwrap_or_default();
                String::from_utf8_lossy(&text).replace('\0', " ")
            };
            if read("environ").contains(&own) {
                found.push(read("cmdline"));
            }
        }
        found
    }

    /// Waits until nothing runs for this world. A process that has given up its locks and its
    /// record still takes a moment to be gone.
    pub fn until_gone(&self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let run = self.processes();
            if run.is_empty() {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "{run:?}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Waits until so many processes have left a record and programs run that begin like these.
    pub fn until_started(&self, records: usize, programs: &[&str]) {
        let recorded = || {
            let files = fs::read_dir(self.path("mk4/processes")).into_iter();
            let files = files.flatten().flatten();
            files
                .filter(|f| f.path().extension().is_some_and(|e| e == "json"))
                .count()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let run = self.processes();
            let runs = |program: &&str| run.iter().any(|p| p.starts_with(*program));
            if recorded() == records && programs.iter().all(runs) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "{run:?}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Waits until a script of the test has made this file among the fake agents'.
    pub fn until_exists(&self, name: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !self.path("fake").join(name).exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "{name} never came: {}",
                self.ok(&["status"])
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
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

/// The real screens in a real terminal.
pub struct Terminal {
    parser: std::sync::Arc<std::sync::Mutex<vt100::Parser>>,
    writer: Box<dyn std::io::Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    /// Ends once the program has closed the terminal. `None` after it was waited for.
    reader: Option<std::thread::JoinHandle<()>>,
    /// Where the projects of this world keep what their runners wrote.
    projects: PathBuf,
}

impl Terminal {
    /// The screens, started in the project's folder.
    pub fn open(world: &World, columns: u16, rows: u16) -> Self {
        Self::open_in(world, "toy", columns, rows)
    }

    pub fn open_in(world: &World, folder: &str, columns: u16, rows: u16) -> Self {
        Self::with_args(world, folder, columns, rows, &[])
    }

    pub fn with_args(world: &World, folder: &str, columns: u16, rows: u16, args: &[&str]) -> Self {
        let size = portable_pty::PtySize {
            rows,
            cols: columns,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = portable_pty::native_pty_system().openpty(size).unwrap();
        let mut command = portable_pty::CommandBuilder::new(env!("CARGO_BIN_EXE_ktask-mk4"));
        command.cwd(world.path(folder));
        command.args(args);
        command.env_clear();
        command.env("TERM", "xterm-256color");
        for (key, value) in world.environment() {
            command.env(key, value);
        }
        let child = pair.slave.spawn_command(command).unwrap();
        let parser =
            std::sync::Arc::new(std::sync::Mutex::new(vt100::Parser::new(rows, columns, 0)));
        let mut reader = pair.master.try_clone_reader().unwrap();
        let shown = parser.clone();
        let plain = !args.is_empty();
        let reader = std::thread::spawn(move || {
            const END: &[u8] = b"\x1b[?2026l";
            let mut bytes = [0; 8192];
            let mut waiting = Vec::new();
            while let Ok(n) = std::io::Read::read(&mut reader, &mut bytes) {
                if n == 0 {
                    break;
                }
                // Interactive commands print ordinary prompts without synchronized frames.
                if plain {
                    shown.lock().unwrap().process(&bytes[..n]);
                    continue;
                }
                waiting.extend_from_slice(&bytes[..n]);
                // Only whole frames count: a test must not judge a half-drawn screen.
                if let Some(at) = waiting.windows(END.len()).rposition(|w| w == END) {
                    let frames: Vec<u8> = waiting.drain(..at + END.len()).collect();
                    shown.lock().unwrap().process(&frames);
                }
            }
            shown.lock().unwrap().process(&waiting);
        });
        Self {
            parser,
            writer: pair.master.take_writer().unwrap(),
            child,
            master: pair.master,
            reader: Some(reader),
            projects: world.path("mk4/projects"),
        }
    }

    pub fn screen(&self) -> String {
        self.parser.lock().unwrap().screen().contents()
    }

    /// Waits until the screen shows `text` and returns the screen.
    pub fn until(&self, text: &str) -> String {
        self.wait(text, |screen| screen.contains(text))
    }

    pub fn without(&self, text: &str) -> String {
        self.wait(&format!("no {text}"), |screen| !screen.contains(text))
    }

    pub fn wait(&self, what: &str, ready: impl Fn(&str) -> bool) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let screen = self.screen();
            if ready(&screen) {
                return screen;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "never showed {what:?}:\n{screen}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    pub fn keys(&mut self, keys: &str) {
        self.writer.write_all(keys.as_bytes()).unwrap();
        self.writer.flush().unwrap();
    }

    /// Clicks on the first place where the screen shows `text`.
    pub fn click(&mut self, text: &str) {
        let (column, row) = self.place(text);
        self.keys(&format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m"));
    }

    /// Turns the mouse wheel over the first place where the screen shows `text`.
    pub fn wheel(&mut self, text: &str, down: bool) {
        let (column, row) = self.place(text);
        let button = if down { 65 } else { 64 };
        self.keys(&format!("\x1b[<{button};{column};{row}M"));
    }

    /// Where the mouse points at `text`, once the screen shows it.
    fn place(&self, text: &str) -> (usize, usize) {
        let screen = self.until(text);
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains(text))
            .unwrap();
        let column = line[..line.find(text).unwrap()].chars().count() + 2;
        (column, row + 1)
    }

    /// Waits until the program has ended by itself, checks that the terminal is as it was before
    /// and returns what it shows.
    pub fn closed(mut self) -> String {
        assert!(self.child.wait().unwrap().success());
        self.reader.take().unwrap().join().unwrap();
        let tty = self.master.tty_name().unwrap();
        let modes = Command::new("stty").arg("-a").arg("-F").arg(tty).output();
        let modes = String::from_utf8(modes.unwrap().stdout).unwrap();
        assert!(
            modes.contains(" icanon") && modes.contains(" echo "),
            "{modes}"
        );
        let parser = self.parser.lock().unwrap();
        let screen = parser.screen();
        assert!(!screen.alternate_screen() && !screen.hide_cursor() && !screen.bracketed_paste());
        assert_eq!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::None);
        screen.contents()
    }

    pub fn quit(mut self) {
        self.keys("\x03");
        assert!(self.child.wait().unwrap().success());
    }
}

/// However a test with screens fails, it says what the runners in the background wrote: that
/// tells whether one did not do something, or the screen did not show it.
impl Drop for Terminal {
    fn drop(&mut self) {
        // A failed assertion can skip quit(). Reap the terminal child even on that path.
        if matches!(self.child.try_wait(), Ok(None)) {
            self.child.kill().ok();
            self.child.wait().ok();
        }
        if !std::thread::panicking() {
            return;
        }
        for project in fs::read_dir(&self.projects).into_iter().flatten().flatten() {
            if let Ok(said) = fs::read_to_string(project.path().join("runner.log")) {
                eprintln!("The runner of {:?} wrote:\n{said}", project.file_name());
            }
        }
    }
}
