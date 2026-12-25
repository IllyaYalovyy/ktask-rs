//! The Lead works for the whole project. What it knows lives in the project memory, a file the
//! owner can edit, and in one provider session that goes on from task to task.
use crate::{
    attempt::Attempt,
    cli,
    db::{Db, Message, Summary, Task},
    engine,
    files::Project,
    prompt::{Vars, render},
    review::Label,
    text::{self, or_none},
    turn::{Ask, Crew, End},
    workflow::Check,
};
use anyhow::Result;
use rusqlite::{Transaction, TransactionBehavior};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    fs::File,
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(Deserialize)]
pub struct Memory {
    pub memory_add: Vec<Entry>,
    pub memory_remove: Vec<String>,
}

#[derive(Deserialize)]
pub struct Entry {
    pub section: String,
    pub text: String,
}

#[derive(Deserialize)]
pub struct FollowUp {
    pub title: String,
    pub why: String,
    pub who: String,
    pub if_skipped: String,
    pub advice: String,
    pub technical: String,
    pub complexity: String,
    pub caused_by_task: bool,
}

#[derive(Deserialize)]
pub struct Design {
    pub design: String,
    pub complexity: Option<String>,
    pub owner_question: Option<String>,
}

#[derive(Deserialize)]
pub struct Help {
    pub plan: String,
}

#[derive(Deserialize)]
pub struct Final {
    pub action: String,
    pub sentence: String,
    pub summary: Option<String>,
    pub replacement: Option<FollowUp>,
}

#[derive(Deserialize)]
pub struct Report {
    pub summary: String,
    pub follow_ups: Vec<FollowUp>,
    pub edge_cases: Vec<FollowUp>,
    pub known_limits: Vec<String>,
}

#[derive(Deserialize)]
pub struct Answer {
    pub answer: String,
    pub owner_question: Option<String>,
}

#[derive(Deserialize)]
struct Reply {
    reply: String,
    tell_developer: bool,
    note: Option<String>,
    unblock: bool,
    tasks: Vec<Wanted>,
    start: Vec<Start>,
}

/// Work the owner asked for in Discussion.
#[derive(Deserialize)]
struct Wanted {
    title: String,
    goal: String,
    complexity: String,
    /// Another project that the work is for.
    project: Option<String>,
}

/// An item in Incoming that the owner asked for in Discussion.
#[derive(Deserialize)]
struct Start {
    id: i64,
    /// Another project in whose Incoming it waits.
    project: Option<String>,
    /// What the owner wants of it that it does not say, as a part of its goal.
    condition: Option<String>,
}

#[derive(Deserialize)]
struct Groom {
    items: Vec<GroomItem>,
}

#[derive(Deserialize)]
struct GroomItem {
    id: i64,
    action: String,
    reason: String,
}

#[derive(Deserialize)]
struct WithMemory<T> {
    #[serde(flatten)]
    answer: T,
    #[serde(flatten)]
    memory: Memory,
}

impl<T: DeserializeOwned> crate::turn::Answer for WithMemory<T> {}

/// The oldest generation of follow-ups that the Lead may put into the queue by itself, and only
/// those for a fault that the task left in its own result. Older problems, improvements, edge
/// cases and follow-ups of follow-ups wait for the owner, so the factory cannot feed itself.
const LEAD_MAY_PROMOTE: i64 = 1;
/// Edge cases the Lead recommends are not counted, since only the owner can take them up.
const FOLLOW_UPS_PER_TASK: i64 = 2;
/// Rejected suggestions and known limits listed in a prompt; older ones are in a file the
/// prompt names.
const LISTED_SHOWN: usize = 40;

pub const EMPTY_MEMORY: &str = "# Project memory

The Lead keeps this and reads it on every turn. Edit it freely.

## Direction

## Decisions

## Supported use

## Conventions

## Lessons

## Suggestions
";

impl Crew {
    /// One turn of the Lead. Turns take place one after another, whoever asks for them.
    pub fn lead<T: DeserializeOwned>(
        &self,
        task: Option<&Task>,
        step: &str,
        prompt: &str,
        part: &'static str,
        vars: Vars,
        workflow_hash: Option<&str>,
    ) -> Result<End<T>> {
        self.lead_on(task, step, prompt, part, vars, workflow_hash, None)
    }

    /// A turn of the Lead about the files `tree`, which its step keeps.
    #[allow(clippy::too_many_arguments)]
    pub fn lead_on<T: DeserializeOwned>(
        &self,
        task: Option<&Task>,
        step: &str,
        prompt: &str,
        part: &'static str,
        vars: Vars,
        workflow_hash: Option<&str>,
        tree: Option<&str>,
    ) -> Result<End<T>> {
        loop {
            let model = self.model("lead", "lead")?;
            let mut ask = Ask {
                task,
                step,
                kind: "lead",
                role: "lead",
                model: &model,
                session: None,
                prompt: render(&self.project, prompt, &vars)?,
                schema: "lead",
                part: Some(part),
                workflow_hash,
                tree,
                vars: vars.clone(),
            };
            let opened = self.begin(&ask)?;
            let lock = File::create(self.project.dir.join("lead.lock"))?;
            if !self.wait_for_lead(&lock)? {
                self.close(opened);
                self.db
                    .end_step(opened, "interrupted", "Interrupted by the owner.", None)?;
                return Ok(End::Interrupted);
            }
            let label = model.label();
            let kept = self.db.meta("lead_session")?;
            // "session turns label", written below.
            let mut parts = kept.splitn(3, ' ');
            let (id, turns) = (
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or("0"),
            );
            let turns: i64 = turns.parse().unwrap_or(0);
            let context: i64 = self.db.meta(&format!("context:{id}"))?.parse().unwrap_or(0);
            // A provider that does not say how full the session is gets a fixed number of turns.
            let full = context > self.config.lead_session_tokens || (context == 0 && turns >= 12);
            let goes_on = !id.is_empty() && parts.next() == Some(&label) && !full;
            ask.session = goes_on.then(|| id.to_owned());
            let (step, answer) = match self.take::<WithMemory<T>>(opened, ask)? {
                End::Answer { step, answer } => (step, answer),
                End::Interrupted => return Ok(End::Interrupted),
                End::Blocked(question) => return Ok(End::Blocked(question)),
                End::ModelChanged => continue,
            };
            let session: Option<String> =
                self.db
                    .conn
                    .query_row("SELECT session FROM steps WHERE id=?1", [step], |r| {
                        r.get(0)
                    })?;
            if let Some(session) = session {
                let turns = if session == id { turns + 1 } else { 1 };
                self.db
                    .set_meta("lead_session", &format!("{session} {turns} {label}"))?;
            }
            self.remember(&answer.memory)?;
            return Ok(End::Answer {
                step,
                answer: answer.answer,
            });
        }
    }

