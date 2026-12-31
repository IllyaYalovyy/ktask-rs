//! The operator: a small, quick model for what needs a look but no engineer. It decides whether
//! a command that has gone quiet is stuck, what is left over once a task is delivered, and what
//! a long discussion said. It is a help, never a condition: without it work goes on.
use crate::{
    db::{Missed, NewStep, Task, now},
    disk,
    git::Repo,
    process::{Command, Running},
    prompt::{Vars, render},
    text::{self, duration, or_none, tail},
    turn::{Ask, Crew, End, Record},
    watch::{Process, Watch, uptime},
    workflow::Step,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{cmp::Reverse, collections::BTreeMap, os::unix::fs::MetadataExt, path::Path};

/// An entry of a large folder is shown from this size on, so that a part of the folder can go.
const SHOWN_INSIDE: u64 = 1 << 20;

#[derive(Deserialize, Serialize)]
struct Tidy {
    sentence: String,
    remove: Vec<Removal>,
}

impl crate::turn::Answer for Tidy {}

#[derive(Deserialize, Serialize)]
struct Removal {
    path: String,
    reason: String,
}

/// Something in the folder that is not part of the project, with its largest entries.
struct Leftover {
    path: String,
    bytes: u64,
    inside: Vec<(String, u64)>,
}

/// The space a file or folder takes on the disk. Links are not followed.
fn size(path: &Path) -> u64 {
    let Ok(found) = path.symlink_metadata() else {
        return 0;
    };
    let mut bytes = found.blocks() * 512;
    if found.is_dir() {
        let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
        bytes += entries.map(|entry| size(&entry.path())).sum::<u64>();
    }
    bytes
}

/// Where the list of what lay beside the project's files before a task began is kept.
fn lay_there(task: i64) -> String {
    format!("lay-there:{task}")
}

impl Leftover {
    /// `large`: from this size on a folder shows what is in it.
    fn measure(work: &Path, path: &str, large: u64) -> Self {
        let full = work.join(path);
        let mut inside = Vec::new();
        if full.symlink_metadata().is_ok_and(|found| found.is_dir()) {
            for entry in std::fs::read_dir(&full).into_iter().flatten().flatten() {
                let name = entry.file_name();
                let name = format!("{}/{}", path.trim_end_matches('/'), name.to_string_lossy());
                inside.push((name, size(&entry.path())));
            }
        }
        let bytes = size(&full);
        inside.sort_by_key(|(_, bytes)| Reverse(*bytes));
        inside.retain(|(_, part)| bytes >= large && *part >= SHOWN_INSIDE);
        inside.truncate(8);
        Self {
            path: path.to_owned(),
            bytes,
            inside,
        }
    }

    fn describe(&self) -> String {
        let mut lines = vec![format!("- {} ({})", self.path, text::bytes(self.bytes))];
        for (path, bytes) in &self.inside {
            lines.push(format!("  - {path} ({})", text::bytes(*bytes)));
        }
        lines.join("\n")
    }
}

/// The record of a discussion that agents read instead of its earlier messages.
#[derive(Deserialize)]
struct Summary {
    asked: String,
    summary: String,
}

impl crate::turn::Answer for Summary {}

#[derive(Debug, Deserialize)]
struct Verdict {
    action: Action,
    sentence: String,
}

impl crate::turn::Answer for Verdict {}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Stop,
    Wait,
}

/// A command the operator wants to end.
pub struct Stuck {
    pub minutes: String,
    pub sentence: String,
}

/// Processor time used by everything in the sandbox: a command can wait for a server that an
/// earlier command left behind.
fn worked(running: &Running) -> f64 {
    running.inside().iter().map(|p| p.worked).sum()
}

/// How long ago the command began.
fn age(processes: &[Process]) -> String {
    let first = processes.iter().map(|p| p.started).fold(f64::MAX, f64::min);
    duration((uptime() - first) as i64)
}

impl Crew {
    /// Remembers, once per task, what lies beside the project's files before the task begins.
    pub fn note_what_lay_there(&self, task: i64, repo: &Repo) -> Result<()> {
        if self.db.meta(&lay_there(task))?.is_empty() {
            let found = serde_json::to_string(&repo.untracked()?)?;
            self.db.set_meta(&lay_there(task), &found)?;
        }
        Ok(())
    }

