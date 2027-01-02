//! Runs one agent or check inside a bubblewrap sandbox. It can write only where it is allowed
//! to, and every process it starts ends with it.
use crate::{
    files::{Config, Project, home_dir},
    watch::{self, Process},
};
use anyhow::{Context, Result, bail};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
const SCRATCH: &str = "/tmp/ktask-mk4-";

pub struct Spec<'a> {
    pub program: &'a str,
    pub args: Vec<String>,
    pub input: String,
    pub env: Vec<(&'static str, String)>,
    /// May change the project's folder.
    pub write: bool,
    pub extra: Vec<PathBuf>,
    /// Standard output and errors go through one pipe, so that their lines arrive in the order
    /// they were written. Every line is then told as `Line::Out`.
    pub one_stream: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Out(String),
    Err(String),
}

/// A command whose end somebody waits for.
#[derive(Clone, Debug, Default)]
pub struct Command {
    pub id: String,
    pub text: String,
    /// When an agent started it, on the clock of `watch::uptime`. None if the sandbox runs
    /// nothing else.
    pub since: Option<f64>,
}

pub struct Running {
    child: Child,
    lines: Receiver<Line>,
    readers: Vec<JoinHandle<()>>,
    deadline: Instant,
    scratch: PathBuf,
}

/// What the caller learns each time it looks.
pub enum Tick {
    Line(Line),
    Quiet,
    Exited(i32),
    TimedOut,
}

fn writable(config: &Config) -> Result<Vec<PathBuf>> {
    let home = home_dir()?;
    Ok(config
        .writable
        .iter()
        .map(|path| match path.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(path),
        })
        .collect())
}

