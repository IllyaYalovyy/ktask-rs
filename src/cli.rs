//! The command line: everything the screens can do, for scripts and for other agents.
use crate::{
    db::{Db, StepRow, Task},
    engine,
    files::{self, Home, Origin, Project},
    stats, text, transfer, turn,
};
use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use std::{io::Read, path::PathBuf};

/// ktask-mk4: an autonomous software factory you can see into and change.
///
/// Without a command it opens the screens.
#[derive(Parser)]
#[command(version, name = "ktask-mk4")]
struct Args {
    /// The project's name. Default: the project of the current folder.
    #[arg(long, short, global = true)]
    project: Option<String>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// List the projects.
    Projects,
    /// Register a Git repository as a project.
    Init {
        /// The repository's folder. ktask-mk4 works in it, on a branch per task.
        path: PathBuf,
        #[arg(long)]
        name: Option<String>,
        /// The branch to build on.
        #[arg(long, default_value = "main")]
        base: String,
        /// push: publish each task to origin. local: commit to the folder's branch only.
        #[arg(long, default_value = "local")]
        deliver: String,
        /// A quick check after each change.
        #[arg(long)]
        focused: Option<String>,
        /// The complete check before delivery.
        #[arg(long)]
        full: Option<String>,
    },
    /// Write the project to one file: tasks, history, discussions, memory, settings, logs and
    /// unfinished work. `-` writes to stdout, such as: ktask-mk4 export - | gpg -c > project.gpg
    Export {
        file: String,
        /// Leave out logs and demonstrations.
        #[arg(long)]
        no_logs: bool,
    },
    /// Add an exported project. `-` reads from stdin, such as: gpg -d project.gpg | ktask-mk4 import - …
    Import {
        file: String,
        /// The repository on this computer.
        path: PathBuf,
        /// Default: the name of the repository's folder.
        #[arg(long)]
        name: Option<String>,
    },
    /// Work through the queue in this terminal. Use --detach to run in the background.
    Run {
        #[arg(long)]
        detach: bool,
    },
    /// Interrupt the work; `run` continues at the same step.
    Pause,
    /// Interrupt the work and return the task to the queue. The changes are kept.
    Stop,
    /// Ask a provider again at once, when work waits for a usage limit.
    CheckLimit,
    /// Show what runs and what waits.
    Status,
    /// Show a task with everything that happened.
    Show { id: i64 },
    /// Add a task. Opens an editor unless a title is given. `-` reads a document from stdin.
    Add {
        title: Option<String>,
        #[arg(long, default_value = "")]
        goal: String,
        #[arg(long)]
        complexity: Option<String>,
        #[arg(long)]
        workflow: Option<String>,
        /// Put it into Incoming instead of the queue.
        #[arg(long)]
        incoming: bool,
        /// Add a prepared task, such as simplify. `ktask-mk4 files` lists them under tasks/.
        #[arg(long, conflicts_with = "title")]
        prepared: Option<String>,
    },
    /// Edit a task in your editor.
    Edit { id: i64 },
    /// Put an Incoming task into the queue.
    Promote { id: i64 },
    /// Let a finished task change the protected files it asked about.
    Approve { id: i64 },
    /// Take a task out of the queue, back to Incoming.
    Demote { id: i64 },
    /// Reject an Incoming task or cancel a queued one.
    Cancel {
        id: i64,
        #[arg(default_value = "")]
        reason: String,
    },
    /// Queue a failed or blocked task again.
    Retry {
        id: i64,
        /// Start from the base branch. The earlier work stays on a branch of its own.
        #[arg(long)]
        fresh: bool,
    },
    /// Move a task directly after another one, or to the front.
    Move { id: i64, after: Option<i64> },
    /// Mark a task as done yourself. It does not count as delivered.
    Done { id: i64, reason: String },
    /// Say whether a delivered result is what you wanted: accepted or rejected.
    Verdict { id: i64, verdict: String },
    /// Stop the queue after this task. Again: take the mark away.
    StopAfter { id: i64 },
    /// Write to the Lead, about the project or about a task.
    Say {
        #[arg(long)]
        task: Option<i64>,
        message: String,
    },
    /// Read the discussion about the project or a task.
    Discussion { task: Option<i64> },
    /// List, read and change every prompt, workflow and setting.
    Files {
        #[command(subcommand)]
        command: Option<FileCmd>,
    },
    /// Compare results. Group by all, workflow, prompts, model, complexity or week.
    Stats {
        #[arg(default_value = "all")]
        by: String,
    },
    /// Ask the Lead. Only for a developer inside its turn.
    Ask { question: String },
    #[command(hide = true, name = "__reply")]
    Reply,
    #[command(hide = true, name = "__run")]
    RunHere,
}