    pub fn memory(&self) -> Result<String> {
        self.project.read("memory.md")
    }

    fn remember(&self, change: &Memory) -> Result<()> {
        if change.memory_add.is_empty() && change.memory_remove.is_empty() {
            return Ok(());
        }
        // Read again: the owner may have edited the file during the turn.
        let before = self.memory()?;
        let after = change.apply(&before);
        if after == before {
            return Ok(());
        }
        for text in [&before, &after] {
            self.db
                .remember_version(&crate::files::hash(text), "memory", text)?;
        }
        self.project.write("memory.md", &after, true, None)?;
        for entry in &change.memory_add {
            self.db
                .event(None, &format!("The Lead will remember: {}", entry.text))?;
        }
        Ok(())
    }

    /// The values every prompt about a task can use.
    pub fn vars(&self, task: Option<&Task>) -> Result<Vars> {
        let (rejected, rejected_all) = self.rejected()?;
        let (limits, limits_all) = self.limits()?;
        let memory = self.memory()?;
        let mut vars = Vars::from([
            ("memory", memory.clone()),
            ("suggestions", or_none(section(&memory, SUGGESTIONS))),
            ("full_check", self.command(Check::Full)?.unwrap_or_default()),
            ("protected", self.project.settings.protected.join(", ")),
            ("history", self.delivered()?),
            (
                "queue",
                or_none(list(&self.db, &self.db.queue()?)?.join("\n")),
            ),
            (
                "incoming",
                or_none(list(&self.db, &self.db.incoming()?)?.join("\n")),
            ),
            ("rejected", rejected),
            ("rejected_all", rejected_all),
            ("limits", limits),
            ("limits_all", limits_all),
            ("task", String::new()),
            ("state", String::new()),
            ("task_id", String::new()),
            ("title", String::new()),
            ("owner_asked", String::new()),
            ("owner_thread", String::new()),
            ("owner_messages", String::new()),
            ("owner_messages_since", String::new()),
            ("lead_notes", String::new()),
        ]);
        if let Some(task) = task {
            self.said(task.id, &mut vars)?;
            vars.insert("task", text::brief(task));
            vars.insert("state", format!("{}. {}", task.state, task.sentence));
            vars.insert("task_id", task.id.to_string());
            vars.insert("title", task.title.clone());
            vars.insert("guidance", task.guidance.clone());
            vars.insert("design", task.design.clone());
            vars.insert("round", task.round.to_string());
            vars.insert(
                "demo_dir",
                self.demo_dir(task.id).to_string_lossy().into_owned(),
            );
            let program = std::env::current_exe()?;
            vars.insert("ask_command", format!("{} ask", program.display()));
        }
        Ok(vars)
    }

