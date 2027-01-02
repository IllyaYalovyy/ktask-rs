//! Ends every ktask-mk4 process of one state folder. Each process leaves a record of itself there
//! and looks, wherever it waits, whether it is asked to end.
use crate::{cli, db::Db, engine, files::Home, process::end_gently, watch};
use anyhow::{Context, Result, bail};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    fs::{File, TryLockError},
    path::PathBuf,
    process::{self, Child, ExitStatus},
    time::{Duration, Instant},
};

/// A commit or a push that has begun is not cut off, so a runner may need a while.
const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum Kind {
    Telegram,
    Screen,
    Runner,
    Reply,
    Editor,
    /// `add`, which changes nothing before it has all of its input.
    Add,
    Export,
    Import,
    /// Any other command that changes something.
    Change,
    /// A command that only shows something. Nothing is lost when it is cut off.
    Look,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Telegram => "the Telegram operator",
            Self::Screen => "an open screen",
            Self::Runner => "the runner",
            Self::Reply => "a reply of the Lead",
            Self::Editor => "an open editor",
            Self::Add => "an `add` that had no task yet",
            Self::Export => "an export",
            Self::Import => "an import",
            Self::Change => "a command that had not finished",
            Self::Look => "a command that was still printing",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Record {
    kind: Kind,
    /// None for a screen that belongs to no single project.
    project: Option<String>,
    pid: u32,
    /// Another process can get the same number later, but not the same start.
    started: f64,
}

impl Record {
    fn lives(&self) -> bool {
        watch::lives(self.pid as i32, self.started)
    }

    fn project(&self) -> &str {
        self.project.as_deref().unwrap_or("all projects")
    }
}

/// Nothing starts while a shutdown goes on.
#[derive(Debug)]
pub struct Refused;

impl Refused {
    /// How a process that was refused tells the one that started it.
    pub const CODE: u8 = 75;
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "ktask-mk4 is being shut down, so nothing was started. Try again when that is done.",
        )
    }
}
impl std::error::Error for Refused {}

fn folder(home: &Home) -> PathBuf {
    home.0.join("processes")
}

fn record(home: &Home, pid: u32) -> PathBuf {
    folder(home).join(format!("{pid}.json"))
}

fn request(home: &Home, pid: u32) -> PathBuf {
    folder(home).join(format!("{pid}.end"))
}

/// Held by a shutdown until everything has ended, and for a moment by whoever starts.
fn gate(home: &Home) -> Result<File> {
    Ok(File::create(home.0.join("shutdown.lock"))?)
}

/// The record of this process. It has to outlive everything that a shutdown waits for.
pub struct Entry {
    home: Home,
    record: Record,
}

impl Entry {
    pub fn new(home: &Home, kind: Kind, project: Option<&str>) -> Result<Self> {
        let gate = gate(home)?;
        match gate.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Refused.into()),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let pid = process::id();
        let mut entry = Self {
            home: home.clone(),
            record: Record {
                kind,
                project: None,
                pid,
                started: watch::started(pid as i32).context("/proc cannot be read")?,
            },
        };
        fs::create_dir_all(folder(home))?;
        // Left by a process that was killed and had the same number.
        fs::remove_file(request(home, pid)).ok();
        entry.about(project)?;
        Ok(entry)
    }

    /// Names the project the process works on now.
    pub fn about(&mut self, project: Option<&str>) -> Result<()> {
        self.record.project = project.map(str::to_owned);
        let file = record(&self.home, self.record.pid);
        let new = file.with_extension("new");
        fs::write(&new, serde_json::to_string(&self.record)?)?;
        Ok(fs::rename(new, file)?)
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        forget(&self.home, self.record.pid);
    }
}

fn forget(home: &Home, pid: u32) {
    fs::remove_file(record(home, pid)).ok();
    fs::remove_file(request(home, pid)).ok();
}

/// Whether the process has left its record.
pub fn knows(home: &Home, pid: u32) -> bool {
    record(home, pid).exists()
}

/// Whether this process has to end.
pub fn asked(home: &Home) -> bool {
    request(home, process::id()).exists()
}