#[derive(Subcommand)]
enum FileCmd {
    /// Print the text in effect.
    Show { name: String },
    /// Change a file in your editor.
    Edit {
        name: String,
        /// Only for this project.
        #[arg(long)]
        here: bool,
    },
    /// Return to the default text.
    Reset { name: String },
}

pub fn main() -> Result<()> {
    let args = Args::parse();
    if let Some(Cmd::Ask { question }) = &args.command {
        println!("{}", turn::ask_from_inside(question)?);
        return Ok(());
    }
    let home = Home::open()?;
    match &args.command {
        Some(Cmd::Projects) => {
            for project in usable_projects(&home)? {
                let state = if engine::running(&project) {
                    "running"
                } else if engine::stopped(&project, &Db::open(&project)?)?.is_some() {
                    "stopped"
                } else {
                    ""
                };
                println!(
                    "{:20} {} {state}",
                    project.name,
                    project.settings.root.display()
                );
            }
            return Ok(());
        }
        Some(Cmd::Init {
            path,
            name,
            base,
            deliver,
            focused,
            full,
        }) => {
            let root = path.canonicalize()?;
            let name = name.clone().unwrap_or_else(|| folder_name(&root));
            let quoted = |text: &str| serde_json::to_string(text);
            let mut yaml = format!(
                "root: {}\nbase: {}\n# push publishes each task to origin, and a task is done only when origin has it; local\n# commits to this branch in the folder and pushes nothing.\ndeliver: {deliver}\n# No new task starts while the disk with this folder is more than this percent full, so that\n# it does not fill up during a task. 0 turns this off.\ndisk_limit_percent: 75\n# Shell commands, run in the project's folder. focused is a short check that runs after each change;\n# with it, a repair is reviewed before full runs. full has to pass before anything is delivered;\n# with focused and no full, a finished task waits until you set full.\nchecks:\n",
                quoted(&root.to_string_lossy())?,
                quoted(base)?
            );
            for (key, value) in [("focused", focused), ("full", full)] {
                let value = value.as_ref().map_or(Ok("null".into()), |v| quoted(v))?;
                yaml.push_str(&format!("  {key}: {value}\n"));
            }
            yaml.push_str("  # Optional, for the line coverage metric: run the tests and write an lcov report to the file\n  # named in $KTASK_MK4_COVERAGE, such as  cargo llvm-cov --lcov --output-path \"$KTASK_MK4_COVERAGE\"\n  coverage: null\n");
            yaml.push_str("# Tests that a task may change only with your approval, such as  [tests/golden, tests/journeys.rs]\nprotected: []\n");
            yaml.push_str("# Prepared tasks that ktask-mk4 queues by itself, such as  simplify: every 20 tasks  or  dependencies: every 30 days\nschedule: {}\n");
            yaml.push_str("# Models for this project only, such as  lead: {provider: …, model: …, effort: …}\nmodels: {}\n");
            let project = files::add_project(&home, &name, &yaml)?;
            println!(
                "Added {}. Its files are in {}.",
                project.name,
                project.dir.display()
            );
            return Ok(());
        }
        Some(Cmd::Import { file, path, name }) => {
            let name = name.clone().unwrap_or_else(|| folder_name(path));
            let project = transfer::import(&home, file, path, &name)?;
            println!("Added {}.", project.name);
            return Ok(());
        }
        _ => {}
    }
    let project = find(&home, args.project.as_deref())?;
    let Some(command) = args.command else {
        return crate::tui::open(home, project);
    };
    let Some(project) = project else {
        bail!("No project was found for this folder. Use --project or `ktask-mk4 init`.");
    };
    let db = Db::open(&project)?;
    match command {
        Cmd::Export { file, no_logs } => transfer::export(&project, &file, !no_logs)?,
        Cmd::Run { detach: true } => {
            engine::start(&project)?;
            println!("{} runs in the background.", project.name);
        }
        Cmd::Run { detach: false } | Cmd::RunHere => engine::run(project)?,
        Cmd::Reply => {
            let crew = turn::Crew::open(project, false)?;
            if let Err(error) = crew.reply_to_owner() {
                crew.db
                    .event(None, &format!("The Lead could not reply: {error:#}"))?;
                return Err(error);
            }
        }
        Cmd::Pause => engine::control(&project, &db, "pause")?,
        Cmd::Stop => engine::control(&project, &db, "stop")?,
        Cmd::CheckLimit => {
            check_limit(&project, &db)?;
            println!("Checking the limit now.");
        }
        Cmd::Status => {
            println!("{}: {}", project.name, situation(&project, &db)?);
            let (running, waits) = (engine::running(&project), db.runner_waits()?);
            let stopped = engine::stopped(&project, &db)?.is_some();
            for task in db.queue()? {
                let state = standing(&task, running, waits.is_some(), stopped);
                println!("{}", line(&task, state));
            }
            let incoming = db.incoming()?.len();
            if incoming > 0 {
                println!("{incoming} in Incoming");
            }
        }
        Cmd::Show { id } => show(&project, &db, id)?,
        Cmd::Add {
            title,
            goal,
            complexity,
            workflow,
            incoming,
            prepared,
        } => {
            let mut task = match &prepared {
                Some(name) => prepared_task(&project, name)?,
                None => new_task(&project)?,
            };
            task.complexity = complexity.unwrap_or(task.complexity);
            task.workflow = workflow.unwrap_or(task.workflow);
            if incoming {
                task.state = "incoming".into();
            }
            match title.as_deref() {
                Some("-") => {
                    let mut document = String::new();
                    std::io::stdin().read_to_string(&mut document)?;
                    text::from_document(&document, &mut task)?;
                }
                Some(title) => {
                    task.title = title.into();
                    task.goal = goal;
                }
                None if prepared.is_some() => {}
                None => {
                    let document =
                        files::edit_text(&text::to_document(&task), ".md", &project.dir)?;
                    text::from_document(&document, &mut task)?;
                }
            }
            println!("#{}", add_task(&project, &db, &task)?);
        }
        Cmd::Edit { id } => {
            let mut task = db.task(id)?;
            let document = files::edit_text(&text::to_document(&task), ".md", &project.dir)?;
            text::from_document(&document, &mut task)?;
            project.workflow(&task.workflow)?;
            db.update(&task)?;
        }
        Cmd::Promote { id } => db.transition(id, "ready", "Approved by the owner.")?,
        Cmd::Approve { id } => approve(&db, id)?,
        Cmd::Demote { id } => db.transition(id, "incoming", "Returned by the owner.")?,
        Cmd::Cancel { id, reason } => cancel(&db, id, &reason)?,
        Cmd::Retry { id, fresh } => retry(&project, &db, id, fresh)?,
        Cmd::Move { id, after } => db.move_after(id, after)?,
        Cmd::Done { id, reason } => mark_done(&db, id, &reason)?,
        Cmd::Verdict { id, verdict } => set_verdict(&db, id, &verdict)?,
        Cmd::StopAfter { id } => db.set(id, "stop_after", !db.task(id)?.stop_after)?,
        Cmd::Say { task, message } => {
            let topic = db.topic_for(task)?;
            say(&project, &db, topic, &message)?;
        }
        Cmd::Discussion { task } => {
            let topic = db.topic_for(task)?;
            println!(
                "{}",
                text::conversation(&db.messages("m.topic = ?1", topic)?)
            );
            db.conn
                .execute("UPDATE messages SET seen=1 WHERE topic=?1", [topic])?;
        }
        Cmd::Files { command } => match command {
            None => {
                for file in project.editables() {
                    let state = match file.origin {
                        _ if file.fixed => "fixed",
                        Origin::Default => "default",
                        Origin::Edited => "edited",
                        Origin::Project => "this project",
                    };
                    println!("{:38} {state}", file.name);
                }
            }
            Some(FileCmd::Show { name }) => print!("{}", project.read(&name)?),
            Some(FileCmd::Edit { name, here }) => edit_file(&project, &name, here)?,
            Some(FileCmd::Reset { name }) => {
                project.reset(&name)?;
            }
        },
        Cmd::Stats { by } => {
            println!("{}\n", crate::health::of(&db)?.sentence);
            let full = project.settings.checks.full.as_deref();
            for group in stats::groups(&db, &by, full)? {
                println!("{}", group.name);
                for (name, value) in group.metrics() {
                    println!("  {name:22} {value}");
                }
            }
        }
        Cmd::Projects | Cmd::Init { .. } | Cmd::Import { .. } | Cmd::Ask { .. } => {}
    }
    Ok(())
}

