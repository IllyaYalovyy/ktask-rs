//! The operator: a small, quick model that decides whether a command that has gone quiet is
//! stuck. It has no other job. It is a help, never a condition: without it work goes on.
use crate::{
    db::Task,
    process::{Command, Running},
    prompt::{Vars, render},
    text::{duration, or_none, tail},
    turn::{Ask, Crew, End, Record},
    watch::{Process, Watch, uptime},
};
use anyhow::Result;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
struct Verdict {
    action: Action,
    sentence: String,
}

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
        let end = self.turn::<Verdict>(Ask {
            task,
            step: "operator",
            kind: "operator",
            model: &self.config.models["operator"],
            session: None,
            prompt: render(&self.project, "operator-look", &vars)?,
            schema: "operator",
            part: None,
            workflow_hash: None,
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
            Ok(End::Interrupted | End::Blocked(_)) => {}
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