    /// What the owner said about a task and what the Lead told its developer, as it is now.
    fn said(&self, task: i64, vars: &mut Vars) -> Result<()> {
        let said = self
            .db
            .messages("t.task = ?1 AND m.author = 'owner'", task)?;
        // What the owner asked for in earlier messages is in the summaries of the topics.
        let topics = self.summaries("t.task = ?1", task)?;
        vars.insert("owner_thread", merged(&topics, &said).0);
        let topics = legacy_summaries(&topics, &said);
        vars.insert("owner_asked", joined(&topics, |t| &t.asked));
        vars.insert(
            "owner_messages_since",
            text::conversation(&since(&topics, &said)),
        );
        vars.insert("owner_messages", text::conversation(&said));
        let mut statement = self
            .db
            .conn
            .prepare("SELECT lead FROM notes WHERE task=?1 AND lead <> '' ORDER BY id")?;
        let notes = statement
            .query_map([task], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        vars.insert("lead_notes", notes.join("\n\n"));
        Ok(())
    }

    /// Brings `vars` up to date for a prompt that a developer's turn begins or goes on with. The
    /// notes are marked first: one that comes meanwhile is told again rather than never.
    pub fn tell_developer(&self, task: i64, vars: &mut Vars) -> Result<()> {
        self.db
            .conn
            .execute("UPDATE notes SET delivered=1 WHERE task=?1", [task])?;
        self.said(task, vars)
    }

    /// Saved summaries are used unless the owner has turned them off.
    fn summaries(&self, topics: &str, value: i64) -> Result<Vec<Summary>> {
        if self.summarize_after()? == 0 {
            return Ok(Vec::new());
        }
        let mut usable = self.db.summaries(topics, value)?;
        usable.retain(|t| t.upto > 0);
        Ok(usable)
    }

    fn delivered(&self) -> Result<String> {
        let lines: Vec<String> = self
            .db
            .history()?
            .iter()
            .filter(|t| t.state == "done")
            .take(25)
            .map(|t| {
                let verdict = if t.verdict == "rejected" {
                    " (the owner rejected the result)"
                } else {
                    ""
                };
                format!("- #{} {}: {}{verdict}", t.id, t.title, t.sentence)
            })
            .collect();
        Ok(or_none(lines.join("\n")))
    }

    /// The suggestions the owner rejected before, newest first: the newest as title and reason,
    /// and the file that holds every one of them with what it said about the case, so that the
    /// Lead can tell whether a new item is the same case. The prompt stays short however much a
    /// case said.
    fn rejected(&self) -> Result<(String, String)> {
        let decided: Vec<Task> = self
            .db
            .history()?
            .into_iter()
            .filter(|t| {
                t.state == "canceled"
                    && matches!(t.owner_decision.as_deref(), Some("new" | "learned"))
            })
            .collect();
        if decided.is_empty() {
            return Ok((or_none(String::new()), String::new()));
        }
        let shown: Vec<String> = decided
            .iter()
            .take(LISTED_SHOWN)
            .map(|t| format!("- {}", reasoned(t)))
            .collect();
        let everything: Vec<String> = decided
            .iter()
            .map(|t| format!("- {}", described(t)))
            .collect();
        let file = self.write_list("rejected.md", &everything)?;
        Ok((shown.join("\n"), file))
    }

    /// The known limits that delivered tasks left, newest first, and the file that holds all of
    /// them when there are more than a prompt shows.
    fn limits(&self) -> Result<(String, String)> {
        let lines = self
            .db
            .history()?
            .iter()
            .filter(|t| t.state == "done")
            .flat_map(|t| t.limits.lines().map(move |l| format!("- #{}: {l}", t.id)))
            .collect();
        self.shortened(lines, "limits.md")
    }

    /// The newest lines, and the file in the project's state folder that holds all of them when
    /// there are more than a prompt shows. The prompt stays short however long the project runs,
    /// and the agent can still search every earlier line.
    fn shortened(&self, lines: Vec<String>, name: &str) -> Result<(String, String)> {
        if lines.len() <= LISTED_SHOWN {
            return Ok((or_none(lines.join("\n")), String::new()));
        }
        let file = self.write_list(name, &lines)?;
        Ok((lines[..LISTED_SHOWN].join("\n"), file))
    }

    /// Writes the lines to a file in the project's state folder, and gives its path.
    fn write_list(&self, name: &str, lines: &[String]) -> Result<String> {
        let file = self.project.dir.join(name);
        // Each writer its own draft: the runner and a Discussion reply can build prompts at once.
        static DRAFTS: AtomicUsize = AtomicUsize::new(0);
        let draft = DRAFTS.fetch_add(1, Ordering::Relaxed);
        let temporary = file.with_extension(format!("{}-{draft}", std::process::id()));
        std::fs::write(&temporary, lines.join("\n") + "\n")?;
        std::fs::rename(&temporary, &file)?;
        Ok(file.to_string_lossy().into_owned())
    }

    /// Keeps the rare faults the Lead left in a delivered result with that task, one line each:
    /// a line break inside an entry becomes a space, so its cause and its reason stay together.
    /// An entry left blank says nothing and is not kept.
    pub fn keep_limits(&self, task: &Task, limits: &[String]) -> Result<()> {
        let lines: Vec<String> = limits
            .iter()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|l| !l.is_empty())
            .collect();
        self.db.set(task.id, "limits", lines.join("\n"))
    }

    /// Puts a follow-up into Incoming, if it tells the owner why it matters. An edge case is a
    /// fault that ordinary use does not reach.
    /// `step` is the Lead's step whose answer holds the item.
    pub fn file_follow_up(
        &self,
        task: &Task,
        step: i64,
        item: &FollowUp,
        edge_case: bool,
    ) -> Result<()> {
        if [&item.title, &item.why, &item.who, &item.if_skipped]
            .iter()
            .any(|text| text.trim().is_empty())
        {
            return Ok(());
        }
        let filed: i64 = self.db.conn.query_row(
            "SELECT count(*) FROM tasks WHERE source_task=?1 AND source='lead' AND NOT edge_case",
            [task.id],
            |r| r.get(0),
        )?;
        if !edge_case && filed >= FOLLOW_UPS_PER_TASK {
            return Ok(());
        }
        let id = self.db.add(&Task {
            title: item.title.clone(),
            why: item.why.clone(),
            who: item.who.clone(),
            if_skipped: item.if_skipped.clone(),
            advice: item.advice.clone(),
            details: item.technical.clone(),
            complexity: item.complexity.clone(),
            workflow: task.workflow.clone(),
            state: "incoming".into(),
            source: "lead".into(),
            generation: task.generation + 1,
            source_task: Some(task.id),
            suggested_in: Some(step),
            fault: item.caused_by_task,
            edge_case,
            ..Task::default()
        })?;
        self.db
            .event(Some(id), &format!("#{id} is in Incoming: {}", item.title))
    }

    /// Answers a question of the developer or the operator during a task, and keeps both in the
    /// task's discussion. `None` means that the owner interrupted.
    pub fn lead_answer(&self, task: &Task, from: &str, question: &str) -> Result<Option<Answer>> {
        let topic = self.db.topic_for(Some(task.id))?;
        let mut vars = self.vars(Some(task))?;
        let before = self.db.messages("t.task = ?1", task.id)?;
        let topics = self.summaries("t.task = ?1", task.id)?;
        discussion(&mut vars, &topics, &before);
        vars.insert("question", question.to_owned());
        let End::Answer { answer, .. } =
            self.lead::<Answer>(Some(task), "answer", "lead-answer", "answer", vars, None)?
        else {
            return Ok(None);
        };
        self.db.post(topic, from, question)?;
        self.db.post(topic, "lead", &answer.answer)?;
        self.summarize(topic)?;
        Ok(Some(answer))
    }

