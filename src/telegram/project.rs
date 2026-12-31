//! Project information and the small set of owner actions available in chat. No model
//! output ever goes through the command parser.
use super::api::short;
use crate::{
    cli,
    db::{Db, Task},
    engine,
    files::{Project, hash},
    prompt::Vars,
    text,
    turn::{Crew, CrewKind},
};
use anyhow::{Result, ensure};
use rusqlite::{Transaction, TransactionBehavior};
use std::collections::HashSet;

pub(super) fn help(bot: &str) -> String {
    format!(
        "Replace P with a project from /projects@{bot} and N with a task number.
 /status@{bot} P
 /ask@{bot} P What is blocking #12?
 /add@{bot} P Task title
 /say@{bot} P N Message for the Lead
 /say@{bot} P project Instructions for the Lead
 /promote@{bot} P N
 /demote@{bot} P N
 /retry@{bot} P N
 /first@{bot} P N
 /pause@{bot} P
 /run@{bot} P"
    )
}

fn line(task: &Task) -> String {
    let mut line = format!("#{} {} · {}", task.id, task.state, short(&task.title, 160));
    if !task.needs.is_empty() {
        let needs = task
            .needs
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>();
        line.push_str(&format!(" (needs {})", needs.join(", ")));
    }
    if matches!(
        task.state.as_str(),
        "blocked" | "failed" | "done" | "canceled"
    ) {
        line.push_str(&format!(" {}", short(&task.sentence, 500)));
    }
    line
}

/// A snapshot captures local changes, including tasks added without a runner. A task that
/// started and finished between looks still has an event in the database.
pub(super) struct Snapshot {
    pub headline: String,
    pub tasks: Vec<(bool, String)>,
    pub event: i64,
    pub finished: Vec<String>,
}

impl Snapshot {
    pub fn read(project: &Project, db: &Db, since: Option<i64>) -> Result<Self> {
        let runner = engine::runner(project, db)?;
        let read = db.conn.unchecked_transaction()?;
        let event = read.query_row("SELECT coalesce(max(id),0) FROM events", [], |r| r.get(0))?;
        let mut situation = cli::situation(project, db, &runner)?;
        if db.unanswered()?
            && let Some(reason) = engine::reply_failed(project, db, &runner)?
        {
            situation.push_str(&format!("\n{reason}"));
        }
        let queue = db.queue()?;
        let incoming = db.incoming()?;
        let headline = format!(
            "{situation}\n{} in the queue, {} in Incoming.",
            queue.len(),
            incoming.len()
        );
        let tasks = queue
            .iter()
            .chain(incoming.iter())
            .map(|task| {
                let issue = matches!(task.state.as_str(), "blocked" | "failed");
                (issue, line(task))
            })
            .collect();
        let mut finished = Vec::new();
        if let Some(last) = since.filter(|last| *last < event) {
            let mut statement = read.prepare(
                "SELECT t.id FROM events e JOIN tasks t ON t.id=e.task
                 WHERE e.id>? AND t.state IN ('done','canceled')
                 GROUP BY t.id ORDER BY max(e.id) DESC LIMIT 10",
            )?;
            for id in statement.query_map([last], |r| r.get(0))? {
                finished.push(line(&db.task(id?)?));
            }
        }
        Ok(Self {
            headline,
            tasks,
            event,
            finished,
        })
    }