pub fn folder_name(path: &std::path::Path) -> String {
    let path = path.canonicalize().unwrap_or(path.into());
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The named project, or the one whose folder contains the current one.
fn find(home: &Home, name: Option<&str>) -> Result<Option<Project>> {
    if let Some(name) = name {
        return home.project(name).map(Some);
    }
    let here = std::env::current_dir()?;
    Ok(usable_projects(home)?
        .into_iter()
        .find(|p| here.starts_with(&p.settings.root)))
}

/// The projects that can be opened. Says why each of the others cannot.
fn usable_projects(home: &Home) -> Result<Vec<Project>> {
    let found = home.projects()?;
    for why in &found.unusable {
        eprintln!("{why}");
    }
    Ok(found.usable)
}

// What the command line and the screens share.

pub fn new_task(project: &Project) -> Result<Task> {
    let config = project.config()?;
    Ok(Task {
        complexity: config.default_complexity,
        workflow: config.default_workflow,
        state: "ready".into(),
        source: "owner".into(),
        ..Task::default()
    })
}

/// A task from a file in `tasks/`.
pub fn prepared_task(project: &Project, name: &str) -> Result<Task> {
    let mut task = new_task(project)?;
    text::from_document(&project.read(&format!("tasks/{name}.md"))?, &mut task)?;
    Ok(task)
}

pub fn add_task(project: &Project, db: &Db, task: &Task) -> Result<i64> {
    project.workflow(&task.workflow)?;
    db.add(task)
}

pub fn cancel(db: &Db, id: i64, reason: &str) -> Result<()> {
    let reason = if reason.trim().is_empty() {
        "Rejected by the owner."
    } else {
        reason
    };
    db.transition(id, "canceled", reason)
}

pub fn retry(project: &Project, db: &Db, id: i64, fresh: bool) -> Result<()> {
    if fresh {
        if engine::running(project) {
            bail!("Pause the runner first.");
        }
        // Neither a runner nor an export may use the branches that this renames.
        let _folder = engine::claim(project)?;
        crate::git::Repo::open(project)?.restart(id, db.task(id)?.run)?;
        db.set(id, "cursor", None::<String>)?;
    }
    if db.task(id)?.state != "ready" {
        db.transition(id, "ready", "Queued again by the owner.")?;
    }
    Ok(())
}

/// Whether the task waits for the owner to approve a change of protected files.
pub fn wants_approval(db: &Db, task: &Task) -> Result<bool> {
    Ok(task.state == "blocked" && !db.meta(&format!("asked:{}", task.id))?.is_empty())
}

/// Approves exactly the change the task asked about; a different one is asked about again.
pub fn approve(db: &Db, id: i64) -> Result<()> {
    if !wants_approval(db, &db.task(id)?)? {
        bail!("#{id} does not wait for an approval.");
    }
    let change = db.meta(&format!("asked:{id}"))?;
    db.set_meta(&format!("approved:{id}"), &change)?;
    db.set_meta(&format!("asked:{id}"), "")?;
    db.transition(
        id,
        "ready",
        "The owner approved the change of protected files.",
    )
}

pub fn mark_done(db: &Db, id: i64, reason: &str) -> Result<()> {
    if reason.trim().is_empty() {
        bail!("Say why the task is done.");
    }
    db.transition(id, "done", &format!("Marked as done: {}", reason.trim()))?;
    db.set(id, "manual", true)
}

pub fn set_verdict(db: &Db, id: i64, verdict: &str) -> Result<()> {
    let task = db.task(id)?;
    if task.state != "done" || task.manual {
        bail!("Only a delivered task has a result to judge.");
    }
    if !matches!(verdict, "accepted" | "rejected" | "") {
        bail!("The verdict is accepted or rejected.");
    }
    db.set(id, "verdict", verdict)
}

/// Posts the owner's message and wakes the Lead, whether or not a runner works.
pub fn say(project: &Project, db: &Db, topic: i64, message: &str) -> Result<()> {
    db.post(topic, "owner", message)?;
    engine::detach(project, "__reply")
}

pub fn edit_file(project: &Project, name: &str, here: bool) -> Result<()> {
    let before = project.read(name)?;
    let suffix = format!("-{}", name.rsplit('/').next().unwrap_or(name));
    let after = files::edit_text(&before, &suffix, &project.dir)?;
    if after != before {
        project.write(name, &after, here)?;
    }
    Ok(())
}

/// One sentence on what the project is doing and, if it stands still, why.
pub fn situation(project: &Project, db: &Db) -> Result<String> {
    let running = engine::running(project);
    let waits = db.runner_waits()?;
    let stopped = engine::stopped(project, db)?;
    let task = db.next()?;
    Ok(match task {
        Some(task) if running => match (waits, &task.cursor) {
            (Some(reason), _) => format!("#{} waits. {reason}", task.id),
            (None, Some(step)) => format!("Working on #{}: {step}.", task.id),
            (None, None) => format!("Starting #{}.", task.id),
        },
        None if running => match waits {
            Some(reason) => format!("The Lead waits to look through Incoming. {reason}"),
            None => "The Lead looks through Incoming.".into(),
        },
        task => match (stopped, task) {
            (Some(why), _) => format!("Stopped: {why}"),
            (None, Some(task)) if task.state == "active" => format!("Paused at #{}.", task.id),
            (None, Some(task)) => format!("Ready. Run starts #{}.", task.id),
            (None, None) => match db.queue()?.first() {
                Some(task) => format!(
                    "Nothing can run. #{} is {}. {}",
                    task.id, task.state, task.sentence
                ),
                None => "The queue is empty.".into(),
            },
        },
    })
}

/// What a task is really doing: an active one works only while a runner does, and not while that
/// waits for a provider. Without a runner it is paused only if the work did not stop by itself.
pub fn standing(task: &Task, running: bool, waits: bool, stopped: bool) -> &str {
    match task.state.as_str() {
        "active" if stopped => "stopped",
        "active" if !running => "paused",
        "active" if waits => "waiting",
        state => state,
    }
}

/// The steps of a task as they really stand: what its process left open when it died has ended.
pub fn steps(project: &Project, db: &Db, task: i64) -> Result<Vec<StepRow>> {
    let mut steps = db.steps(task)?;
    let (running, replying) = (engine::running(project), engine::replying(project));
    for step in steps.iter_mut().filter(|s| s.finished.is_none()) {
        if !(if step.by_reply { replying } else { running }) {
            step.state = "interrupted".into();
            step.sentence = "ktask-mk4 ended during this step.".into();
            step.finished = Some(step.started);
        }
    }
    Ok(steps)
}

/// Makes work that waits for a usage limit ask its provider at once.
pub fn check_limit(project: &Project, db: &Db) -> Result<()> {
    if !db.check_limits(engine::replying(project), engine::running(project))? {
        bail!("Nothing waits for a limit.");
    }
    Ok(())
}

fn line(task: &Task, state: &str) -> String {
    let mark = if task.stop_after {
        " ■ stop after"
    } else {
        ""
    };
    format!(
        "#{:<4} {:8} {:2} {}{mark}",
        task.id, state, task.complexity, task.title
    )
}

fn show(project: &Project, db: &Db, id: i64) -> Result<()> {
    let task = db.task(id)?;
    let (running, waits) = (engine::running(project), db.runner_waits()?.is_some());
    let stopped = engine::stopped(project, db)?.is_some();
    let state = standing(&task, running, waits, stopped);
    println!("{}\n{}\n", line(&task, state), task.sentence);
    println!("{}\n", text::brief(&task));
    for (name, body) in [("Result", &task.summary), ("Demonstration", &task.demo)] {
        if !body.is_empty() {
            println!("{name}\n{body}\n");
        }
    }
    for step in steps(project, db, id)?.iter().rev() {
        let took = step
            .finished
            .map_or(step.state.clone(), |end| text::duration(end - step.started));
        println!(
            "{} attempt {} repair {} {:10} {:11} {took:>8}  {}",
            text::when(step.started),
            step.run,
            step.round,
            step.step,
            step.state,
            step.sentence
        );
    }
    Ok(())
}
