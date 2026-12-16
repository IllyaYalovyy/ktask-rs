//! Runs one agent or check inside a bubblewrap sandbox. It can write only where it is allowed
//! to, and every process it starts ends with it.
use crate::files::{Config, Project, home_dir};
use anyhow::{Context, Result, bail};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

pub struct Spec<'a> {
    pub program: &'a str,
    pub args: Vec<String>,
    pub input: String,
    pub env: Vec<(&'static str, String)>,
    /// May change the project's clone.
    pub write: bool,
    pub extra: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Out(String),
    Err(String),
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

pub fn start(project: &Project, config: &Config, spec: Spec, limit: Duration) -> Result<Running> {
    let scratch = project.dir.join("tmp").join(format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&scratch)?;
    let work = project.work();
    let mut command = Command::new("bwrap");
    command.args(["--ro-bind", "/", "/", "--dev-bind", "/dev", "/dev"]);
    command.args(["--unshare-pid", "--proc", "/proc", "--die-with-parent"]);
    let mut open = vec![PathBuf::from("/tmp"), PathBuf::from("/run/user")];
    open.extend(writable(config)?);
    open.push(scratch.clone());
    open.extend(spec.extra);
    if spec.write {
        open.push(work.clone());
    }
    for path in &open {
        command.arg("--bind-try").arg(path).arg(path);
    }
    if !spec.write {
        // Also when a writable folder contains the clone, as /tmp can.
        command.arg("--ro-bind").arg(&work).arg(&work);
    }
    command.arg("--chdir").arg(&work);
    command.arg("--").arg(spec.program).args(&spec.args);
    command.env("TMPDIR", &scratch);
    command.envs(&config.environment).envs(spec.env);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("bwrap could not be started. Install bubblewrap.")?;
    let (sender, lines) = mpsc::channel();
    let mut readers = Vec::new();
    let mut stdin = child.stdin.take().context("no standard input")?;
    let input = spec.input;
    readers.push(std::thread::spawn(move || {
        // A program that exits without reading its input is not an error of ours.
        stdin.write_all(input.as_bytes()).ok();
    }));
    let out = sender.clone();
    let stdout = child.stdout.take().context("no standard output")?;
    readers.push(std::thread::spawn(move || read(stdout, &out, Line::Out)));
    let stderr = child.stderr.take().context("no standard error")?;
    readers.push(std::thread::spawn(move || read(stderr, &sender, Line::Err)));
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

/// Runs a short command outside the sandbox and returns its output.
pub fn capture(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program).args(args).current_dir(dir).output()?;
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