    /// Asks the owner in the task's discussion and parks the task.
    pub fn ask_owner(&self, task: i64, question: &str) -> Result<()> {
        let topic = self.db.topic_for(Some(task))?;
        self.db.post(topic, "lead", question)?;
        self.db
            .transition(task, "blocked", &format!("The Lead asks: {question}"))
    }

    /// Replies to everything the owner wrote since the Lead last looked.
    pub fn reply_to_owner(&self) -> Result<()> {
        // Two messages sent quickly start two replies; the second one must see what the first
        // has answered.
        let lock = File::create(self.project.dir.join("reply.lock"))?;
        lock.lock()?;
        if let Some(lock) = &self.reply_works {
            lock.lock()?;
        }
        // This try decides whether there is a failure to tell.
        self.db.set_meta(crate::engine::REPLY_FAILED, "")?;
        // Only one replies at a time, so what is still open is of one that is gone.
        self.db.end_abandoned(true)?;
        loop {
            if self.interrupted()? {
                return Ok(());
            }
            let Some(first) = self
                .db
                .messages("NOT m.answered AND m.id > ?1", 0)?
                .into_iter()
                .next()
            else {
                return Ok(());
            };
            self.project.folder()?;
            let new = self
                .db
                .messages("NOT m.answered AND m.topic = ?1", first.topic)?;
            let before = self
                .db
                .messages("m.answered AND m.topic = ?1", first.topic)?;
            let summary = self.summaries("t.id = ?1", first.topic)?;
            let task_id: Option<i64> = self.db.conn.query_row(
                "SELECT task FROM topics WHERE id=?1",
                [first.topic],
                |r| r.get(0),
            )?;
            let task = task_id.map(|id| self.db.task(id)).transpose()?;
            let mut vars = self.vars(task.as_ref())?;
            discussion(&mut vars, &summary, &before);
            let words = text::conversation(&new);
            vars.insert("message", words.clone());
            let (others, others_tasks) = self.other_projects()?;
            vars.insert("other_projects", others);
            vars.insert("other_projects_tasks", others_tasks);
            let End::Answer { answer, .. } =
                self.lead::<Reply>(task.as_ref(), "reply", "lead-reply", "reply", vars, None)?
            else {
                return Ok(());
            };
            // In one write: whoever sees the reply finds what it does.
            let conn = &self.db.conn;
            let change = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let mut stand = true;
            for message in &new {
                stand &= conn.execute(
                    "UPDATE messages SET answered=1 WHERE id=?1 AND body=?2",
                    (message.id, &message.body),
                )? == 1;
            }
            if !stand {
                // The owner took back or changed what this answers: nothing of it counts, and
                // what is left is answered anew.
                continue;
            }
            let before = task;
            let task = task_id.map(|id| self.db.task(id)).transpose()?;
            let closed = |task: &Option<Task>| task.as_ref().is_some_and(Task::closed);
            let nobody_to_tell = answer.tell_developer && closed(&task);
            if nobody_to_tell && !closed(&before) {
                // The task ended during the turn, so its developer cannot be told any more. The
                // Lead decides anew what becomes of the owner's words.
                continue;
            }
            let mut reply = vec![answer.reply.trim().to_owned()];
            let mut added = self.add_wanted(&answer.tasks)?;
            added.extend(self.start_wanted(&answer.start)?);
            if let Some(task) = task.as_ref().filter(|_| nobody_to_tell && added.is_empty()) {
                reply.push(format!(
                    "Nobody works on #{} any more, so nothing was passed on. If something should still change, ask for a new task.",
                    task.id
                ));
            }
            reply.extend(added);
            self.db.post(first.topic, "lead", &reply.join("\n\n"))?;
            if let Some(task) = task {
                if answer.tell_developer && !task.closed() {
                    let added = answer.note.filter(|n| !n.trim().is_empty());
                    let added = added.map_or(String::new(), |note| {
                        format!("[lead · {}]\n{note}", text::when(crate::db::now()))
                    });
                    conn.execute(
                        "INSERT INTO notes (task, body, lead) VALUES (?1, ?2, ?3)",
                        (task.id, format!("{words}\n\n{added}").trim_end(), &added),
                    )?;
                    let note = conn.last_insert_rowid();
                    for message in &new {
                        conn.execute(
                            "UPDATE messages SET note=?2 WHERE id=?1",
                            [message.id, note],
                        )?;
                    }
                }
                if answer.unblock && task.state == "blocked" {
                    self.db
                        .transition(task.id, "ready", "The owner answered.")?;
                }
            }
            change.commit()?;
            // The reply and what it does come first: they never wait for the summary.
            self.summarize(first.topic)?;
        }
    }

    /// Puts the work that the owner asked for into the queue as theirs. Gives a line on each task
    /// for the owner, with its number.
    fn add_wanted(&self, wanted: &[Wanted]) -> Result<Vec<String>> {
        let mut lines = Vec::new();
        for item in wanted {
            let title = item.title.split_whitespace().collect::<Vec<_>>().join(" ");
            if title.is_empty() {
                continue;
            }
            let add = |project: &Project, db: &Db| {
                let task = Task {
                    title: title.clone(),
                    goal: item.goal.clone(),
                    complexity: item.complexity.clone(),
                    ..cli::new_task(project)?
                };
                cli::add_task(project, db, &task)
            };
            lines.push(match self.other(item.project.as_deref()) {
                None => {
                    let id = add(&self.project, &self.db)?;
                    format!("Added to the queue: #{id} {title}")
                }
                // Its database cannot share this write. The caller has made sure that the reply
                // stands, and a problem there is told in it.
                Some(name) => {
                    let there = self.project.home.project(name);
                    match there.and_then(|project| add(&project, &Db::open(&project)?)) {
                        Ok(id) => format!("Added to the queue of {name}: #{id} {title}"),
                        Err(error) => format!("Not added to {name}: {title}. {error:#}"),
                    }
                }
            });
        }
        Ok(lines)
    }

