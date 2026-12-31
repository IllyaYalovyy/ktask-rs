//! One agent turn: started, watched, repaired when its answer cannot be read, and recorded.
use crate::{
    agent::{Access, Provider, Report},
    db::{Db, NewStep, Task, now},
    files::{Config, Model, Project},
    process::{self, Line, Spec, Tick},
    prompt::{Rendered, Vars, render},
    shutdown,
    text::when,
};
use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use std::{
    cell::RefCell,
    fmt,
    fs::{File, OpenOptions, TryLockError},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

/// Work cannot go on until the owner does what the sentence says.
#[derive(Debug)]
pub struct Halt(pub String);

impl fmt::Display for Halt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Halt {}

/// What a turn answers.
pub trait Answer: DeserializeOwned {
    /// What its step is saved as, in the same write as the answer.
    fn state(&self) -> &'static str {
        "passed"
    }
}

pub enum End<T> {
    Answer {
        step: i64,
        answer: T,
    },
    /// The owner pressed Pause or Stop, or shuts ktask-mk4 down.
    Interrupted,
    /// The Lead needs the owner's decision first; the question is in the discussion.
    Blocked(String),
    /// The owner chose another model while this one refused work: ask again with that one.
    ModelChanged,
}

/// Why a step that waited for its provider stops waiting.
enum Waited {
    AskAgain,
    ModelChanged,
    Interrupted,
}

pub struct Ask<'a> {
    pub task: Option<&'a Task>,
    pub step: &'a str,
    pub kind: &'static str,
    /// The name in `models:` that `model` was found under.
    pub role: &'a str,
    pub model: &'a Model,
    pub session: Option<String>,
    pub prompt: Rendered,
    pub schema: &'static str,
    /// The part of the answer this turn fills. All Lead turns share one schema, because the
    /// provider rereads a whole session at full price when the schema changes.
    pub part: Option<&'static str>,
    pub workflow_hash: Option<&'a str>,
    /// The files a reviewer or the Lead's decision is given.
    pub tree: Option<&'a str>,
    /// Values for the follow-up prompts of a developer turn.
    pub vars: Vars,
}

#[derive(Clone, Copy)]
pub enum CrewKind {
    Runner,
    Reply,
    ManualDelivery,
}

pub struct Crew {
    pub project: Project,
    pub config: Config,
    pub db: Db,
    /// The runner stops when the owner presses Pause or Stop; a reply in the discussion does not.
    pub obeys: bool,
    /// The turns it has open, the outer one first: a developer's, and in it the Lead's answer.
    open: RefCell<Vec<i64>>,
    /// For a reply: locked while it can change something, see `engine::REPLY_WORKS`.
    pub reply_works: Option<File>,
}

/// A step's folder with everything it sent, received and showed.
pub struct Record {
    pub dir: PathBuf,
    log: File,
}

/// Takes this turn's part out of an answer and keeps what stands next to it.
fn read_answer<T: DeserializeOwned>(
    text: &str,
    part: Option<&str>,
) -> Result<(serde_json::Value, T)> {
    let mut value: serde_json::Value = serde_json::from_str(text)?;
    if let (Some(part), Some(all)) = (part, value.as_object_mut()) {
        let Some(serde_json::Value::Object(mut own)) = all.remove(part) else {
            bail!("`{part}` is missing");
        };
        own.extend(
            std::mem::take(all)
                .into_iter()
                .filter(|(name, _)| name.starts_with("memory_")),
        );
        value = own.into();
    }
    let parsed = T::deserialize(&value)?;
    Ok((value, parsed))
}

impl Record {
    pub fn log(&mut self, text: &str) -> Result<()> {
        if !text.trim().is_empty() {
            writeln!(self.log, "{}", text.trim_end())?;
        }
        Ok(())
    }
}

fn append(path: &Path, text: &str) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    Ok(writeln!(file, "{}", text.trim_end())?)
}

impl Crew {
    pub fn open(project: Project, kind: CrewKind) -> Result<Self> {
        let lock = project.dir.join(crate::engine::REPLY_WORKS);
        Ok(Self {
            obeys: matches!(kind, CrewKind::Runner),
            reply_works: matches!(kind, CrewKind::Reply)
                .then(|| File::create(lock))
                .transpose()?,
            open: RefCell::default(),
            config: project.config()?,
            db: Db::open(&project)?,
            project,
        })
    }

