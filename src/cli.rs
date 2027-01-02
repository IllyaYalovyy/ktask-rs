//! The command line: everything the screens can do, for scripts and for other agents.
use crate::{
    db::{CleanupFailure, Db, StepRow, Task},
    engine::{self, Runner},
    files::{self, Home, Origin, Project},
    shutdown::{self, Entry, Kind},
    stats, text, transfer, turn,
};
use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use std::{
    io::{IsTerminal, Read},
    path::{Path, PathBuf},
    sync::mpsc::{self, TryRecvError},
};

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
    /// Connect Telegram once with `telegram setup` or disconnect with `telegram off`.
    Telegram {
        #[command(subcommand)]
        action: Option<TelegramCmd>,
        #[arg(long, hide = true)]
        identify: bool,
        /// Use a local Telegram Bot API server on 127.0.0.1 instead of api.telegram.org.
        #[arg(long, global = true)]
        local_api_port: Option<u16>,
    },
    #[command(hide = true, name = "__telegram")]
    Listen,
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
    /// Write everything about the project to one file: queue, Incoming, history, metrics, logs,
    /// discussions, memory, all its settings and unfinished work. `-` writes to stdout, such as:
    /// ktask-mk4 export - | gpg -c > project.gpg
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
    /// Pause the work in all projects and end every ktask-mk4 process, such as before an upgrade.
    Shutdown,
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
    /// Mark a task, also one in Incoming, as done yourself. The changes of the task that the folder is on are delivered
    /// as they are, without a check; the task does not count in the statistics.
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
    /// Compare results. Group by all, workflow, prompts, model, report, complexity or
    /// week. By report, only the Lead's suggestions are compared: by the report prompt and the
    /// model that made them.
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
enum TelegramCmd {
    /// Pair your account and choose projects. The bot starts automatically.
    Setup {
        /// Send reports to a channel and keep commands in the chat.
        #[arg(long)]
        channel: bool,
    },
    /// Stop Telegram on this host and forget its token.
    Off,
}