    /// Takes up the items in Incoming that the owner asked for. Gives a line on each for the
    /// owner.
    fn start_wanted(&self, wanted: &[Start]) -> Result<Vec<String>> {
        let mut lines = Vec::new();
        for item in wanted {
            lines.push(match self.other(item.project.as_deref()) {
                None => start(&self.db, item, "the queue")?,
                // As for a new task there: its own write, and a problem is told in the reply.
                Some(name) => {
                    let there = || {
                        let db = Db::open(&self.project.home.project(name)?)?;
                        let change =
                            Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
                        let line = start(&db, item, &format!("the queue of {name}"))?;
                        change.commit()?;
                        Ok::<_, anyhow::Error>(line)
                    };
                    there().unwrap_or_else(|error| {
                        format!("Not started in {name}: #{}. {error:#}", item.id)
                    })
                }
            });
        }
        // Only now: what an item needs may have started in this same reply.
        for (item, line) in wanted.iter().zip(&mut lines) {
            let look = |project: &Project, db: &Db| {
                let runner = engine::runner(project, db)?;
                cli::waits_for(db, item.id, &runner, db.runner_waits()?.is_some())
            };
            let waits = match self.other(item.project.as_deref()) {
                None => look(&self.project, &self.db),
                Some(name) => (self.project.home.project(name))
                    .and_then(|project| look(&project, &Db::open(&project)?)),
            };
            // An item that could not be read has told so in its line.
            if let Ok(Some(what)) = waits {
                *line = format!("{} It waits for {what}.", text::ended(line));
            }
        }
        Ok(lines)
    }

    /// The project that an answer names, if it is not this one.
    fn other<'a>(&self, name: Option<&'a str>) -> Option<&'a str> {
        name.map(str::trim)
            .filter(|name| !name.is_empty() && *name != self.project.name)
    }

    /// The other projects, one per line, and the file that lists what is open in them. Both are
    /// empty when there is no other project.
    fn other_projects(&self) -> Result<(String, String)> {
        let (mut names, mut tasks) = (Vec::new(), Vec::new());
        for project in self.project.home.projects()?.usable {
            if project.name == self.project.name {
                continue;
            }
            let name = &project.name;
            names.push(format!("- {name}: {}", project.settings.root.display()));
            let open = Db::open(&project).and_then(|db| {
                let queue = list(&db, &db.queue()?)?;
                Ok((queue, list(&db, &db.incoming()?)?))
            });
            match open {
                Ok((queue, incoming)) => {
                    for (place, lines) in [("queue", queue), ("Incoming", incoming)] {
                        let there = |line: &String| {
                            format!("- {name}, {place}: {}", line.trim_start_matches("- "))
                        };
                        tasks.extend(lines.iter().map(there));
                    }
                }
                Err(error) => tasks.push(format!("- {name} cannot be read: {error:#}")),
            }
        }
        if names.is_empty() {
            return Ok((String::new(), String::new()));
        }
        let file = self.write_list("other-projects.md", &tasks)?;
        Ok((names.join("\n"), file))
    }

    /// When the owner took up or rejected suggestions since the Lead last looked, the Lead keeps
    /// what they have in common in the project memory, as rules for what is worth filing. No
    /// turn when the owner decided nothing. False if the owner interrupted it.
    pub fn learn(&self) -> Result<bool> {
        let decided = self.db.undigested_decisions()?;
        if decided.is_empty() {
            return Ok(true);
        }
        let mut vars = self.vars(None)?;
        let (mut rejections, mut approvals) = (Vec::new(), Vec::new());
        for t in &decided {
            let item = format!("#### #{} {}\n{}", t.id, t.title, text::brief(t));
            match t.state.as_str() {
                "canceled" if t.sentence == crate::cli::REJECTED_WITHOUT_REASON => {
                    rejections.push(item)
                }
                "canceled" => {
                    let quoted: Vec<String> =
                        t.sentence.lines().map(|l| format!("> {l}")).collect();
                    rejections.push(format!("{item}\n\n{}", quoted.join("\n")))
                }
                _ => approvals.push(item),
            }
        }
        vars.insert("rejections", rejections.join("\n\n"));
        vars.insert("approvals", approvals.join("\n\n"));
        match self.lead::<serde::de::IgnoredAny>(
            None,
            "learn",
            "lead-learn",
            "learn",
            vars,
            None,
        )? {
            End::Answer { .. } => self.db.digested(&decided)?,
            End::Interrupted => return Ok(false),
            // Nothing to ask the owner about: the decisions stay new for the next turn.
            End::Blocked(_) | End::ModelChanged => {}
        }
        Ok(true)
    }

    /// With an empty queue, the Lead looks once at what is new in Incoming. Returns whether
    /// to look at the queue again: there is work, or the look has to be made anew.
    pub fn groom(&self) -> Result<bool> {
        let items: Vec<Task> = self
            .db
            .incoming()?
            .into_iter()
            .filter(|t| {
                t.source == "owner" || (t.fault && !t.edge_case && t.generation <= LEAD_MAY_PROMOTE)
            })
            .collect();
        let newest = items.iter().map(|t| t.id).max().unwrap_or(0).to_string();
        if items.is_empty() || self.db.meta("groomed")? == newest || !self.learn()? {
            return Ok(false);
        }
        // Read before the prompt is made from it, so nothing written later counts as heard.
        let heard = self.written_about(&items)?;
        let mut vars = self.vars(None)?;
        let described = items
            .iter()
            .map(|t| {
                let mut vars = Vars::from([
                    ("task_id", t.id.to_string()),
                    ("title", t.title.clone()),
                    ("task", text::brief(t)),
                ]);
                self.said(t.id, &mut vars)?;
                let item = render(&self.project, "part-incoming-item", &vars)?;
                Ok(item.text().trim_end().to_owned())
            })
            .collect::<Result<Vec<_>>>()?;
        vars.insert("incoming", described.join("\n\n"));
        let End::Answer { answer, .. } =
            self.lead::<Groom>(None, "groom", "lead-groom", "groom", vars, None)?
        else {
            return Ok(false);
        };
        // In one write with the choices: nothing can be written between the look and them.
        let change = Transaction::new_unchecked(&self.db.conn, TransactionBehavior::Immediate)?;
        // The turn may have waited hours for a limit or for its turn. A choice made without
        // what the owner has written or taken back meanwhile does not count.
        if self.written_about(&items)? != heard {
            return Ok(true);
        }
        self.db.set_meta("groomed", &newest)?;
        let mut promoted = false;
        for choice in &answer.items {
            if !items.iter().any(|t| t.id == choice.id) {
                continue;
            }
            match choice.action.as_str() {
                "promote" => {
                    let reason = format!("The Lead chose it: {}", choice.reason);
                    self.db.transition(choice.id, "ready", &reason)?;
                    promoted = true;
                }
                "reject" => {
                    let reason = format!("The Lead rejected it: {}", choice.reason);
                    self.db.transition(choice.id, "canceled", &reason)?;
                }
                _ => {}
            }
        }
        change.commit()?;
        Ok(promoted)
    }

    /// Every message of the owner about these items, as it reads now.
    fn written_about(&self, items: &[Task]) -> Result<Vec<(i64, String)>> {
        let mut written = Vec::new();
        for item in items {
            let messages = self
                .db
                .messages("t.task = ?1 AND m.author = 'owner'", item.id)?;
            written.extend(messages.into_iter().map(|m| (m.id, m.body)));
        }
        Ok(written)
    }
}