    pub fn record(&self, step: i64, task: Option<i64>, name: &str) -> Result<Record> {
        let owner = task.map_or("project".into(), |id| format!("task-{id}"));
        let relative = format!("{owner}/{step:05}-{name}");
        let dir = self.project.artifacts().join(&relative);
        std::fs::create_dir_all(&dir)?;
        self.db
            .conn
            .execute("UPDATE steps SET dir=?2 WHERE id=?1", (step, &relative))?;
        Ok(Record {
            log: OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("log.txt"))?,
            dir,
        })
    }

    /// Whether the owner wants this process to let go of its work: by Pause, Stop or a shutdown.
    pub fn interrupted(&self) -> Result<bool> {
        Ok(shutdown::asked(&self.project.home)
            || self.obeys && !self.db.meta("control")?.is_empty())
    }

    fn mailbox(&self, task: i64) -> PathBuf {
        self.project.dir.join(format!("mailbox/task-{task}"))
    }

    /// Where a developer leaves what the owner should look at.
    pub fn demo_dir(&self, task: i64) -> PathBuf {
        self.project.artifacts().join(format!("task-{task}/demo"))
    }

    /// The model for a role as the settings are now, so that a change counts from the next turn
    /// on. A role without a model of its own has that of its kind.
    pub fn model(&self, role: &str, kind: &str) -> Result<Model> {
        let models = self
            .project
            .home
            .project(&self.project.name)?
            .config()?
            .models;
        let model = models.get(role).or_else(|| models.get(kind));
        model
            .cloned()
            .with_context(|| format!("config.yaml has no model for {role}"))
    }

    pub fn turn<T: Answer>(&self, ask: Ask) -> Result<End<T>> {
        let step = self.begin(&ask)?;
        self.take(step, ask)
    }

    /// Opens the step of a turn, so that it can be seen before the model is asked.
    pub fn begin(&self, ask: &Ask) -> Result<i64> {
        self.db
            .remember_version(ask.prompt.hash(), ask.prompt.name(), ask.prompt.source())?;
        let step = self.db.start_step(&NewStep {
            by_reply: self.reply_works.is_some(),
            task: ask.task,
            step: ask.step,
            kind: ask.kind,
            model: Some(ask.model),
            workflow_hash: ask.workflow_hash,
            prompt: Some((ask.prompt.name(), ask.prompt.hash())),
            tree: ask.tree,
            ..NewStep::default()
        })?;
        self.open.borrow_mut().push(step);
        Ok(step)
    }

    /// Takes the turn of a step that `begin` opened. A turn that fails is over, also when the
    /// one that asked for it goes on.
    pub fn take<T: Answer>(&self, step: i64, ask: Ask) -> Result<End<T>> {
        let end = self.converse(step, ask);
        self.close(step);
        if let Err(error) = &end {
            self.db
                .end_open_step(step, "error", &format!("{error:#}"))?;
        }
        end
    }

    pub fn close(&self, step: i64) {
        self.open.borrow_mut().retain(|open| *open != step);
    }

    fn converse<T: Answer>(&self, step: i64, ask: Ask) -> Result<End<T>> {
        let provider = Provider::parse(&ask.model.provider)?;
        let developer = ask.kind == "developer";
        // Others wait for the operator's word, so it gets one quick try.
        let operator = ask.kind == "operator";
        let minutes = if operator {
            5
        } else {
            self.config.turn_timeout_minutes
        };
        let mut record = self.record(step, ask.task.map(|t| t.id), ask.step)?;
        let schema = self.project.read(&format!("schemas/{}.json", ask.schema))?;
        let schema: serde_json::Value = serde_json::from_str(&schema)?;
        let schema_file = record.dir.join("schema.json");
        std::fs::write(&schema_file, schema.to_string())?;
        let mut prompt = ask.prompt.clone();
        let mut session = ask.session.clone();
        let (mut errors, mut unreadable) = (0, 0);
        loop {
            append(&record.dir.join("prompt.md"), prompt.text())?;
            record.log(&format!("── {} · {}", prompt.name(), ask.model.label()))?;
            let mut extra = Vec::new();
            let mut env = Vec::new();
            if let (true, Some(task)) = (developer, ask.task) {
                let demo = self.demo_dir(task.id);
                std::fs::create_dir_all(&demo)?;
                let mailbox = self.mailbox(task.id);
                std::fs::create_dir_all(&mailbox)?;
                env.push(("KTASK_MK4_MAILBOX", mailbox.to_string_lossy().into_owned()));
                extra.extend([demo, mailbox]);
            }
            let spec = Spec {
                program: provider.program(),
                args: provider.args(
                    ask.model,
                    session.as_deref(),
                    match (developer, ask.schema) {
                        (true, _) => Access::Write,
                        (_, "telegram") => Access::PromptOnly,
                        _ => Access::Read,
                    },
                    &schema.to_string(),
                    &schema_file,
                ),
                input: prompt.text().to_owned(),
                env,
                write: developer,
                extra,
                one_stream: false,
            };
            let mut report = Report::new(provider);
            let limit = Duration::from_secs(minutes * 60);
            let mut running = process::start(&self.project, &self.config, spec, limit)?;
            let mut looked = std::time::Instant::now();
            let mut watch = self.watch();
            let mut watched = String::new();
            let reason = loop {
                let tick = running.tick()?;
                if let Tick::Line(line) = &tick {
                    self.read_line(step, &mut record, &mut report, line)?;
                }
                // A chatty agent never leaves a quiet moment, so look by the clock as well.
                if matches!(tick, Tick::Quiet) || looked.elapsed() > Duration::from_secs(1) {
                    looked = std::time::Instant::now();
                    if self.interrupted()? {
                        break Reason::Interrupted;
                    }
                    if let (true, Some(task)) = (developer, ask.task) {
                        if let Some(question) = self.answer_developer(task, &mut record)? {
                            break Reason::Blocked(question);
                        }
                        // Only a session that is known can go on with it.
                        if (session.is_some() || report.session.is_some())
                            && let Some(note) = self.note_for(task.id)?
                        {
                            break Reason::Note(note);
                        }
                    }
                    if let Some(command) = report.commands.first().filter(|_| !operator) {
                        if watched != command.id {
                            watched.clone_from(&command.id);
                            watch.restart();
                        }
                        let stuck =
                            self.stuck(ask.task, &mut watch, &running, command, &mut record)?;
                        if let Some(stuck) = stuck {
                            watch.restart();
                            let question = self.stop_command(
                                ask.task,
                                developer,
                                &running,
                                command,
                                &stuck,
                                &mut record,
                            )?;
                            if let Some(question) = question {
                                break Reason::Blocked(question);
                            }
                        }
                    }
                }
                match tick {
                    Tick::Exited(code) => break Reason::Exited(code),
                    Tick::TimedOut => break Reason::TimedOut,
                    Tick::Line(_) | Tick::Quiet => {}
                }
            };
            drop(running);
            if let Some(id) = &report.session {
                session = Some(id.clone());
            }
            self.count(step, &report)?;
            match reason {
                Reason::Interrupted => {
                    self.db
                        .end_step(step, "interrupted", "Interrupted by the owner.", None)?;
                    return Ok(End::Interrupted);
                }
                Reason::Blocked(question) => {
                    self.db.end_step(
                        step,
                        "interrupted",
                        "Waits for the owner's decision.",
                        None,
                    )?;
                    return Ok(End::Blocked(question));
                }
                Reason::Note(note) => {
                    record.log("── New information for the developer")?;
                    let mut vars = ask.vars.clone();
                    vars.insert("note", note);
                    prompt = render(&self.project, "developer-note", &vars)?;
                    continue;
                }
                Reason::TimedOut => {
                    report.fail(&format!("The turn took longer than {minutes} minutes."));
                }
                Reason::Exited(code) if !report.completed && report.error.is_empty() => {
                    let ended = format!("It ended early with exit code {code}");
                    report.fail(&match report.last_words.as_str() {
                        "" => format!("{ended}."),
                        words => format!("{ended}: {words}"),
                    });
                }
                Reason::Exited(_) => {}
            }
            if report.completed {
                let answer = report.answer.as_deref().unwrap_or_default();
                match read_answer::<T>(answer, ask.part) {
                    Ok((value, parsed)) => {
                        let answer = value.to_string();
                        std::fs::write(record.dir.join("answer.json"), &answer)?;
                        let sentence = value["sentence"].as_str().unwrap_or_default();
                        self.db
                            .end_step(step, parsed.state(), sentence, Some(&answer))?;
                        return Ok(End::Answer {
                            step,
                            answer: parsed,
                        });
                    }
                    Err(error) => {
                        unreadable += 1;
                        if unreadable <= 2 && session.is_some() {
                            record.log(&format!("── The answer could not be read: {error}"))?;
                            let vars = Vars::from([("problem", error.to_string())]);
                            prompt = render(&self.project, "fix-format", &vars)?;
                            continue;
                        }
                        report.fail(&format!("Its answer could not be read: {error}"));
                        errors = 3;
                    }
                }
            }
            if operator {
                let sentence = format!("{} failed: {}", ask.model.provider, report.error);
                self.db.end_step(step, "error", &sentence, None)?;
                bail!(sentence);
            }
            if let Some(until) = report.limited_until {
                match self.wait_for_limit(step, &ask, until)? {
                    Waited::AskAgain => {}
                    Waited::ModelChanged => {
                        let sentence = "The owner chose another model, which goes on.";
                        self.db.end_step(step, "interrupted", sentence, None)?;
                        return Ok(End::ModelChanged);
                    }
                    Waited::Interrupted => {
                        self.db
                            .end_step(step, "interrupted", "Interrupted by the owner.", None)?;
                        return Ok(End::Interrupted);
                    }
                }
            } else {
                errors += 1;
                let sentence = format!("{} failed: {}", ask.model.provider, report.error);
                record.log(&format!("── {sentence}"))?;
                if report.signed_out() {
                    self.db.end_step(step, "error", &sentence, None)?;
                    let fix = provider.sign_in();
                    // Run goes on with the queue, not with a reply in Discussion.
                    let then = match self.reply_works {
                        Some(_) => "",
                        None => ", then press Run",
                    };
                    return Err(Halt(format!(
                        "{} is signed out: {fix}{then}.",
                        ask.model.provider
                    ))
                    .into());
                }
                if errors > 2 {
                    self.db.end_step(step, "error", &sentence, None)?;
                    return Err(Halt(sentence).into());
                }
            }
            // Go on in the same session if there is one. A session that is gone starts anew.
            if report.session.is_none() {
                session = None;
            }
            prompt = match ask.task {
                Some(task) if developer && session.is_some() => {
                    // Waiting for a limit takes hours, in which much can be said.
                    let mut vars = ask.vars.clone();
                    self.tell_developer(task.id, &mut vars)?;
                    render(&self.project, "developer-resume", &vars)?
                }
                _ => ask.prompt.clone(),
            };
        }
    }

    fn read_line(
        &self,
        step: i64,
        record: &mut Record,
        report: &mut Report,
        line: &Line,
    ) -> Result<()> {
        match line {
            Line::Out(text) if !text.is_empty() => {
                append(&record.dir.join("output.jsonl"), text)?;
                let known = report.session.is_some();
                let shown = report.line(text);
                record.log(&shown)?;
                if let (false, Some(session)) = (known, &report.session) {
                    self.db.step_session(step, session)?;
                }
            }
            Line::Err(text) => {
                // Warnings are normal here; the text matters only if the turn fails.
                record.log(text)?;
                if !text.trim().is_empty() {
                    report.last_words = text.trim().to_owned();
                }
                if !report.completed
                    && report.error.is_empty()
                    && text.to_lowercase().contains("error")
                {
                    report.fail(text);
                }
            }
            Line::Out(_) => {}
        }
        Ok(())
    }

    fn count(&self, step: i64, report: &Report) -> Result<()> {
        if let Some(session) = report.session.as_ref().filter(|_| report.context > 0) {
            self.db
                .set_meta(&format!("context:{session}"), &report.context.to_string())?;
        }
        self.db.step_usage(step, &report.usage)
    }

    /// What a working developer has to hear and has not heard, which counts as told from now on.
    fn note_for(&self, task: i64) -> Result<Option<String>> {
        let mut statement = self
            .db
            .conn
            .prepare("SELECT id, body FROM notes WHERE task=?1 AND NOT delivered ORDER BY id")?;
        let notes = statement
            .query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
        let Some((last, _)) = notes.last() else {
            return Ok(None);
        };
        self.db.conn.execute(
            "UPDATE notes SET delivered=1 WHERE task=?1 AND id<=?2",
            [task, *last],
        )?;
        let bodies: Vec<String> = notes.into_iter().map(|(_, body)| body).collect();
        Ok(Some(bodies.join("\n\n")))
    }

    /// Answers the questions the developer asked with `ktask-mk4 ask`. Returns the question that only
    /// the owner can decide, if the Lead passed one on.
    fn answer_developer(&self, task: &Task, record: &mut Record) -> Result<Option<String>> {
        let Ok(entries) = std::fs::read_dir(self.mailbox(task.id)) else {
            return Ok(None);
        };
        for entry in entries.flatten() {
            let question_file = entry.path();
            if question_file.extension().is_none_or(|e| e != "question") {
                continue;
            }
            let answer_file = question_file.with_extension("answer");
            let question = std::fs::read_to_string(&question_file)?;
            record.log(&format!("── Question to the Lead: {question}"))?;
            let Some(answer) = self.lead_answer(task, "developer", &question)? else {
                return Ok(None); // Interrupted: the question is still there after Run.
            };
            record.log(&format!("── The Lead: {}", answer.answer))?;
            let temporary = question_file.with_extension("new");
            std::fs::write(&temporary, &answer.answer)?;
            std::fs::rename(temporary, answer_file)?;
            std::fs::remove_file(question_file)?;
            if answer.owner_question.is_some() {
                return Ok(answer.owner_question);
            }
        }
        Ok(None)
    }

    /// Waits until the provider accepts work again, the owner asks to check the limit now, or
    /// the owner chooses another model.
    fn wait_for_limit(&self, step: i64, ask: &Ask, until: i64) -> Result<Waited> {
        const RETRY: i64 = 15 * 60;
        let until = if until > now() {
            until + 30
        } else {
            now() + RETRY
        };
        let sentence = format!(
            "The {} limit is reached for {}. Checked {}, next check {}.",
            ask.model.provider,
            ask.model.model,
            when(now()),
            when(until)
        );
        self.db.event(ask.task.map(|t| t.id), &sentence)?;
        // What this turn was asked for waits with it.
        let open = self.open.borrow().clone();
        self.db.stop_clock(&open)?;
        self.db.hold_steps(&open, &sentence, Some(until))?;
        // Nothing changes until the wait is over, so an export need not wait for it.
        if let Some(lock) = &self.reply_works {
            lock.unlock()?;
        }
        let waited = self.until_accepted(step, ask);
        if let Some(lock) = &self.reply_works {
            lock.lock()?;
        }
        let waited = waited?;
        self.db.resume_steps(&open)?;
        self.db.start_clock(&open)?;
        Ok(waited)
    }

    fn until_accepted(&self, step: i64, ask: &Ask) -> Result<Waited> {
        loop {
            if self.interrupted()? {
                return Ok(Waited::Interrupted);
            }
            // Settings that cannot be read just now are no reason to stop waiting.
            let chosen = self.model(ask.role, ask.kind);
            if chosen.is_ok_and(|model| model.label() != ask.model.label()) {
                return Ok(Waited::ModelChanged);
            }
            if now() >= self.db.waits_until(step)? {
                return Ok(Waited::AskAgain);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Waits for the Lead's turn. One that waits for its provider keeps the turn, so whoever
    /// comes after it waits for the provider too. Returns false if the owner interrupted.
    pub fn wait_for_lead(&self, lock: &File) -> Result<bool> {
        let open = self.open.borrow().clone();
        let mut shown = None;
        let mut stopped = false;
        loop {
            let free = match lock.try_lock() {
                Ok(()) => true,
                Err(TryLockError::WouldBlock) => false,
                Err(TryLockError::Error(error)) => return Err(error.into()),
            };
            // Whatever the other one does with its turn, nothing happens here until it ends.
            if !stopped && !free {
                self.db.stop_clock(&open)?;
                stopped = true;
            }
            // Also when it is free: a shutdown ends the one that had the turn as well.
            if self.interrupted()? {
                return Ok(false);
            }
            if free {
                break;
            }
            let waits = self
                .db
                .query_steps(
                    "WHERE kind='lead' AND state='waiting' AND until IS NOT NULL ORDER BY id",
                    [],
                )?
                .pop()
                .map(|step| step.sentence);
            if waits != shown {
                match &waits {
                    // Without a time of its own: it goes on when the other one is done.
                    Some(sentence) => self.db.hold_steps(&open, sentence, None)?,
                    None => self.db.resume_steps(&open)?,
                }
                shown = waits;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.db.resume_steps(&open)?;
        self.db.start_clock(&open)?;
        Ok(true)
    }
}

enum Reason {
    Exited(i32),
    TimedOut,
    Interrupted,
    Note(String),
    Blocked(String),
}

/// `ktask-mk4 ask`, called by a developer inside its turn: leaves the question for the runner and
/// waits for the answer. Asking the same question again returns the answer it already has.
pub fn ask_from_inside(question: &str) -> Result<String> {
    let mailbox = PathBuf::from(
        std::env::var_os("KTASK_MK4_MAILBOX")
            .context("`ktask-mk4 ask` works only inside a developer's turn.")?,
    );
    let file = mailbox.join(crate::files::hash(question));
    let answer = file.with_extension("answer");
    if !answer.exists() && !file.with_extension("question").exists() {
        let temporary = file.with_extension("draft");
        std::fs::write(&temporary, question)?;
        std::fs::rename(temporary, file.with_extension("question"))?;
    }
    while !answer.exists() {
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(std::fs::read_to_string(answer)?)
}