/// Waits for what `look` finds. Fails when this process has to end before that.
pub fn wait_until<T>(home: &Home, mut look: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    loop {
        if let Some(found) = look()? {
            return Ok(found);
        }
        if asked(home) {
            bail!("ktask-mk4 was shut down before this had finished.");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until a program has ended, and ends it when this process has to end.
pub fn wait_for(home: &Home, child: &mut Child) -> Result<ExitStatus> {
    let ended = wait_until(home, || Ok(child.try_wait()?));
    if ended.is_err() {
        end_gently(child)?;
    }
    ended
}

/// The processes that live, from their records. Those of killed ones are removed.
fn recorded(home: &Home) -> Result<Vec<Record>> {
    let mut found = Vec::new();
    fs::create_dir_all(folder(home))?;
    for entry in fs::read_dir(folder(home))? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        // It may have ended just now.
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        match serde_json::from_str::<Record>(&text) {
            Ok(record) if record.lives() => found.push(record),
            Ok(record) => forget(home, record.pid),
            // Cut short when the computer went off.
            Err(_) => fs::remove_file(&path)?,
        }
    }
    Ok(found)
}

/// What the owner reads once a process has ended.
fn report(home: &Home, process: &Record) -> String {
    let name = process.project();
    let dir = home.0.join("projects").join(name);
    let mut what = format!("ended {}.", process.kind.name());
    match process.kind {
        Kind::Runner => {
            let now = home.project(name).and_then(|project| {
                let db = Db::open(&project)?;
                cli::situation(&project, &db, &engine::runner(&project, &db)?)
            });
            what = now.unwrap_or_else(|error| format!("{what} Its work is kept. {error:#}"));
        }
        Kind::Import if dir.exists() => what = "the import had finished.".into(),
        Kind::Import => what.push_str(" Nothing was added."),
        Kind::Editor => {
            let prefix = format!(".edit-{}", process.pid);
            let files = fs::read_dir(&dir).into_iter().flatten().flatten();
            let kept = files.filter(|f| f.file_name().to_string_lossy().starts_with(&prefix));
            for file in kept {
                what.push_str(&format!(" Its text is in {}.", file.path().display()));
            }
        }
        _ => {}
    }
    format!("{name}: {what}")
}

/// Stop only the background bot when the owner disconnects Telegram.
pub fn disconnect_telegram(home: &Home) -> Result<()> {
    for process in recorded(home)?
        .into_iter()
        .filter(|r| r.kind == Kind::Telegram)
    {
        fs::write(request(home, process.pid), "")?;
        let deadline = Instant::now() + PATIENCE;
        wait_until(home, || {
            if Instant::now() >= deadline {
                bail!("The Telegram operator is still stopping.");
            }
            Ok((!process.lives()).then_some(()))
        })?;
    }
    Ok(())
}

/// Pauses the work in all projects and ends every process. Returns once all have ended.
pub fn all(home: &Home) -> Result<()> {
    // From here on nothing starts, so the records are complete.
    let gate = gate(home)?;
    gate.lock()?;
    let mut asked = recorded(home)?;
    for process in &asked {
        if process.kind == Kind::Look {
            kill(Pid::from_raw(process.pid as i32), Signal::SIGTERM).ok();
        } else {
            fs::write(request(home, process.pid), "")?;
        }
    }
    let deadline = Instant::now() + PATIENCE;
    while asked.iter().any(Record::lives) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    asked.sort_by(|a, b| a.project().cmp(b.project()));
    let (left, ended): (Vec<_>, Vec<_>) = asked.into_iter().partition(Record::lives);
    for process in &ended {
        println!("{}", report(home, process));
    }
    if !left.is_empty() {
        let names = left.iter().map(|process| {
            let (project, kind) = (process.project(), process.kind.name());
            format!("{project}: {kind} (process {})", process.pid)
        });
        bail!(
            "Not everything has ended after {} seconds:\n  {}\nIt is still asked to end and may only need more time. Run `ktask-mk4 shutdown` again to wait for it.",
            PATIENCE.as_secs(),
            names.collect::<Vec<_>>().join("\n  ")
        );
    }
    println!(
        "{}",
        if ended.is_empty() {
            "Nothing was running."
        } else {
            "Everything has ended. `ktask-mk4 run` continues a project."
        }
    );
    Ok(())
}