/// Moves an item from Incoming to `queue`, together with what the owner wants of it beyond its
/// text. The caller holds the write. The Lead may have answered hours after it read Incoming, so
/// an item that is no longer there stays as it is.
fn start(db: &Db, item: &Start, queue: &str) -> Result<String> {
    let id = item.id;
    let mut task = match db.task(id) {
        Ok(task) => task,
        Err(error) => return Ok(format!("Not started: {error:#}")),
    };
    let title = task.title.clone();
    let now = match task.state.as_str() {
        "incoming" => None,
        "done" => Some("is already done".to_owned()),
        "canceled" => Some("is cancelled".to_owned()),
        _ => Some(format!("is already in {queue}")),
    };
    if let Some(now) = now {
        return Ok(format!(
            "Not started: #{id} {title} {now}. Nothing was changed on it."
        ));
    }
    let condition = item.condition.as_deref().map_or("", str::trim);
    if !condition.is_empty() {
        task.goal = format!("{}\n\n{condition}", task.goal.trim_end())
            .trim_start()
            .to_owned();
        db.update(&task)?;
        db.event(
            Some(id),
            &format!("The Lead added to the goal what the owner said in Discussion: {condition}"),
        )?;
    }
    db.owner_decides(id, "ready", "The owner asked for it in Discussion.")?;
    Ok(format!("Moved from Incoming to {queue}: #{id} {title}"))
}

/// The memory's section for what the owner wants filed, where the Lead keeps what it learns.
const SUGGESTIONS: &str = "Suggestions";

/// The lines of a section of the memory, without its heading.
fn section(text: &str, name: &str) -> String {
    let heading = format!("## {name}");
    let lines: Vec<&str> = text
        .lines()
        .skip_while(|l| l.trim() != heading)
        .skip(1)
        .take_while(|l| !l.starts_with("## "))
        .filter(|l| !l.trim().is_empty())
        .collect();
    lines.join("\n")
}

/// A text on one line: each line break inside it becomes a space, and the spacing in a line
/// stays as the owner wrote it.
fn one_line(text: &str) -> String {
    text.lines().collect::<Vec<_>>().join(" ")
}

/// A rejected suggestion as its title and the reason the owner gave.
fn reasoned(task: &Task) -> String {
    format!("{}: {}", one_line(&task.title), one_line(&task.sentence))
}

/// A rejected suggestion with what it said about the case, on one line, so that a later item can
/// be compared with the case and not only with its title.
fn described(task: &Task) -> String {
    let said = [
        ("Goal", &task.goal),
        ("Why", &task.why),
        ("Who runs into it", &task.who),
        ("If it was skipped", &task.if_skipped),
        ("Details", &task.details),
    ];
    let mut line = reasoned(task);
    if let Some(from) = task.source_task {
        line.push_str(&format!(" | Found during #{from}."));
    }
    for (label, text) in said {
        if !text.trim().is_empty() {
            line.push_str(&format!(" | {label}: {}", one_line(text)));
        }
    }
    line
}

fn joined(topics: &[Summary], part: fn(&Summary) -> &str) -> String {
    let parts: Vec<&str> = topics
        .iter()
        .map(part)
        .filter(|text| !text.trim().is_empty())
        .collect();
    parts.join("\n\n")
}

/// The messages that come after the summaries of their topics.
fn since(topics: &[Summary], messages: &[Message]) -> Vec<Message> {
    let upto = |topic| {
        topics
            .iter()
            .find(|t| t.topic == topic)
            .map_or(0, |t| t.upto)
    };
    messages
        .iter()
        .filter(|m| m.id > upto(m.topic))
        .cloned()
        .collect()
}