/// The folder that a step sees as /tmp. It goes away with the step, so nothing an agent or a
/// check leaves there stays on the computer or reaches the next step.
fn scratch() -> Result<PathBuf> {
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(format!("{SCRATCH}{}-{number}", std::process::id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .with_context(|| format!("{} cannot be created", path.display()))?;
    Ok(path)
}

/// Removes the temporary folders of runners that were killed.
pub fn remove_old_scratch() {
    for entry in std::fs::read_dir("/tmp").into_iter().flatten().flatten() {
        let path = entry.path();
        let owner = path.to_str().and_then(|p| {
            p.strip_prefix(SCRATCH)?
                .split_once('-')?
                .0
                .parse::<u32>()
                .ok()
        });
        if owner.is_some_and(|pid| !Path::new(&format!("/proc/{pid}")).exists()) {
            // Another user's folder stays, as it cannot be removed.
            std::fs::remove_dir_all(&path).ok();
        }
    }
}

pub fn start(project: &Project, config: &Config, spec: Spec, limit: Duration) -> Result<Running> {
    let scratch = scratch()?;
    let work = project.work();
    let mut command = std::process::Command::new("bwrap");
    command.args(["--ro-bind", "/", "/", "--dev-bind", "/dev", "/dev"]);
    command.args(["--unshare-pid", "--proc", "/proc", "--die-with-parent"]);
    // First, so that what is allowed below stays visible even if it lies under /tmp.
    command.arg("--bind").arg(&scratch).arg("/tmp");
    // The folder with the program's own state is readable everywhere else; the private /tmp
    // would hide it, with the schema, the lists and the notes that agents are told to open.
    let state = &project.home.0;
    // Not /tmp itself: that would put the host's /tmp over the private one.
    if state.starts_with("/tmp") && state != Path::new("/tmp") {
        command.arg("--ro-bind").arg(state).arg(state);
    }
    let mut open = vec![PathBuf::from("/run/user")];
    open.extend(writable(config)?);
    open.extend(spec.extra);
    if spec.write {
        open.push(work.clone());
    }
    for path in &open {
        command.arg("--bind-try").arg(path).arg(path);
    }
    if !spec.write {
        // Also when a writable folder contains the project.
        command.arg("--ro-bind").arg(&work).arg(&work);
    }
    // Hide the bot token even from a check started before Telegram was paired.
    command
        .arg("--tmpfs")
        .arg(crate::telegram::private(&project.home)?);
    command.arg("--chdir").arg(&work);
    command.arg("--").arg(spec.program).args(&spec.args);
    command.env("TMPDIR", "/tmp");
    command.envs(&config.environment).envs(spec.env);
    command.stdin(Stdio::piped());
    let together = if spec.one_stream {
        let (reader, writer) = std::io::pipe()?;
        command.stdout(writer.try_clone()?).stderr(writer);
        Some(reader)
    } else {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        None
    };
    let mut child = command
        .spawn()
        .context("bwrap could not be started. Install bubblewrap.")?;
    // It holds the writing end of the shared pipe, which would then never end.
    drop(command);
    let (sender, lines) = mpsc::channel();
    let mut readers = Vec::new();
    let mut stdin = child.stdin.take().context("no standard input")?;
    let input = spec.input;
    readers.push(std::thread::spawn(move || {
        // A program that exits without reading its input is not an error of ours.
        stdin.write_all(input.as_bytes()).ok();
    }));
    if let Some(output) = together {
        readers.push(std::thread::spawn(move || read(output, &sender, Line::Out)));
    } else {
        let out = sender.clone();
        let stdout = child.stdout.take().context("no standard output")?;
        readers.push(std::thread::spawn(move || read(stdout, &out, Line::Out)));
        let stderr = child.stderr.take().context("no standard error")?;
        readers.push(std::thread::spawn(move || read(stderr, &sender, Line::Err)));
    }
    Ok(Running {
        child,
        lines,
        readers,
        deadline: Instant::now() + limit,
        scratch,
    })
}

fn read(source: impl std::io::Read, sender: &mpsc::Sender<Line>, kind: fn(String) -> Line) {
    let mut reader = BufReader::new(source);
    let mut bytes = Vec::new();
    while reader.read_until(b'\n', &mut bytes).is_ok_and(|n| n > 0) {
        let text = String::from_utf8_lossy(&bytes).trim_end().to_owned();
        if sender.send(kind(text)).is_err() {
            return;
        }
        bytes.clear();
    }
}

impl Running {
    /// Waits briefly for the next line. The output is read to its end before an exit is told.
    pub fn tick(&mut self) -> Result<Tick> {
        match self.lines.recv_timeout(Duration::from_millis(300)) {
            Ok(line) => Ok(Tick::Line(line)),
            Err(RecvTimeoutError::Disconnected) => {
                Ok(Tick::Exited(self.child.wait()?.code().unwrap_or(-1)))
            }
            Err(RecvTimeoutError::Timeout) if Instant::now() > self.deadline => Ok(Tick::TimedOut),
            Err(RecvTimeoutError::Timeout) => Ok(Tick::Quiet),
        }
    }

    /// Everything that runs in the sandbox, with bubblewrap's own process in it.
    pub fn inside(&self) -> Vec<Process> {
        watch::below(self.child.id() as i32)
    }

    /// The processes of `command`, without the agent that started it.
    pub fn of(&self, command: &Command) -> Vec<Process> {
        let mut found = self.inside();
        let sandbox = self.child.id() as i32;
        let init = found.iter().find(|p| p.parent == sandbox).map(|p| p.pid);
        found.retain(|p| Some(p.pid) != init && p.state != 'Z');
        if let Some(since) = command.since {
            let agent = found
                .iter()
                .filter(|p| Some(p.parent) == init)
                .min_by(|a, b| a.started.total_cmp(&b.started))
                .map(|p| p.pid);
            // The agent may report a command a moment after starting it.
            found.retain(|p| Some(p.pid) != agent && p.started >= since - 1.0);
        }
        found
    }

    /// Ends the processes of `command` and nothing else. `last_words` appears in its output,
    /// where the agent that waits for it finds out why.
    pub fn end(&self, command: &Command, last_words: &str) {
        // All are halted before the first one ends: a process can start another at any moment,
        // and the agent starts its next command as soon as this one is over.
        let mut halted: Vec<Process> = Vec::new();
        loop {
            let mut new = self.of(command);
            new.retain(|p| !halted.iter().any(|known| known.pid == p.pid));
            if new.is_empty() {
                break;
            }
            for process in &new {
                kill(Pid::from_raw(process.pid), Signal::SIGSTOP).ok();
            }
            halted.extend(new);
        }
        for process in &halted {
            if !halted.iter().any(|other| other.pid == process.parent) {
                process.say(&format!("\n{}\n", last_words.trim_end()));
            }
        }
        for process in &halted {
            kill(Pid::from_raw(process.pid), Signal::SIGKILL).ok();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Ending bubblewrap ends every process in its namespace.
        self.child.kill().ok();
        self.child.wait().ok();
        for reader in self.readers.drain(..) {
            reader.join().ok();
        }
        std::fs::remove_dir_all(&self.scratch).ok();
    }
}

/// Asks a program and everything it started to end, and waits until all have. Editors keep what
/// was not saved when they are asked.
pub fn end_gently(child: &mut Child) -> Result<()> {
    let below = watch::below(child.id() as i32);
    for pid in below.iter().map(|p| p.pid).chain([child.id() as i32]) {
        kill(Pid::from_raw(pid), Signal::SIGTERM).ok();
    }
    child.wait()?;
    while below.iter().any(|p| watch::lives(p.pid, p.started)) {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Runs a short command outside the sandbox and returns its output.
pub fn capture(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()?;
    if !output.status.success() {
        let text = [&output.stderr[..], &output.stdout[..]].concat();
        bail!(
            "{program} {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&text).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned())
}