    fn status(&self) -> String {
        std::iter::once(self.headline.as_str())
            .chain(self.tasks.iter().map(|(_, line)| line.as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Keep fingerprints on this host so an ordinary update need not repeat the queue.
    /// The order matters too, even if all that changed is which task goes first.
    pub fn changes(&self, previous: &str) -> (String, Option<String>) {
        let mut fingerprints = vec![hash(&self.headline)];
        fingerprints.extend(self.tasks.iter().map(|(_, line)| hash(line)));
        let digest = fingerprints.join("\n");
        if previous == digest && self.finished.is_empty() {
            return (digest, None);
        }
        let known: HashSet<_> = previous.lines().skip(1).collect();
        let mut changed: Vec<_> = self
            .tasks
            .iter()
            .zip(&fingerprints[1..])
            .filter(|(_, stamp)| !known.contains(stamp.as_str()))
            .map(|(line, _)| line)
            .collect();
        changed.sort_by_key(|(issue, _)| !issue);
        let mut lines = vec![short(&self.headline, 1200)];
        if changed.is_empty() && self.finished.is_empty() {
            lines.extend(self.tasks.first().map(|(_, line)| line.clone()));
        }
        lines.extend(changed.into_iter().map(|(_, line)| line.clone()));
        lines.extend(self.finished.iter().cloned());
        (digest, Some(lines.join("\n")))
    }
}

pub(super) fn ask(project: Project, address: &str, question: &str) -> Result<String> {
    let crew = Crew::open(project, CrewKind::Reply)?;
    let db = &crew.db;
    let state = Snapshot::read(&crew.project, db, None)?.status();
    let mut details = Vec::new();
    for id in question
        .split('#')
        .skip(1)
        .filter_map(|part| {
            part.split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()
        })
        .take(5)
    {
        if let Ok(task) = db.task(id) {
            details.push(format!(
                "{}\n{}\n{}",
                line(&task),
                short(&text::brief(&task), 3000),
                short(&task.summary, 1000)
            ));
        }
    }
    let history = db.recent_history()?.iter().map(line).collect::<Vec<_>>();
    let vars = Vars::from([
        ("title", address.to_owned()),
        ("question", question.to_owned()),
        ("state", short(&state, 16000)),
        ("task", details.join("\n")),
        ("history", history.join("\n")),
    ]);
    crew.telegram_answer(vars)
}

pub(super) fn command(project: &Project, action: &str, args: &str) -> Result<String> {
    let db = Db::open(project)?;
    match (action, args) {
        ("status", "") => Ok(Snapshot::read(project, &db, None)?.status()),
        ("run", "") => {
            engine::start(project)?;
            Ok("Started the queue.".into())
        }
        ("pause", "") => {
            ensure!(engine::running(project), "The queue is not running.");
            engine::control(project, &db, "pause")?;
            Ok("Asked the queue to pause.".into())
        }
        ("add", title) if !title.is_empty() => {
            let mut task = cli::new_task(project)?;
            let (title, goal) = title.split_once('\n').unwrap_or((title, ""));
            task.title = title.trim().into();
            task.goal = goal.trim().into();
            let id = cli::add_task(project, &db, &task)?;
            Ok(format!("Queued #{id} · {}", task.title))
        }
        ("say", args) => {
            let (id, body) = super::word(args);
            ensure!(
                !body.is_empty(),
                "Give a task number and a message for the Lead."
            );
            let task = if id == "project" {
                None
            } else {
                Some(db.task(number(id)?)?.id)
            };
            let topic = db.topic_for(task)?;
            if cli::say(project, &db, topic, body)? {
                Ok(task.map_or_else(
                    || "Wrote to the Lead about the project.".into(),
                    |id| format!("Wrote to the Lead about #{id}."),
                ))
            } else {
                Ok(cli::KEPT.into())
            }
        }
        ("promote" | "demote" | "first" | "retry", args) => {
            let id = number(args)?;
            let change = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
            let task = db.task(id)?;
            let result = match (action, task.state.as_str()) {
                ("promote", "incoming") => {
                    db.owner_decides(id, "ready", "Approved by the owner.")?;
                    format!("Queued #{id}.")
                }
                ("demote", "ready" | "failed" | "blocked") => {
                    db.transition(id, "incoming", "Returned by the owner.")?;
                    format!("Returned #{id} to Incoming.")
                }
                ("first", "ready") => {
                    db.move_after(id, None)?;
                    format!("Moved #{id} to the front of the queue.")
                }
                ("retry", "blocked" | "failed") => {
                    cli::retry(project, &db, id, false)?;
                    format!("Queued #{id} again.")
                }
                _ => return Ok(format!("Cannot {action} #{id} while it is {}.", task.state)),
            };
            change.commit()?;
            Ok(result)
        }
        _ => Ok("Check the command and its arguments.".into()),
    }
}

fn number(text: &str) -> Result<i64> {
    text.trim_start_matches('#')
        .parse()
        .map_err(|_| anyhow::anyhow!("Give a task number."))
}