#[derive(Subcommand)]
enum FileCmd {
    /// Print the text in effect.
    Show { name: String },
    /// Print today's built-in prompt, even when your edit is in use.
    BuiltIn { name: String },
    /// Mark the prompt in use as having taken in today's built-in changes.
    TakenIn { name: String },
    /// Change a file in your editor.
    Edit {
        name: String,
        /// Only for this project.
        #[arg(long)]
        here: bool,
    },
    /// Give up the text in effect: this project's own, then the imported one, then your edit for
    /// all projects. Says what counts now.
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
        Some(Cmd::Listen) => {
            let _entry = Entry::new(&home, Kind::Telegram, None)?;
            return crate::telegram::background(&home);
        }
        Some(Cmd::Telegram {
            action,
            identify,
            local_api_port,
        }) => {
            let _entry = Entry::new(&home, Kind::Change, None)?;
            return match action {
                Some(TelegramCmd::Off) => crate::telegram::off(&home),
                Some(TelegramCmd::Setup { channel }) => {
                    crate::telegram::setup(&home, *channel, *local_api_port)
                }
                None if std::io::stdin().is_terminal() => {
                    crate::telegram::setup(&home, false, *local_api_port)
                }
                None => {
                    // Also accept the original foreground invocation from a password store.
                    let token = read_input(&home)?;
                    crate::telegram::run(&home, token.trim(), *identify, *local_api_port)
                }
            };
        }
        Some(Cmd::Projects) => {
            for project in usable_projects(&home)? {
                let state = match engine::runner(&project, &Db::open(&project)?)? {
                    Runner::Working => "running",
                    Runner::Stopped(_) => "stopped",
                    Runner::Idle => "",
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
            yaml.push_str("# A shell command, run in the project's folder after each delivered task, and when the disk is\n# over disk_limit_percent before the next task waits. It removes what builds and checks leave\n# behind, such as  cargo clean -p my-crate  which keeps the compiled dependencies. If it fails,\n# the work goes on and you are told.\ncleanup: null\n");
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
        Some(Cmd::Shutdown) => return shutdown::all(&home),
        Some(Cmd::Import { file, path, name }) => {
            let name = name.clone().unwrap_or_else(|| folder_name(path));
            let _entry = Entry::new(&home, kind(args.command.as_ref()), Some(&name))?;
            println!("{}", transfer::import(&home, file, path, &name)?);
            return Ok(());
        }
        _ => {}
    }
    let project = find(&home, args.project.as_deref())?;
    let Some(command) = args.command else {
        let entry = Entry::new(&home, kind(None), None)?;
        crate::telegram::autostart(&home);
        return crate::tui::open(home, project, entry);
    };
    let Some(project) = project else {
        bail!("No project was found for this folder. Use --project or `ktask-mk4 init`.");
    };
    let _entry = Entry::new(&home, kind(Some(&command)), Some(&project.name))?;
    let db = Db::open(&project)?;
    match command {
        Cmd::Export { file, no_logs } => transfer::export(&project, &file, !no_logs)?,
        Cmd::Run { detach: true } => {
            engine::start(&project)?;
            println!("{} runs in the background.", project.name);
        }
        Cmd::Run { detach: false } | Cmd::RunHere => {
            crate::telegram::autostart(&home);
            engine::run(project)?;
        }
        Cmd::Reply => engine::reply(project, &db)?,
        Cmd::Pause => engine::control(&project, &db, "pause")?,
        Cmd::Stop => engine::control(&project, &db, "stop")?,
        Cmd::CheckLimit => {
            check_limit(&project, &db)?;
            println!("Checking the limit now.");
        }
        Cmd::Status => {
            let runner = engine::runner(&project, &db)?;
            println!("{}: {}", project.name, situation(&project, &db, &runner)?);
            let waits = db.runner_waits()?.is_some();
            for task in db.queue()? {
                let state = standing(&task, &runner, waits);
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
                    let document = read_input(&home)?;
                    text::from_document(&document, &mut task)?;
                }
                Some(title) => {
                    task.title = title.into();
                    task.goal = goal;
                }
                None if prepared.is_some() => {}
                None => {
                    let form = text::to_document(&task);
                    let document = files::edit_text(&form, &files::fresh_suffix(), &project)?;
                    text::from_document(&document, &mut task)?;
                }
            }
            println!("#{}", add_task(&project, &db, &task)?);
        }
        Cmd::Edit { id } => {
            let mut task = db.task(id)?;
            let document =
                files::edit_text(&text::to_document(&task), &files::task_suffix(id), &project)?;
            text::from_document(&document, &mut task)?;
            project.workflow(&task.workflow)?;
            db.update(&task)?;
        }
        Cmd::Promote { id } => db.owner_decides(id, "ready", "Approved by the owner.")?,
        Cmd::Approve { id } => approve(&db, id)?,
        Cmd::Demote { id } => db.transition(id, "incoming", "Returned by the owner.")?,
        Cmd::Cancel { id, reason } => cancel(&db, id, &reason)?,
        Cmd::Retry { id, fresh } => retry(&project, &db, id, fresh)?,
        Cmd::Move { id, after } => db.move_after(id, after)?,
        Cmd::Done { id, reason } => {
            engine::mark_done(&project, &db, id, &reason)?;
        }
        Cmd::Verdict { id, verdict } => set_verdict(&db, id, &verdict)?,
        Cmd::StopAfter { id } => db.set(id, "stop_after", !db.task(id)?.stop_after)?,
        Cmd::Say { task, message } => {
            let topic = db.topic_for(task)?;
            if !say(&project, &db, topic, &message)? {
                println!("{KEPT}");
            }
        }
        Cmd::Discussion { task } => {
            let topic = db.topic_for(task)?;
            let messages = db.messages("m.topic = ?1", topic)?;
            let failed = match messages.iter().any(|m| !m.answered) {
                true => {
                    let runner = engine::runner(&project, &db)?;
                    engine::reply_failed(&project, &db, &runner)?
                }
                false => None,
            };
            for message in messages {
                let open = if message.answered {
                    ""
                } else {
                    "\n(not answered yet)"
                };
                println!("{}{open}\n", text::conversation(&[message]));
            }
            if let Some(failed) = failed {
                println!("{failed}");
            }
            db.conn
                .execute("UPDATE messages SET seen=1 WHERE topic=?1", [topic])?;
        }
        Cmd::Files { command } => match command {
            None => {
                for file in project.editables()? {
                    let state = match file.origin {
                        _ if file.fixed => "fixed",
                        Origin::Default => "default",
                        Origin::Edited => "edited",
                        Origin::Imported => "imported",
                        Origin::Project => "this project",
                    };
                    let notice = file.prompt_update.notice();
                    if notice.is_empty() {
                        println!("{:38} {state}", file.name);
                    } else {
                        println!("{:38} {state} — {notice}", file.name);
                    }
                }
            }
            Some(FileCmd::Show { name }) => print!("{}", project.read(&name)?),
            Some(FileCmd::BuiltIn { name }) => print!("{}", files::built_in_prompt(&name)?),
            Some(FileCmd::TakenIn { name }) => println!("{}", project.taken_in(&name)?),
            Some(FileCmd::Edit { name, here }) => edit_file(&project, &name, here)?,
            Some(FileCmd::Reset { name }) => println!("{}", project.reset(&name)?),
        },
        Cmd::Stats { by } => {
            println!("{}\n", crate::health::of(&db)?.sentence);
            let full = project.settings.checks.full.as_deref();
            let failed = coverage_failure(&project, &db)?;
            let groups = stats::groups(&db, &by, full, failed.as_deref())?;
            if groups.is_empty() {
                println!("{}", stats::no_groups(&by));
            }
            for group in groups {
                println!("{}", group.name);
                for (name, value) in group.metrics() {
                    println!("  {name:22} {value}");
                }
            }
        }
        Cmd::Telegram { .. }
        | Cmd::Listen
        | Cmd::Projects
        | Cmd::Init { .. }
        | Cmd::Import { .. }
        | Cmd::Shutdown
        | Cmd::Ask { .. } => {}
    }
    Ok(())
}

/// What a shutdown has to know about a command.
fn kind(command: Option<&Cmd>) -> Kind {
    match command {
        None => Kind::Screen,
        Some(Cmd::Run { detach: false } | Cmd::RunHere) => Kind::Runner,
        Some(Cmd::Reply) => Kind::Reply,
        Some(
            Cmd::Edit { .. }
            | Cmd::Files {
                command: Some(FileCmd::Edit { .. }),
            }
            | Cmd::Add {
                title: None,
                prepared: None,
                ..
            },
        ) => Kind::Editor,
        Some(Cmd::Add { .. }) => Kind::Add,
        Some(Cmd::Export { .. }) => Kind::Export,
        Some(Cmd::Import { .. }) => Kind::Import,
        Some(
            Cmd::Status
            | Cmd::Show { .. }
            | Cmd::Discussion { .. }
            | Cmd::Stats { .. }
            | Cmd::Files {
                command: None | Some(FileCmd::Show { .. } | FileCmd::BuiltIn { .. }),
            },
        ) => Kind::Look,
        Some(_) => Kind::Change,
    }
}

/// Standard input up to its end, or until a shutdown.
fn read_input(home: &Home) -> Result<String> {
    let (sender, read) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let done = std::io::stdin().read_to_string(&mut text);
        sender.send(done.map(|_| text)).ok();
    });
    shutdown::wait_until(home, || match read.try_recv() {
        Ok(text) => Ok(Some(text?)),
        Err(TryRecvError::Empty) => Ok(None),
        Err(error) => Err(error.into()),
    })
}

