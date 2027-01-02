//! One bot per installation. Telegram routes /command@bot to the right listener even
//! with group privacy on. No host has to acknowledge another host's updates.
mod api;
mod project;
mod setup;
pub use setup::{autostart, background, off, private, setup};

use crate::{
    db::{Db, now},
    files::Home,
    shutdown,
};
use anyhow::{Context, Result, ensure};
use api::Bot;
use project::Snapshot;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    bot: String,
    chat: i64,
    reports: Option<i64>,
    owners: Vec<i64>,
    projects: BTreeMap<String, String>,
}

impl Settings {
    fn load(home: &Home, bot: &Bot) -> Result<Self> {
        let path = home.0.join("telegram.yaml");
        let text = fs::read_to_string(&path)
            .with_context(|| format!("Set up {} first.", path.display()))?;
        let settings: Self = serde_yaml_ng::from_str(&text)?;
        ensure!(
            bot.name.eq_ignore_ascii_case(&settings.bot),
            "The token belongs to @{}, not the bot in telegram.yaml.",
            bot.name
        );
        ensure!(
            settings.chat != 0
                && settings.reports != Some(0)
                && !settings.owners.is_empty()
                && settings.owners.iter().all(|id| *id > 0)
                && !settings.projects.is_empty(),
            "Set the chat, owners and projects in telegram.yaml."
        );
        for (alias, name) in &settings.projects {
            ensure!(
                !alias.is_empty()
                    && alias
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
                "Use letters, digits, - and _ in project aliases."
            );
            ensure!(
                !name.is_empty() && !name.starts_with('.') && !name.contains('/'),
                "Invalid project name in telegram.yaml."
            );
        }
        Ok(settings)
    }

    fn addressed<'a>(&self, update: &'a Value) -> Option<(i64, &'a str, &'a str)> {
        let msg = &update["message"];
        if msg["chat"]["id"].as_i64()? != self.chat || !self.owners.contains(&sender(msg)?) {
            return None;
        }
        let (command, args) = word(msg["text"].as_str()?.strip_prefix('/')?);
        let (action, name) = command.split_once('@')?;
        if !name.eq_ignore_ascii_case(&self.bot) {
            return None;
        }
        Some((msg["message_id"].as_i64()?, action, args))
    }
}

fn sender(msg: &Value) -> Option<i64> {
    if msg["from"]["is_bot"] != false
        || !msg["sender_chat"].is_null()
        || !msg["forward_origin"].is_null()
        || !msg["via_bot"].is_null()
        || !matches!(
            msg["chat"]["type"].as_str()?,
            "group" | "supergroup" | "private"
        )
    {
        return None;
    }
    msg["from"]["id"].as_i64().filter(|id| *id > 0)
}

fn word(text: &str) -> (&str, &str) {
    let text = text.trim();
    let (first, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (first, rest.trim())
}

struct Question {
    id: i64,
    answer: JoinHandle<String>,
}

/// A bot's own database stays on this host, outside the projects and their exports.
struct Listener<'a> {
    home: &'a Home,
    bot: Bot,
    settings: Option<&'a Settings>,
    db: Connection,
    question: Option<Question>,
}

pub fn run(home: &Home, token: &str, identify: bool, port: Option<u16>) -> Result<()> {
    let lock = File::create(home.0.join("telegram.lock"))?;
    lock.try_lock()
        .context("A Telegram listener is already running here.")?;
    listen(home, Bot::connect(token, port)?, identify)
}

fn database(home: &Home, bot: &Bot) -> Result<Connection> {
    let db = Connection::open(home.0.join(format!("telegram-{}.db", bot.id)))?;
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS cursor (id INTEGER PRIMARY KEY, next INTEGER, seen INTEGER);
        CREATE TABLE IF NOT EXISTS replies (id INTEGER PRIMARY KEY, chat INTEGER, message INTEGER, text TEXT);
        CREATE TABLE IF NOT EXISTS reports (chat INTEGER, alias TEXT, project TEXT, digest TEXT, event INTEGER,
            PRIMARY KEY (chat, alias, project));")?;
    Ok(db)
}

