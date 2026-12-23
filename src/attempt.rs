//! What the steps of a task's current attempt say about how it stands: what the work is, how a
//! developer's turn ended, how many tries a step used, and which checks and reviews saw the work
//! as it is. The runner and the Lead ask it here, from one reading of the steps, so that what a
//! kind of step or a way a turn ends means is said once.
use crate::{
    db::{Db, StepRow, Task},
    turn::Answer,
    workflow::Git,
};
use anyhow::Result;
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};

/// A developer's answer, as the turn gave it and as its step keeps it.
#[derive(Deserialize)]
pub struct Work {
    pub result: String,
    pub blocked_on: Option<String>,
    /// A failure that no change of the project can repair. Missing in what an older version saved.
    #[serde(default)]
    pub outside: Option<Outside>,
    /// What can be tried only in a special environment, each to be made testable on standard
    /// Linux as work of its own. Missing in what an older version saved.
    #[serde(default)]
    pub environment: Vec<Item>,
}

/// What the developer reports about a check that fails for a reason outside the project.
#[derive(Deserialize)]
pub struct Outside {
    #[serde(flatten)]
    pub item: Item,
    /// The check needs a special environment: the item makes it testable on standard Linux, and
    /// the check passes once that is delivered. Missing in what an older version saved.
    #[serde(default)]
    pub special_environment: bool,
}

/// Separate work the developer reports for Incoming.
#[derive(Deserialize)]
pub struct Item {
    /// An item in Incoming or the queue that already describes it.
    pub same_as: Option<i64>,
    pub title: String,
    pub why: String,
    pub who: String,
    pub if_skipped: String,
    pub advice: String,
    pub technical: String,
    pub complexity: String,
}

/// The steps of one attempt, oldest first, as they were when it was read.
pub struct Attempt {
    steps: Vec<StepRow>,
    /// The newest step there was when the owner last changed the files during a pause of a
    /// review: what was made up to then does not count. Zero if never.
    changed: i64,
}

/// How a developer's turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// It gave work, and what it says describes the work.
    Work,
    /// It found that the failure lies outside the project: a complete answer that gave no work.
    /// The visit after it follows a new run of the check, and used up no try.
    Outside,
    /// It was cut short, or could not go on without an answer: the next visit of its step
    /// continues it.
    Unfinished,
}

impl Work {
    /// The one rule for how a developer's answer ends its turn: the runner goes on by it, its
    /// step is saved by it, and it is read back by it.
    pub fn turn(&self) -> Turn {
        if self.outside.is_some() {
            Turn::Outside
        } else if self.result == "blocked" {
            Turn::Unfinished
        } else {
            Turn::Work
        }
    }
}

impl Answer for Work {
    /// An answer that gave no work is not kept as passed.
    fn state(&self) -> &'static str {
        match self.turn() {
            Turn::Work => "passed",
            Turn::Outside | Turn::Unfinished => "interrupted",
        }
    }
}

impl Turn {
    /// How a developer's turn that was saved ended. One without an answer was cut short.
    pub fn of(turn: &StepRow) -> Self {
        turn.result
            .as_deref()
            .and_then(|result| serde_json::from_str::<Work>(result).ok())
            .map_or(Self::Unfinished, |answer| answer.turn())
    }
}

impl Attempt {
    pub fn of(db: &Db, task: &Task) -> Result<Self> {
        let steps = db.query_steps("WHERE task=?1 AND run=?2 ORDER BY id", [task.id, task.run])?;
        let changed = db.conn.query_row(
            "SELECT files_changed FROM tasks WHERE id=?1",
            [task.id],
            |row| row.get(0),
        )?;
        Ok(Self { steps, changed })
    }

    fn latest(&self, what: impl Fn(&StepRow) -> bool) -> Option<&StepRow> {
        self.steps.iter().rev().find(|step| what(step))
    }

    /// The developer's latest turn that gave work. What it says describes the work to the
    /// reviewers, the Lead, the version step, the commit message and History.
    pub fn work(&self) -> Option<&StepRow> {
        self.latest(|s| s.kind == "developer" && Turn::of(s) == Turn::Work)
    }

    /// The developer's latest turn, however it ended.
    pub fn last_turn(&self) -> Option<&StepRow> {
        self.latest(|s| s.kind == "developer")
    }

    /// In how many rounds before `round` the attempt came to `step`.
    pub fn tries(&self, step: &str, round: i64) -> i64 {
        let rounds: BTreeSet<i64> = self
            .steps
            .iter()
            .filter(|s| s.step == step && s.round < round)
            .filter(|s| s.kind != "developer" || Turn::of(s) != Turn::Outside)
            .map(|s| s.round)
            .collect();
        rounds.len() as i64
    }