/// The old prompt layout puts all quotes before all raw messages. Keep its original
/// conservative selection for edited prompts that still use those variables.
fn legacy_summaries(topics: &[Summary], messages: &[Message]) -> Vec<Summary> {
    let mut usable = topics.to_vec();
    loop {
        let oldest = since(&usable, messages).first().map_or(i64::MAX, |m| m.id);
        let before = usable.len();
        usable.retain(|t| t.upto < oldest);
        if usable.len() == before {
            return usable;
        }
    }
}

/// Merge the owner's quotes and the unsummarized messages by their original message ids.
/// A topic with an unidentifiable old quote is read in full, so no instruction can move
/// past another one because the old dated header was ambiguous.
fn merged(topics: &[Summary], messages: &[Message]) -> (String, String) {
    let mut entries = Vec::new();
    let mut usable = Vec::new();
    for topic in topics {
        let quotes: Option<Vec<_>> = topic
            .asked
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let message = text::quote_message(
                    line,
                    messages
                        .iter()
                        .filter(|m| m.topic == topic.topic && m.id <= topic.upto),
                )?;
                Some((message.id, line.to_owned()))
            })
            .collect();
        if let Some(quotes) = quotes {
            entries.extend(quotes);
            usable.push(topic.clone());
        }
    }
    entries.extend(
        since(&usable, messages)
            .iter()
            .map(|m| (m.id, text::conversation(std::slice::from_ref(m)))),
    );
    entries.sort_by_key(|(id, _)| *id);
    usable.sort_by_key(|t| t.upto);
    let thread = entries
        .into_iter()
        .map(|(_, words)| words)
        .collect::<Vec<_>>()
        .join("\n\n");
    (thread, joined(&usable, |t| &t.summary))
}

/// A discussion as the Lead reads it: the summaries of its topics and the messages after them.
/// `discussion` keeps every message, for a prompt the owner edited before there were summaries.
fn discussion(vars: &mut Vars, topics: &[Summary], messages: &[Message]) {
    let (thread, context) = merged(topics, messages);
    vars.insert(
        "discussion_thread",
        if context.is_empty() {
            or_none(thread)
        } else {
            thread
        },
    );
    vars.insert("discussion_context", context);
    let topics = legacy_summaries(topics, messages);
    let (asked, summary) = (
        joined(&topics, |t| &t.asked),
        joined(&topics, |t| &t.summary),
    );
    let mut later = text::conversation(&since(&topics, messages));
    if asked.is_empty() && summary.is_empty() {
        later = or_none(later);
    }
    vars.insert("discussion", or_none(text::conversation(messages)));
    vars.insert("discussion_asked", asked);
    vars.insert("discussion_summary", summary);
    vars.insert("discussion_since", later);
}

/// One line per task, with what it cannot start without.
fn list(db: &Db, tasks: &[Task]) -> Result<Vec<String>> {
    let line = |t: &Task| {
        let needs: Vec<String> = db.unmet(t)?.iter().map(|n| format!("#{}", n.id)).collect();
        Ok(match needs.is_empty() {
            true => format!("- #{} {}", t.id, t.title),
            false => format!("- #{} {} (needs {})", t.id, t.title, needs.join(", ")),
        })
    };
    tasks.iter().map(line).collect()
}

/// The mark that a text begins with, such as [M12], and what follows it.
fn marked(text: &str) -> Option<(i64, &str)> {
    let (number, rest) = text.strip_prefix("[M")?.split_once(']')?;
    Some((number.parse().ok()?, rest.trim_start()))
}

impl Memory {
    /// Adds and removes marked entries; everything the owner wrote stays as it is. An entry that
    /// is removed and comes back changed under its mark keeps it, since others refer to it.
    fn apply(&self, text: &str) -> String {
        let mark = |line: &str| Some(marked(line.trim_start().strip_prefix("- ")?)?.0);
        let mut next = text.lines().filter_map(mark).max().unwrap_or(0);
        let mut removed: Vec<i64> = self
            .memory_remove
            .iter()
            .filter_map(|m| {
                m.trim_matches(['[', ']', ' '])
                    .strip_prefix('M')?
                    .parse()
                    .ok()
            })
            .collect();
        let mut lines: Vec<String> = text
            .lines()
            .filter(|line| !mark(line).is_some_and(|id| removed.contains(&id)))
            .map(str::to_owned)
            .collect();
        for entry in &self.memory_add {
            let body = entry.text.split_whitespace().collect::<Vec<_>>().join(" ");
            // The Lead also writes the mark that it expects a new entry to get.
            let (mut body, mut kept) = (body.as_str(), None);
            while let Some((number, rest)) = marked(body) {
                body = rest;
                kept = kept.or_else(|| removed.iter().position(|id| *id == number));
            }
            if body.is_empty() {
                continue;
            }
            let number = match kept {
                Some(at) => removed.swap_remove(at),
                None => {
                    next += 1;
                    next
                }
            };
            let heading = format!("## {}", entry.section);
            let start = lines
                .iter()
                .position(|l| l.trim() == heading)
                .unwrap_or_else(|| {
                    lines.extend([String::new(), heading]);
                    lines.len() - 1
                });
            let mut at = start + 1;
            while at < lines.len() && !lines[at].starts_with("## ") {
                at += 1;
            }
            while at > start + 1 && lines[at - 1].trim().is_empty() {
                at -= 1;
            }
            lines.insert(at, format!("- [M{number}] {body}"));
        }
        lines.join("\n") + "\n"
    }
}