pub fn folder_name(path: &Path) -> String {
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

/// What a rejection says when the owner gave no reason.
pub const REJECTED_WITHOUT_REASON: &str = "Rejected by the owner.";

pub fn cancel(db: &Db, id: i64, reason: &str) -> Result<()> {
    let reason = if reason.trim().is_empty() {
        REJECTED_WITHOUT_REASON
    } else {
        reason
    };
    db.owner_decides(id, "canceled", reason)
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

/// What the owner reads about a message that came in the middle of a shutdown.
pub const KEPT: &str = "Your message is kept, but ktask-mk4 is being shut down. The Lead answers it when you next press Run or open the screens.";

/// Posts the owner's message and wakes the Lead, whether or not a runner works. Returns false
/// if a shutdown goes on, so that the Lead does not answer now.
pub fn say(project: &Project, db: &Db, topic: i64, message: &str) -> Result<bool> {
    db.post(topic, "owner", message)?;
    engine::detach(project, "__reply")
}

pub fn edit_file(project: &Project, name: &str, here: bool) -> Result<()> {
    let before = project.read(name)?;
    let base = project.edit_base(name);
    let suffix = format!("-{}", name.rsplit('/').next().unwrap_or(name));
    let after = files::edit_text(&before, &suffix, project)?;
    if after != before {
        project.write(name, &after, here, base.as_deref())?;
    }
    Ok(())
}

/// One sentence on what the project is doing and, if it stands still, why.
pub fn situation(project: &Project, db: &Db, runner: &Runner) -> Result<String> {
    let waits = db.runner_waits()?;
    let now = match (runner, db.next()?) {
        (Runner::Working, Some(task)) => match (waits, &task.cursor) {
            (Some(reason), _) => format!("#{} waits. {reason}", task.id),
            (None, Some(step)) => format!("Working on #{}: {step}.", task.id),
            (None, None) => format!("Starting #{}.", task.id),
        },
        (Runner::Working, None) => match (waits, db.blocked_unanswered()?) {
            (Some(reason), _) => format!("The Lead waits to look through Incoming. {reason}"),
            // With no step of its own, the runner waits for the reply.
            (None, Some(id)) if engine::replying(project) && !db.runner_busy()? => {
                let why = db.reply_waits()?;
                let why = why.map_or(String::new(), |why| format!(" {why}"));
                format!("Waiting for the Lead to answer you about #{id}.{why}")
            }
            (None, _) => "The Lead looks through Incoming.".into(),
        },
        (Runner::Stopped(why), _) => format!("Stopped: {why}"),
        (Runner::Idle, Some(task)) if task.state == "active" => format!("Paused at #{}.", task.id),
        (Runner::Idle, Some(task)) => format!("Ready. Run starts #{}.", task.id),
        (Runner::Idle, None) => nothing_runs(db)?,
    };
    // Until the command works again, or the owner changes it. A screen opened before a change
    // reads it here; while project.yaml is mistyped, the command it last read counts.
    let command = project
        .cleanup()
        .unwrap_or_else(|_| project.settings.cleanup.clone());
    let failed = match &command {
        Some(command) => db.cleanup_failed(command)?,
        None => None,
    };
    let now = match failed {
        Some(CleanupFailure {
            sentence,
            still: true,
            ..
        }) => format!(
            "{now} The last cleanup did not work: {} Fix the cleanup command in project.yaml.",
            text::ended(&sentence)
        ),
        Some(CleanupFailure {
            sentence, times, ..
        }) => {
            let which = match times {
                1 => "A cleanup did not work".to_owned(),
                times => format!("A cleanup did not work {times} times. The last time"),
            };
            format!(
                "{now} {which}: {} The same command has worked since. This note goes away when you press Run.",
                text::ended(&sentence)
            )
        }
        None => now,
    };
    Ok(match coverage_failure(project, db)? {
        Some(why) => format!(
            "{now} The last coverage measurement did not work: {} The coverage figure in the statistics is an old one, or missing. Fix the coverage command in project.yaml; it is tried again after a delivery once a few days have passed, and at once when you change it.",
            text::ended(&why)
        ),
        None => now,
    })
}

/// What has to be done before a ready task can start, and how each of it stands, in the owner's
/// words: what it needs, and what that needs in turn. None if it waits for nothing. `runner` and
/// `waits` are the look that everything else said together with this comes from.
pub fn waits_for(db: &Db, id: i64, runner: &Runner, waits: bool) -> Result<Option<String>> {
    let task = db.task(id)?;
    if task.state != "ready" {
        return Ok(None);
    }
    let mut found = db.unmet(&task)?;
    let mut next = 0;
    while let Some(task) = found.get(next) {
        for need in db.unmet(task)? {
            if need.id != id && found.iter().all(|t| t.id != need.id) {
                found.push(need);
            }
        }
        next += 1;
    }
    let parts: Vec<String> = found
        .iter()
        .map(|t| {
            let place = match standing(t, runner, waits) {
                "incoming" => "in Incoming, not approved yet",
                "ready" => "in the queue",
                "active" => "being worked on",
                state => state,
            };
            format!("#{} {} ({place})", t.id, t.title)
        })
        .collect();
    Ok(match parts.split_last() {
        None => None,
        Some((last, [])) => Some(last.clone()),
        Some((last, rest)) => Some(format!("{} and {last}", rest.join(", "))),
    })
}

/// What the queue's first task says for itself, and what its first ready one waits for.
fn nothing_runs(db: &Db) -> Result<String> {
    let queue = db.queue()?;
    let Some(first) = queue.first() else {
        return Ok("The queue is empty.".into());
    };
    let mut told = format!("Nothing can run. #{} is {}.", first.id, first.state);
    if !first.sentence.is_empty() {
        told = format!("{told} {}", first.sentence);
    }
    if let Some(ready) = queue.iter().find(|t| t.state == "ready")
        // Only asked while no runner works and nothing has begun.
        && let Some(what) = waits_for(db, ready.id, &Runner::Idle, false)?
    {
        let which = match ready.id == first.id {
            true => "It".to_owned(),
            false => format!("#{}", ready.id),
        };
        told = format!("{} {which} waits for {what}.", text::ended(&told));
    }
    Ok(told)
}

/// Why the newest coverage measurement of the project's current command failed, if it did. A
/// screen opened before a change reads the command as project.yaml says now; while that is
/// mistyped, the command it last read counts.
pub fn coverage_failure(project: &Project, db: &Db) -> Result<Option<String>> {
    let command = project
        .coverage()
        .unwrap_or_else(|_| project.settings.checks.coverage.clone());
    match command {
        Some(command) => db.coverage_failed(&command),
        None => Ok(None),
    }
}

/// What a task is really doing: an active one works only while a runner does, and not while that
/// waits for a provider. Without a runner it is paused only if the work did not stop by itself.
pub fn standing<'a>(task: &'a Task, runner: &Runner, waits: bool) -> &'a str {
    match (task.state.as_str(), runner) {
        ("active", Runner::Stopped(_)) => "stopped",
        ("active", Runner::Idle) => "paused",
        ("active", Runner::Working) if waits => "waiting",
        (state, _) => state,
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
            step.finished = Some(step.alive.unwrap_or(step.started).max(step.started));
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
    let runner = engine::runner(project, db)?;
    let waits = db.runner_waits()?.is_some();
    let state = standing(&task, &runner, waits);
    println!("{}\n{}", line(&task, state), task.sentence);
    if let Some(what) = waits_for(db, id, &runner, waits)? {
        println!("It waits for {what}.");
    }
    println!();
    println!("{}\n", text::brief(&task));
    let limits = text::limits(&task);
    for (name, body) in [
        ("Result", &task.summary),
        ("Known limits", &limits),
        ("Demonstration", &task.demo),
    ] {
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