    /// Whether `step` came already, and nothing the developer did followed it.
    pub fn unchanged_since(&self, step: &str) -> bool {
        self.steps
            .iter()
            .rposition(|s| s.step == step)
            .is_some_and(|visit| {
                self.steps[visit + 1..]
                    .iter()
                    .all(|s| s.kind != "developer")
            })
    }

    /// The latest time `step` passed in a round before `round`.
    pub fn passed_before(&self, step: &str, round: i64) -> Option<&StepRow> {
        self.latest(|s| s.step == step && s.state == "passed" && s.round < round)
    }

    /// Whether this review passed in this round on exactly these files, after the owner last
    /// changed them.
    pub fn reviewed_in(&self, step: &str, round: i64, prompt: &str, tree: &str) -> bool {
        self.steps.iter().any(|s| {
            s.round == round
                && s.step == step
                && s.prompt.as_deref() == Some(prompt)
                && s.tree.as_deref() == Some(tree)
                && s.state == "passed"
                && s.id > self.changed
        })
    }

    /// Whether the owner changed the files while a turn of this step in this round was paused:
    /// the latest turn of some prompt of it ended without an answer, came after the last change
    /// that was noted, and was given other files than `tree`. A reviewer's turn and the Lead's
    /// decision cannot write, so nothing else could have changed them. A turn of an older
    /// version saved no files and shows nothing.
    pub fn changed_during_pause(&self, step: &str, round: i64, tree: &str) -> bool {
        let turns = || {
            self.steps.iter().filter(|s| {
                s.step == step && s.round == round && matches!(s.kind.as_str(), "reviewer" | "lead")
            })
        };
        turns().any(|cut| {
            cut.state == "interrupted"
                && cut.id > self.changed
                && cut.tree.as_deref().is_some_and(|files| files != tree)
                && !turns().any(|later| later.id > cut.id && later.prompt == cut.prompt)
        })
    }

    /// The steps with a passed review in this round, in the order they first passed.
    pub fn review_order(&self, round: i64) -> Vec<&str> {
        let mut order: Vec<&str> = Vec::new();
        for s in &self.steps {
            let passed = s.round == round && s.kind == "reviewer" && s.state == "passed";
            if passed && !order.contains(&s.step.as_str()) {
                order.push(&s.step);
            }
        }
        order
    }

    /// The newest passed review of each reviewer in a round that was made after the owner last
    /// changed the files. What the workflow's own steps change after a review does not make it
    /// outdated.
    pub fn reviews(&self, round: i64) -> Vec<&StepRow> {
        let mut newest: Vec<&StepRow> = Vec::new();
        for s in &self.steps {
            if s.round == round
                && s.kind == "reviewer"
                && s.state == "passed"
                && s.id > self.changed
            {
                newest.retain(|n| (&n.step, &n.prompt) != (&s.step, &s.prompt));
                newest.push(s);
            }
        }
        newest
    }

    /// Whether a reviewer has seen the work.
    pub fn reviewed(&self) -> bool {
        self.steps
            .iter()
            .any(|s| s.kind == "reviewer" && s.state == "passed")
    }

    /// The sentence of a task that stopped: the last thing said, also after a delivery, since
    /// what stopped it is what the owner has to read.
    pub fn stop_sentence(&self) -> String {
        self.latest(|s| !s.sentence.is_empty())
            .map(|s| s.sentence.clone())
            .unwrap_or_default()
    }

    /// The latest judgement in words of a finished task: the work's when it was delivered, else
    /// the last one.
    pub fn sentence(&self) -> String {
        let delivered = self
            .steps
            .iter()
            .any(|s| s.git.as_deref() == Some(Git::Deliver.name()) && s.state == "passed");
        let said = |s: &StepRow| {
            !s.sentence.is_empty()
                && (!delivered || s.kind == "developer" && Turn::of(s) == Turn::Work)
        };
        self.latest(said)
            .map(|s| s.sentence.clone())
            .unwrap_or_default()
    }

    /// The latest run of each check since the work last changed. Only these say something about
    /// the work as it is.
    pub fn checks(&self) -> Vec<&StepRow> {
        let changed = self
            .steps
            .iter()
            .rposition(|s| matches!(s.kind.as_str(), "developer" | "git"))
            .map_or(0, |at| at + 1);
        let mut latest: HashMap<&str, &StepRow> = HashMap::new();
        for check in self.steps[changed..].iter().filter(|s| s.kind == "check") {
            latest.insert(&check.step, check);
        }
        let mut checks: Vec<&StepRow> = latest.into_values().collect();
        checks.sort_by_key(|s| s.id);
        checks
    }

    /// The step that the Lead's help and the operator's looks came after, before step `found`:
    /// the one that showed what was wrong.
    pub fn evidence_before(&self, found: i64) -> Option<&StepRow> {
        let shows = ["check", "git", "developer", "reviewer"];
        self.latest(|s| s.id < found && shows.contains(&s.kind.as_str()))
    }
}