    /// Lets the operator remove what a delivered task left beside the project's files. Only
    /// what was shown to it can go, and nothing that Git keeps. Returns false if the owner
    /// interrupted.
    pub fn tidy(
        &self,
        task: &Task,
        step: &Step,
        prompt: &str,
        repo: &Repo,
        version: &str,
    ) -> Result<bool> {
        let work = self.project.work();
        let worth_a_look = self.config.tidy_above_mb << 20;
        // Only what the task brought: what lay there before may be the owner's.
        let before = self.db.meta(&lay_there(task.id))?;
        let before: Option<Vec<String>> = serde_json::from_str(&before).ok();
        let mut found: Vec<Leftover> = repo
            .untracked()?
            .iter()
            .filter(|path| before.as_ref().is_some_and(|b| !b.contains(path)))
            .map(|path| Leftover::measure(&work, path, worth_a_look))
            .collect();
        self.db.set_meta(&lay_there(task.id), "")?;
        found.sort_by_key(|item| Reverse(item.bytes));
        found.truncate(30);
        let all: u64 = found.iter().map(|item| item.bytes).sum();
        if all < worth_a_look {
            let id = self.db.start_step(&NewStep {
                task: Some(task),
                step: &step.id,
                kind: "operator",
                workflow_hash: Some(version),
                ..NewStep::default()
            })?;
            let sentence = format!(
                "Nothing to tidy up: the task left {} beside the project's files.",
                text::bytes(all)
            );
            self.db.end_step(id, "passed", &sentence, None)?;
            return Ok(true);
        }
        let listed: Vec<String> = found.iter().map(Leftover::describe).collect();
        let waiting: Vec<String> = self
            .db
            .queue()?
            .iter()
            .filter(|other| other.id != task.id)
            .map(|other| format!("- #{} {}", other.id, other.title))
            .collect();
        let mut vars = self.vars(Some(task))?;
        vars.insert("leftovers", listed.join("\n"));
        vars.insert("disk", disk::of(&work)?.to_string());
        let limit = self.project.disk_limit()?;
        vars.insert("disk_limit", limit.map_or(String::new(), |l| l.to_string()));
        vars.insert("waiting", or_none(waiting.join("\n")));
        let model = self.model("operator", "operator")?;
        let end = self.turn::<Tidy>(Ask {
            task: Some(task),
            step: &step.id,
            kind: "operator",
            role: "operator",
            model: &model,
            session: None,
            prompt: render(&self.project, prompt, &vars)?,
            schema: "tidy",
            part: None,
            workflow_hash: Some(version),
            tree: None,
            vars,
        });
        let (id, answer) = match end {
            Ok(End::Answer { step, answer }) => (step, answer),
            Ok(End::Interrupted) => return Ok(false),
            Ok(End::Blocked(_) | End::ModelChanged) => return Ok(true),
            Err(error) => {
                let text = format!(
                    "The operator could not tidy up after #{}: {error:#}",
                    task.id
                );
                self.db.event(Some(task.id), &text)?;
                return Ok(true);
            }
        };
        let mut record = self.record(id, Some(task.id), &step.id)?;
        let mut freed = 0;
        for item in &answer.remove {
            let shown = found
                .iter()
                .flat_map(|left| {
                    [(&left.path, left.bytes)]
                        .into_iter()
                        .chain(left.inside.iter().map(|(p, b)| (p, *b)))
                })
                .find(|(path, _)| path.trim_end_matches('/') == item.path.trim_end_matches('/'));
            let Some((path, bytes)) = shown else {
                record.log(&format!(
                    "── Not removed, it was not on the list: {}",
                    item.path
                ))?;
                continue;
            };
            let full = work.join(path);
            let removed = match full.symlink_metadata() {
                Ok(found) if found.is_dir() => std::fs::remove_dir_all(&full),
                Ok(_) => std::fs::remove_file(&full),
                // It went with the folder it was in.
                Err(_) => continue,
            };
            match removed {
                Ok(()) => {
                    freed += bytes;
                    let size = text::bytes(bytes);
                    record.log(&format!("── Removed {path} ({size}): {}", item.reason))?;
                }
                Err(error) => record.log(&format!("── {path} could not be removed: {error}"))?,
            }
        }
        if freed > 0 {
            let sentence = format!("{} Freed {}.", answer.sentence.trim(), text::bytes(freed));
            self.db
                .conn
                .execute("UPDATE steps SET sentence=?2 WHERE id=?1", (id, &sentence))?;
            self.db.event(Some(task.id), &sentence)?;
        }
        Ok(true)
    }

    /// Once the messages after a topic's summary hold more words than the settings allow, the
    /// operator writes the summary anew from the old one and those messages. Only what the Lead
    /// has answered goes into it, so that a reply still reads its new messages in full. A summary
    /// that cannot be written leaves the old one, and agents read more messages until the next.
    /// Its step belongs to the project, not to a task's attempt: a summary is about a topic, and
    /// must not count as a visit of a workflow step that has the same name.
    pub fn summarize(&self, topic: i64) -> Result<()> {
        let Err(error) = self.summarize_now(topic) else {
            return Ok(());
        };
        let reason = format!("{error:#}");
        self.db.miss_summary(topic, &Missed::Failed(reason))
    }