impl Crew {
    /// The change as reviewers and the Lead see it.
    pub fn describe_change(
        &self,
        task: &Task,
        repo: &crate::git::Repo,
        vars: &mut Vars,
    ) -> Result<()> {
        vars.insert("base", repo.base()?);
        let stat = repo.diffstat()?;
        vars.insert(
            "diffstat",
            if stat.is_empty() {
                "No files changed.".into()
            } else {
                stat
            },
        );
        let attempt = Attempt::of(&self.db, task)?;
        let claim = attempt
            .work()
            .and_then(|s| s.result.as_deref())
            .and_then(|r| serde_json::from_str(r).ok());
        let claim: serde_json::Value = claim.unwrap_or_default();
        vars.insert(
            "claim",
            format!(
                "{}\n\nDemonstration:\n{}",
                claim["sentence"].as_str().unwrap_or("Nothing."),
                claim["demo"].as_str().unwrap_or("None.")
            ),
        );
        let lines: Vec<String> = attempt
            .checks()
            .iter()
            .map(|c| format!("- {}: {}. {}", c.step, c.state, c.sentence))
            .collect();
        vars.insert("checks", or_none(lines.join("\n")));
        let settled = [Label::FollowUp, Label::Dismissed, Label::Duplicate];
        vars.insert("settled", self.labelled(task, &settled)?);
        vars.insert("suggested", self.labelled(task, &[Label::FollowUp])?);
        vars.insert("problems", self.open_problems(task)?);
        vars.insert("discussed", self.discussed(task)?);
        vars.insert("attempts", self.attempts(task)?);
        Ok(())
    }

    /// What the Lead sent back, what the developer answered and how the Lead helped.
    fn discussed(&self, task: &Task) -> Result<String> {
        let steps = self.db.query_steps(
            "WHERE task=?1 AND run=?2 AND result IS NOT NULL AND finished IS NOT NULL ORDER BY id",
            [task.id, task.run],
        )?;
        let mut lines = Vec::new();
        for step in &steps {
            let result: serde_json::Value =
                serde_json::from_str(step.result.as_deref().unwrap_or_default())
                    .unwrap_or_default();
            let word = |value: &serde_json::Value, name: &str| {
                value[name].as_str().unwrap_or_default().to_owned()
            };
            let each = |name: &str| result[name].as_array().cloned().unwrap_or_default();
            match step.kind.as_str() {
                "lead" if step.state == "failed" => {
                    lines.push(format!("- Sent back: {}", step.sentence));
                }
                "developer" => lines.extend(each("answers").iter().map(|a| {
                    let (problem, answer) = (word(a, "problem"), word(a, "answer"));
                    format!("- Developer on \"{problem}\": {answer}")
                })),
                "lead" if step.step == "help" => {
                    lines.push(format!("- Lead: {}", word(&result, "plan")));
                }
                _ => {}
            }
        }
        Ok(lines.join("\n"))
    }

    /// What was tried so far, one line per step that did something.
    pub fn attempts(&self, task: &Task) -> Result<String> {
        let mut steps = self.db.query_steps(
            "WHERE task=?1 AND run=?2 AND sentence<>'' ORDER BY id",
            [task.id, task.run],
        )?;
        steps.retain(|s| s.finished.is_some());
        let lines: Vec<String> = steps
            .iter()
            .map(|s| {
                format!(
                    "- {} ({}, repair {}): {}",
                    s.step, s.state, s.round, s.sentence
                )
            })
            .collect();
        Ok(or_none(lines.join("\n")))
    }

    /// The newest message of the owner about a task.
    pub fn last_word(&self, task: i64) -> Result<i64> {
        let said = self
            .db
            .messages("t.task = ?1 AND m.author = 'owner'", task)?;
        Ok(said.last().map_or(0, |m| m.id))
    }

    /// Whether the owner wrote something about the task that the last judgement did not know.
    pub fn owner_spoke_since_judgement(&self, task: i64) -> Result<bool> {
        let heard: i64 = self.db.meta(&format!("heard:{task}"))?.parse().unwrap_or(0);
        Ok(self.last_word(task)? > heard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_keeps_the_owners_text_and_replaces_marked_entries() {
        let text =
            "# Project memory\n\nMy own note.\n\n## Decisions\n- [M1] Use SQLite.\n\n## Lessons\n";
        let change = Memory {
            memory_add: vec![
                Entry {
                    section: "Decisions".into(),
                    text: "One database\nper project.".into(),
                },
                Entry {
                    section: "New".into(),
                    text: "Added.".into(),
                },
            ],
            memory_remove: vec!["[M1]".into()],
        };
        assert_eq!(
            change.apply(text),
            "# Project memory\n\nMy own note.\n\n## Decisions\n- [M2] One database per project.\n\n## Lessons\n\n## New\n- [M3] Added.\n"
        );
    }

    #[test]
    fn a_changed_entry_keeps_its_mark_and_no_entry_gets_two() {
        let text = "## Lessons\n- [M1] Tests wait for events.\n- [M2] See M1.\n- [M3] [M7] Old.\n";
        let add = |text: &str| Entry {
            section: "Lessons".into(),
            text: text.into(),
        };
        let change = Memory {
            memory_add: vec![
                add("[M1] Tests wait for events, never for time."),
                // The Lead wrote the mark that it expects.
                add("[M4] [M5] New."),
                add("[M3] [M7] Newer."),
                // One entry was split in two.
                add("[M1] Screens are read as whole frames."),
                add("[Meson] builds it."),
            ],
            memory_remove: vec!["M1".into(), "[M3]".into()],
        };
        assert_eq!(
            change.apply(text),
            "## Lessons\n- [M2] See M1.\n- [M1] Tests wait for events, never for time.\n- [M4] New.\n- [M3] Newer.\n- [M5] Screens are read as whole frames.\n- [M6] [Meson] builds it.\n"
        );
    }
}