fn listen(home: &Home, bot: Bot, identify: bool) -> Result<()> {
    let settings = (!identify)
        .then(|| Settings::load(home, &bot))
        .transpose()?;
    let db = database(home, &bot)?;
    eprintln!("Listening as @{}.", bot.name);
    let mut listener = Listener {
        home,
        bot,
        settings: settings.as_ref(),
        db,
        question: None,
    };
    while !shutdown::asked(home) {
        listener.completed()?;
        if let Err(error) = listener.cycle() {
            eprintln!("{error:#}");
            let wait = Duration::from_secs(std::mem::take(&mut listener.bot.retry_after).max(5));
            let start = Instant::now();
            while !shutdown::asked(home) && start.elapsed() < wait {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    if let Some(question) = listener.question.take() {
        listener.finish(question)?;
    }
    Ok(())
}

impl Listener<'_> {
    fn cycle(&mut self) -> Result<()> {
        if let Some(settings) = self.settings {
            self.send_replies(settings.chat)?;
            for (alias, name) in &settings.projects {
                if shutdown::asked(self.home) {
                    return Ok(());
                }
                if let Err(error) = self.report(settings, alias, name) {
                    if self.bot.retry_after > 0 {
                        return Err(error);
                    }
                    eprintln!("{alias}: {error:#}");
                }
            }
        }
        if shutdown::asked(self.home) {
            return Ok(());
        }
        // Telegram may choose a new random update ID after a week without messages.
        let mut next = self
            .db
            .query_row(
                "SELECT next FROM cursor WHERE seen > ?1",
                [now() - 6 * 86400],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        for update in self.bot.updates(next, self.settings.is_none())? {
            if shutdown::asked(self.home) {
                break;
            }
            let id = update["update_id"]
                .as_i64()
                .context("Missing Telegram update ID.")?;
            if id < next {
                continue;
            }
            next = id + 1;
            let command = self.settings.as_ref().and_then(|s| s.addressed(&update));
            // Claim before doing anything that could run twice. If killed between here and
            // recording the result, tell the owner to check, never repeat the command.
            let claim = self.db.unchecked_transaction()?;
            claim.execute(
                "INSERT OR REPLACE INTO cursor VALUES (1,?1,?2)",
                [next, now()],
            )?;
            if let (Some(settings), Some((message, _, _))) = (&self.settings, command) {
                claim.execute(
                    "INSERT INTO replies VALUES (?1,?2,?3,?4)",
                    params![
                        id,
                        settings.chat,
                        message,
                        format!(
                            "@{} · Interrupted. Check the project before trying again.",
                            self.bot.name
                        )
                    ],
                )?;
            }
            claim.commit()?;
            if let Some((_, action, args)) = command {
                let date = update["message"]["date"].as_i64().unwrap_or_default();
                if !(now() - 600..=now() + 60).contains(&date) {
                    self.answer(
                        id,
                        &format!("@{} · This message expired. Send it again.", self.bot.name),
                    )?;
                } else {
                    self.handle(id, action, args)?;
                }
            } else if self.settings.is_none() {
                let msg = if update["channel_post"].is_object() {
                    &update["channel_post"]
                } else {
                    &update["message"]
                };
                println!("Chat {} · sender {}", msg["chat"]["id"], msg["from"]["id"]);
            }
        }
        Ok(())
    }

    fn handle(&mut self, id: i64, action: &str, args: &str) -> Result<()> {
        let settings = self.settings.as_ref().unwrap();
        let bot = &self.bot.name;
        if action == "projects" {
            let names = settings
                .projects
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return self.answer(id, &format!("@{bot} · {names}"));
        }
        if action == "help" {
            return self.answer(id, &format!("@{bot}\n{}", project::help(bot)));
        }
        let (alias, args) = word(args);
        let Some(name) = settings.projects.get(alias) else {
            return self.answer(
                id,
                &format!("@{bot} · Choose a project from /projects@{bot}."),
            );
        };
        let address = format!("@{bot} {alias}");
        let work = self.home.project(name);
        if action == "ask"
            && !args.is_empty()
            && self.question.is_none()
            && let Ok(project) = work
        {
            let question = args.to_owned();
            let answer = thread::spawn(move || {
                let text = project::ask(project, &address, &question).unwrap_or_else(|error| {
                    eprintln!("{address}: {error:#}");
                    "The operator could not answer. Try again or check the listener log.".into()
                });
                format!("{address} · {text}")
            });
            self.question = Some(Question { id, answer });
            return Ok(());
        }
        let text = match action {
            "ask" if args.is_empty() => "Include a question.".into(),
            "ask" if self.question.is_some() => "Still answering another question. Try again shortly.".into(),
            _ => work.and_then(|p| project::command(&p, action, args)).unwrap_or_else(|error| {
                eprintln!("{address}: {error:#}");
                format!("Could not complete /{action}. Check /status@{bot} {alias} or the listener log.")
            }),
        };
        self.answer(id, &format!("{address} · {text}"))
    }

    fn answer(&self, id: i64, text: &str) -> Result<()> {
        self.db
            .execute("UPDATE replies SET text=?2 WHERE id=?1", (id, text))?;
        Ok(())
    }

    fn completed(&mut self) -> Result<()> {
        if self
            .question
            .as_ref()
            .is_some_and(|q| q.answer.is_finished())
        {
            let question = self.question.take().unwrap();
            self.finish(question)?;
        }
        Ok(())
    }

    fn finish(&self, question: Question) -> Result<()> {
        if let Ok(text) = question.answer.join() {
            self.answer(question.id, &text)?;
        }
        Ok(())
    }

    fn send_replies(&mut self, chat: i64) -> Result<()> {
        let mut query = self
            .db
            .prepare("SELECT id, message, text FROM replies WHERE chat=?1 ORDER BY id")?;
        let mut rows = query.query([chat])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            if self.question.as_ref().is_some_and(|q| q.id == id) || shutdown::asked(self.home) {
                continue;
            }
            self.bot
                .send(chat, &row.get::<_, String>(2)?, Some(row.get(1)?))?;
            self.db.execute("DELETE FROM replies WHERE id=?1", [id])?;
        }
        Ok(())
    }

    fn report(&mut self, settings: &Settings, alias: &str, name: &str) -> Result<()> {
        let chat = settings.reports.unwrap_or(settings.chat);
        let last: Option<(String, i64)> = self
            .db
            .query_row(
                "SELECT digest,event FROM reports WHERE chat=?1 AND alias=?2 AND project=?3",
                params![chat, alias, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let since = last.as_ref().map(|(_, id)| *id);
        let read = || {
            let project = self.home.project(name)?;
            let db = Db::open(&project)?;
            Snapshot::read(&project, &db, since)
        };
        let current = read().unwrap_or_else(|error| {
            eprintln!("{alias}: {error:#}");
            Snapshot {
                tasks: Vec::new(),
                headline: "The project could not be opened. Check its settings on this host."
                    .into(),
                event: since.unwrap_or_default(),
                finished: Vec::new(),
            }
        });
        let previous = last.as_ref().map_or("", |(digest, _)| digest.as_str());
        let (digest, update) = current.changes(previous);
        if let Some(text) = update {
            self.bot
                .send(chat, &format!("@{} {alias}\n{text}", self.bot.name), None)?;
        } else if since == Some(current.event) {
            return Ok(());
        }
        self.db.execute(
            "INSERT OR REPLACE INTO reports VALUES (?1,?2,?3,?4,?5)",
            params![chat, alias, name, digest, current.event],
        )?;
        Ok(())
    }
}