    fn summarize_now(&self, topic: i64) -> Result<()> {
        let limit = self.summarize_after()?;
        let Some(before) = self.db.summaries("t.id = ?1", topic)?.pop() else {
            return Ok(());
        };
        let at = now();
        let messages = self.db.messages("m.topic = ?1", topic)?;
        let start = messages.partition_point(|m| m.id <= before.upto);
        let covered_end = messages[start..]
            .iter()
            .position(|m| !m.answered)
            .map_or(messages.len(), |open| start + open);
        let read = &messages[start..covered_end];
        // Upgrade dated quotes to message ids when their source is clear. If an old quote
        // could come from more than one message, rebuild from the original discussion.
        let asked: Option<Vec<_>> = before
            .asked
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let message = text::quote_message(line, messages[..start].iter())?;
                let (_, quote) = line.split_once("] ")?;
                Some(format!("{} {quote}", text::quote_header(message)))
            })
            .collect();
        let (asked, summary, to_read) = match asked {
            Some(asked) => (asked.join("\n"), before.summary.clone(), read),
            None => (String::new(), String::new(), &messages[..covered_end]),
        };
        let words: usize = to_read
            .iter()
            .map(|m| m.body.split_whitespace().count())
            .sum();
        if limit == 0 || read.is_empty() || words <= limit {
            return Ok(());
        }
        let vars = Vars::from([
            ("topic", before.title.clone()),
            ("asked", asked),
            ("summary", summary),
            ("messages", text::summary_conversation(to_read)),
        ]);
        let model = self.model("operator", "operator")?;
        let end = self.turn::<Summary>(Ask {
            task: None,
            step: "summary",
            kind: "operator",
            role: "operator",
            model: &model,
            session: None,
            prompt: render(&self.project, "operator-summary", &vars)?,
            schema: "summary",
            part: None,
            workflow_hash: None,
            tree: None,
            vars,
        })?;
        if let End::Answer { step, answer } = end {
            let refused = answer
                .asked
                .lines()
                .filter(|line| !line.trim().is_empty())
                .find(|line| {
                    !messages[..covered_end]
                        .iter()
                        .filter(|message| message.author == "owner")
                        .any(|message| {
                            let prefix = format!("{} ", text::quote_header(message));
                            line.strip_prefix(&prefix).is_some_and(|quote| {
                                !quote.trim().is_empty() && message.body.contains(quote)
                            })
                        })
                });
            if let Some(line) = refused {
                self.db
                    .miss_summary(topic, &Missed::Refused(line.to_owned()))?;
                self.db.conn.execute(
                    "UPDATE steps SET sentence=?2 WHERE id=?1",
                    (
                        step,
                        "Not kept: the summary quotes words the owner did not write.",
                    ),
                )?;
                return Ok(());
            }
            let kept = self.db.keep_summary(
                topic,
                before.upto,
                read,
                at,
                &answer.asked,
                &answer.summary,
            )?;
            if !kept {
                let sentence = "Not kept: the discussion changed meanwhile.";
                self.db
                    .conn
                    .execute("UPDATE steps SET sentence=?2 WHERE id=?1", (step, sentence))?;
            }
        }
        Ok(())
    }

    /// The setting as it is now, so that a change counts from the next prompt on.
    pub fn summarize_after(&self) -> Result<usize> {
        let project = self.project.home.project(&self.project.name)?;
        Ok(project.config()?.summarize_after_words)
    }

    pub fn watch(&self) -> Watch {
        Watch::new(self.config.stuck_after_minutes * 60.0)
    }

    /// Asks the operator about a command once it has done almost nothing for too long.
    pub fn stuck(
        &self,
        task: Option<&Task>,
        watch: &mut Watch,
        running: &Running,
        command: &Command,
        record: &mut Record,
    ) -> Result<Option<Stuck>> {
        if !watch.due(uptime()) {
            return Ok(None);
        }
        let processes = running.of(command);
        if processes.is_empty() || !watch.quiet(uptime(), worked(running)) {
            return Ok(None);
        }
        let mut output: BTreeMap<String, String> =
            processes.iter().flat_map(Process::output_files).collect();
        if command.since.is_none() {
            let log = std::fs::read_to_string(record.dir.join("log.txt"))?;
            output.insert("The check's own output".into(), log);
        }
        let output: Vec<String> = output
            .iter()
            .filter(|(_, text)| !text.trim().is_empty())
            .map(|(name, text)| format!("{name}:\n```\n{}\n```", tail(text, 40, 4000)))
            .collect();
        let list: Vec<String> = processes.iter().map(Process::describe).collect();
        let minutes = age(&processes);
        let vars = Vars::from([
            ("command", command.text.chars().take(6000).collect()),
            ("minutes", minutes.clone()),
            ("quiet", duration(watch.patience() as i64)),
            ("processes", list.join("\n")),
            ("output", or_none(output.join("\n\n"))),
        ]);
        let model = self.model("operator", "operator")?;
        let end = self.turn::<Verdict>(Ask {
            task,
            step: "operator",
            kind: "operator",
            role: "operator",
            model: &model,
            session: None,
            prompt: render(&self.project, "operator-look", &vars)?,
            schema: "operator",
            part: None,
            workflow_hash: None,
            tree: None,
            vars,
        });
        match end {
            Ok(End::Answer { answer, .. }) if answer.action == Action::Stop => {
                // It may have gone on, or ended, while the operator was thinking.
                if running.of(command).is_empty() || !watch.still(worked(running)) {
                    return Ok(None);
                }
                return Ok(Some(Stuck {
                    minutes,
                    sentence: answer.sentence,
                }));
            }
            Ok(End::Answer { answer, .. }) => {
                record.log(&format!("── The operator lets it run: {}", answer.sentence))?;
            }
            Ok(End::Interrupted | End::Blocked(_) | End::ModelChanged) => {}
            Err(error) => record.log(&format!("── The operator could not look: {error:#}"))?,
        }
        watch.wait_longer();
        Ok(None)
    }

    /// Ends a stuck command of an agent and tells the agent why, in the command's own output.
    /// When a developer's commands get stuck again and again, the approach is wrong, so the Lead
    /// says how to go on. Returns a question only the owner can decide, if the Lead has one.
    pub fn stop_command(
        &self,
        task: Option<&Task>,
        developer: bool,
        running: &Running,
        command: &Command,
        stuck: &Stuck,
        record: &mut Record,
    ) -> Result<Option<String>> {
        let Stuck { minutes, sentence } = stuck;
        let mut vars = Vars::from([
            ("command", command.text.clone()),
            ("minutes", minutes.clone()),
            ("sentence", sentence.clone()),
            ("answer", String::new()),
        ]);
        let mut question = None;
        if let Some(task) = task.filter(|_| developer) {
            let mut stops = self.db.query_steps(
                "WHERE task=?1 AND run=?2 AND kind='operator' AND result ->> '$.action' = 'stop'
                 ORDER BY id",
                [task.id, task.run],
            )?;
            stops.pop(); // This one.
            if !stops.is_empty() {
                let earlier: Vec<String> =
                    stops.iter().map(|s| format!("- {}", s.sentence)).collect();
                vars.insert("earlier", earlier.join("\n"));
                let ask = render(&self.project, "operator-ask-lead", &vars)?;
                if let Some(answer) = self.lead_answer(task, "operator", ask.text())? {
                    vars.insert("answer", answer.answer);
                    question = answer.owner_question;
                }
            }
        }
        let told = render(&self.project, "operator-stopped", &vars)?;
        running.end(command, told.text());
        self.note_stop(task, "a command", stuck, record)?;
        Ok(question)
    }

    /// Keeps in the activity and in the step's log that something was stopped.
    pub fn note_stop(
        &self,
        task: Option<&Task>,
        what: &str,
        stuck: &Stuck,
        record: &mut Record,
    ) -> Result<()> {
        let Stuck { minutes, sentence } = stuck;
        let text = format!("The operator stopped {what} after {minutes}: {sentence}");
        record.log(&format!("── {text}"))?;
        self.db.event(task.map(|t| t.id), &text)
    }
}

#[derive(Deserialize)]
struct TelegramAnswer {
    sentence: String,
}

impl crate::turn::Answer for TelegramAnswer {}

impl Crew {
    /// A standalone reply. Take the same lock as Discussion while recording a reply so a
    /// simultaneous export or Lead cannot treat a live step as abandoned.
    pub fn telegram_answer(&self, vars: Vars) -> Result<String> {
        let lock = self.reply_works.as_ref().expect("a reply crew");
        lock.try_lock().map_err(|_| {
            anyhow::anyhow!("The project is busy answering or exporting. Try again shortly.")
        })?;
        let model = self.model("operator", "operator")?;
        let end = self.turn::<TelegramAnswer>(Ask {
            task: None,
            step: "telegram",
            kind: "operator",
            role: "operator",
            model: &model,
            session: None,
            prompt: render(&self.project, "operator-telegram", &vars)?,
            schema: "telegram",
            part: None,
            workflow_hash: None,
            tree: None,
            vars,
        })?;
        match end {
            End::Answer { answer, .. } if !answer.sentence.trim().is_empty() => Ok(answer.sentence),
            _ => anyhow::bail!("The operator did not finish answering."),
        }
    }
}
