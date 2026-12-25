//! What the screens show. It is read again only when a database, a log or the clock changed.
use super::{App, Screen};
use crate::{
    cli,
    db::{Db, Effort, Message, StepRow, Summary, Task, Topic, Worked},
    engine::{self, Runner},
    files::{Editable, Project},
    stats::{self, Group},
    workflow::Workflow,
};
use anyhow::{Context, Result};
use std::{collections::HashMap, path::PathBuf, time::SystemTime};

/// One project as the list of projects shows it. Its connection stays open.
pub struct Card {
    pub project: Project,
    pub db: Db,
    /// What the last read of the card was made from; none before the first.
    seen: Option<Seen>,
    replying: bool,
    /// As the last read of the card saw it.
    runner: Runner,
    pub current: Option<Task>,
    /// What Current shows unless the owner looks at another task: the current one, or else the
    /// first of the queue, which stands in the way of the rest.
    front: Option<Task>,
    pub situation: String,
    /// The runner does nothing until a provider accepts work again.
    pub waits: bool,
    /// Something waits for a provider's limit: the runner or a reply of the Lead.
    pub limited: bool,
    pub queued: usize,
    pub incoming: usize,
    pub incoming_is_empty: bool,
    pub history: usize,
    pub attention: usize,
    pub unread: i64,
    /// The statistics, which only the selected project shows and which take the longest to read.
    pub groups: Vec<Group>,
    pub health: String,
    /// The comparison they are for, and when they were read. None once the card changed.
    figures: Option<(usize, i64)>,
}

/// Tells whether anything a card shows can have changed since it was read.
#[derive(PartialEq)]
struct Seen {
    /// Writes of other connections, and of the card's own.
    others: i64,
    own: u64,
    /// When the owner last saved the project's settings.
    settings: Option<SystemTime>,
}

#[derive(Default)]
pub struct Data {
    pub tasks: Vec<Task>,
    pub steps: Vec<StepRow>,
    pub shown: Option<Task>,
    pub workflow: Option<Workflow>,
    pub topics: Vec<Topic>,
    pub messages: Vec<Message>,
    pub summary: Option<Summary>,
    pub files: Vec<Editable>,
    pub file_text: String,
    pub built_in: Option<String>,
    /// What each listed task took.
    pub efforts: HashMap<i64, Effort>,
    /// The working time of the shown task, or of each in History.
    pub worked: HashMap<i64, Worked>,
    /// The model that builds the shown task, with its effort.
    pub developer: String,
    /// Messages about the shown task: all and unread.
    pub talk: (i64, i64),
    /// Why the Lead's reply in the selected topic does not come yet.
    pub reply_waits: Option<String>,
    /// Why messages of the topic have no answer, if the Lead's reply failed.
    pub reply_failed: Option<String>,
}

/// A log or a prompt over the whole screen.
pub struct Viewer {
    pub title: String,
    pub path: PathBuf,
    pub text: String,
    size: u64,
    pub top: usize,
    pub follow: bool,
}

impl Viewer {
    fn read(&mut self) -> Result<bool> {
        const SHOWN: usize = 2 * 1024 * 1024;
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        if size == self.size {
            return Ok(false);
        }
        self.size = size;
        let text = String::from_utf8_lossy(&std::fs::read(&self.path)?).into_owned();
        self.text = crate::text::tail(&text, usize::MAX, SHOWN);
        Ok(true)
    }
}

impl App {
    pub(super) fn load_projects(&mut self) -> Result<()> {
        let name = |index: usize| self.cards.get(index).map(|c| c.project.name.clone());
        let open = self.open.and_then(name);
        let highlighted = name(self.lists[6].selected);
        let found = self.home.projects()?;
        self.unusable = found.unusable;
        self.cards = found
            .usable
            .into_iter()
            .map(|project| {
                Ok(Card {
                    db: Db::open(&project)?,
                    project,
                    seen: None,
                    replying: false,
                    runner: Runner::Idle,
                    current: None,
                    front: None,
                    situation: String::new(),
                    waits: false,
                    limited: false,
                    queued: 0,
                    incoming: 0,
                    incoming_is_empty: true,
                    history: 0,
                    attention: 0,
                    unread: 0,
                    groups: Vec::new(),
                    health: String::new(),
                    figures: None,
                })
            })
            .collect::<Result<_>>()?;
        // By name, as projects come and go above and below them.
        let position = |name: &Option<String>| {
            let named = |card: &Card| Some(&card.project.name) == name.as_ref();
            self.cards.iter().position(named)
        };
        let last = self.cards.len().saturating_sub(1);
        self.open = position(&open);
        self.lists[6].selected = position(&highlighted).unwrap_or(self.lists[6].selected.min(last));
        // The open project can no longer be opened: another one takes its place.
        if open.is_some() && self.open.is_none() {
            self.screen = Screen::Projects;
            self.open_selected();
        }
        Ok(())
    }

    /// The project that actions apply to.
    pub fn card(&self) -> Option<&Card> {
        let index = match self.screen {
            Screen::Projects => Some(self.list().selected),
            _ => self.open,
        };
        self.cards.get(index?)
    }

    pub fn topic(&self) -> Option<&Topic> {
        self.data.topics.get(self.list().selected)
    }

    pub(super) fn message(&self) -> Result<&Message> {
        self.data
            .messages
            .get(self.message)
            .context("Select a message first.")
    }

    pub(super) fn file(&self) -> Result<String> {
        let file = self.data.files.get(self.list().selected);
        Ok(file.context("Select a file first.")?.name.clone())
    }

    /// The task that the screen is about: the selected one, or the one shown on Current.
    pub fn task(&self) -> Option<Task> {
        match self.screen {
            Screen::Current => self.data.shown.clone(),
            Screen::Queue | Screen::Incoming | Screen::History => {
                self.data.tasks.get(self.list().selected).cloned()
            }
            _ => None,
        }
    }

    pub(super) fn rows(&self) -> usize {
        match self.screen {
            Screen::Current => self.data.steps.len(),
            Screen::Queue | Screen::Incoming | Screen::History => self.data.tasks.len(),
            Screen::Discussion => self.data.topics.len(),
            Screen::Prompts => self.data.files.len(),
            Screen::Projects => self.cards.len(),
        }
    }

    /// Reads what changed. Returns whether the screen has to be drawn again.
    pub(super) fn refresh(&mut self, acted: bool) -> Result<bool> {
        let mut changed = acted;
        // The owner corrects such a file outside these screens.
        if !self.unusable.is_empty() && self.home.projects()?.unusable != self.unusable {
            self.load_projects()?;
            changed = true;
        }
        for card in &mut self.cards {
            // Elapsed times move on while something runs.
            changed |= card.refresh()? || card.running();
        }
        if self.screen == Screen::Projects {
            let (selected, compare) = (self.list().selected, self.compare);
            if let Some(card) = self.cards.get_mut(selected) {
                changed |= card.read_figures(compare)?;
            }
        }
        if changed {
            // A refused Mark done ends when its task is gone or no longer as it was.
            self.refused_deliveries.retain(|refusal| {
                let named =
                    |card: &&Card| Some(&card.project.name) == refusal.dialog.project.as_ref();
                self.cards.iter().find(named).is_none_or(|card| {
                    card.db
                        .task(super::task_of(&refusal.dialog))
                        .is_ok_and(|task| task.state == refusal.state)
                })
            });
        }
        if let Some(viewer) = &mut self.viewer {
            changed |= viewer.read()?;
        }
        if changed {
            self.load_screen()?;
        }
        Ok(changed)
    }

    fn load_screen(&mut self) -> Result<()> {
        let filter = self.list().filter.to_lowercase();
        let found = |text: &str| text.to_lowercase().contains(&filter);
        let mut data = Data::default();
        let Some(card) = self.card() else {
            self.data = data;
            return Ok(());
        };
        let db = &card.db;
        // The topic shown now, with its newest message, and whether one arrived in it.
        let (mut open_topic, mut arrived) = (None, false);
        match self.screen {
            Screen::Current => {
                let shown = match self.looked_at {
                    Some((id, _)) => Some(db.task(id)?),
                    None => card.front.clone(),
                };
                if let Some(task) = &shown {
                    data.steps = cli::steps(&card.project, db, task.id)?;
                    data.worked = db.worked(Some(task.id), card.running())?;
                    data.workflow = card.project.workflow(&task.workflow).ok();
                    // The one that worked, or before that the one that will.
                    let used = data.steps.iter().rev().find(|s| s.kind == "developer");
                    data.developer = match used {
                        Some(step) => step.model.clone(),
                        None => card.project.config().ok().map_or(String::new(), |config| {
                            let model = config.models.get(&task.complexity);
                            model.map_or(String::new(), |m| {
                                format!("{} {}", m.model, m.effort.as_deref().unwrap_or(""))
                            })
                        }),
                    };
                    data.talk = db.conn.query_row(
                        "SELECT count(m.id), coalesce(sum(m.author <> 'owner' AND NOT m.seen), 0)
                         FROM messages m JOIN topics t ON t.id = m.topic WHERE t.task = ?1",
                        [task.id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                }
                data.shown = shown;
            }
            Screen::Queue | Screen::Incoming | Screen::History => {
                data.tasks = match self.screen {
                    Screen::Queue => db.queue()?,
                    Screen::Incoming => db.incoming()?,
                    _ => db.history()?,
                };
                data.tasks
                    .retain(|t| found(&format!("#{} {} {}", t.id, t.title, t.goal)));
                if self.screen == Screen::History {
                    data.efforts = db.efforts()?;
                    data.worked = db.worked(None, card.running())?;
                }
            }
            Screen::Discussion => {
                data.topics = db.topics()?;
                if let Some(task) = self.talk_about {
                    data.topics.retain(|t| t.task == Some(task));
                }
                // The selection stays on its topic when others are added or go.
                let kept = self.at_topic;
                let kept = kept.and_then(|id| data.topics.iter().position(|t| t.id == id));
                let selected = kept.unwrap_or(self.list().selected);
                if let Some(topic) = data.topics.get(selected) {
                    data.messages = db.messages("m.topic = ?1", topic.id)?;
                    data.summary = db
                        .summaries("t.id = ?1", topic.id)?
                        .pop()
                        .filter(|s| s.upto > 0 || s.missed.is_some());
                    // A message that arrives in the topic already shown is selected, so it comes
                    // into view. Ids only grow, so a deletion never looks like an arrival.
                    let newest = data.messages.last().map(|m| m.id);
                    arrived = matches!(self.shown_topic,
                        Some((id, before)) if id == topic.id && newest > before);
                    open_topic = Some((topic.id, newest));
                    if engine::replying(&card.project) {
                        let waits = db.query_steps(
                            "WHERE by_reply AND state='waiting' AND task IS ?1",
                            [topic.task],
                        )?;
                        data.reply_waits = waits.into_iter().next().map(|s| s.sentence);
                    } else if data.messages.iter().any(|m| !m.answered) {
                        data.reply_failed = engine::reply_failed(&card.project, &card.db)?;
                    }
                    db.conn.execute(
                        "UPDATE messages SET seen=1 WHERE topic=?1 AND NOT seen",
                        [topic.id],
                    )?;
                }
            }
            Screen::Prompts => {
                data.files = card.project.editables()?;
                data.files.retain(|f| found(&f.name));
                let last = data.files.len().saturating_sub(1);
                if let Some(file) = data.files.get(self.list().selected.min(last)) {
                    data.file_text = card.project.read(&file.name)?;
                    // Places belong to one file: another one is read from its start.
                    let other = &mut self.list_mut().other_detail;
                    if other.0 != file.name {
                        *other = (file.name.clone(), 0);
                    }
                    if file.origin != crate::files::Origin::Default {
                        data.built_in = crate::files::built_in_prompt(&file.name).ok();
                    }
                    if data.built_in.is_none() || self.show_builtin.as_deref() != Some(&file.name) {
                        self.show_builtin = None;
                    }
                } else {
                    self.show_builtin = None;
                }
            }
            Screen::Projects => {}
        }
        if self.shown_topic.map(|t| t.0) != open_topic.map(|t| t.0) {
            self.message_offset = 0;
            self.show_summary = false;
        }
        if data.summary.is_none() {
            self.show_summary = false;
        }
        self.shown_topic = open_topic;
        if arrived {
            self.show_summary = false;
            self.message_offset = 0;
            self.message = usize::MAX;
        }
        let at = match self.at_topic {
            Some(id) => data.topics.iter().position(|t| t.id == id),
            None => None,
        };
        if self.screen == Screen::Discussion {
            let last = data.topics.len().saturating_sub(1);
            let selected = at.unwrap_or(self.list().selected).min(last);
            self.list_mut().selected = selected;
            self.at_topic = data.topics.get(selected).map(|t| t.id);
        }
        let read = data
            .topics
            .get_mut(self.list().selected)
            .map_or(0, |t| std::mem::take(&mut t.unread));
        if let Some(card) = self.open.and_then(|i| self.cards.get_mut(i)) {
            card.unread -= read;
        }
        let before = self.data.messages.get(self.message).map(|m| m.id);
        self.data = data;
        let last = self.rows().saturating_sub(1);
        let list = self.list_mut();
        list.selected = list.selected.min(last);
        // The selected message stays selected when others before it come or go; one that went
        // leaves the selection at its place.
        let moved = before.and_then(|id| self.data.messages.iter().position(|m| m.id == id));
        self.message = moved
            .unwrap_or(self.message)
            .min(self.data.messages.len().saturating_sub(1));
        if before != self.data.messages.get(self.message).map(|m| m.id) {
            self.message_offset = 0;
        }
        Ok(())
    }

    /// Opens the log of the selected step, or the exact prompt it was given.
    pub(super) fn show_step(&mut self, prompt: bool) -> Result<()> {
        let step = self
            .data
            .steps
            .get(self.list().selected)
            .context("Nothing has run yet.")?;
        if step.dir.is_empty() {
            anyhow::bail!("This step has no log, or it was removed because it is old.");
        }
        if prompt && step.prompt.is_none() {
            anyhow::bail!("This step has no prompt: no model was asked.");
        }
        let dir = self
            .card()
            .context("no project")?
            .project
            .artifacts()
            .join(&step.dir);
        let (name, title) = if prompt {
            ("prompt.md", "Prompt")
        } else {
            ("log.txt", "Log")
        };
        let mut viewer = Viewer {
            title: format!("{title} · {} {}", step.step, step.model),
            path: dir.join(name),
            text: String::new(),
            size: 0,
            top: 0,
            follow: !prompt && step.finished.is_none(),
        };
        viewer.read()?;
        self.viewer = Some(viewer);
        Ok(())
    }
}

impl Card {
    /// Reads the card again if anything it shows can have changed. Returns whether it did.
    fn refresh(&mut self) -> Result<bool> {
        let settings = self.project.dir.join("project.yaml");
        // Taken before the card is read: what is written meanwhile is read the next time.
        let mut now = Seen {
            others: self.db.data_version()?,
            own: self.db.conn.total_changes(),
            settings: std::fs::metadata(settings).and_then(|m| m.modified()).ok(),
        };
        if self.seen.as_ref() == Some(&now)
            && self.running() == engine::running(&self.project)
            && self.replying == engine::replying(&self.project)
        {
            return Ok(false);
        }
        self.load()?;
        // Reading can record why the queue stopped, which the card then already says.
        now.own = self.db.conn.total_changes();
        self.seen = Some(now);
        self.figures = None;
        Ok(true)
    }

    /// Reads the statistics unless those at hand still hold. Returns whether it did.
    fn read_figures(&mut self, compare: usize) -> Result<bool> {
        // A new week changes them too. In every time zone it begins at a quarter of an hour.
        let wanted = Some((compare, crate::db::now() / 900));
        if self.figures == wanted {
            return Ok(false);
        }
        let full = self.project.settings.checks.full.as_deref();
        let failed = cli::coverage_failure(&self.project, &self.db)?;
        self.groups = stats::groups(&self.db, stats::GROUPS[compare], full, failed.as_deref())?;
        self.health = crate::health::of(&self.db)?.sentence;
        self.figures = wanted;
        Ok(true)
    }

    fn load(&mut self) -> Result<()> {
        // One look for all that the card says about the runner, and for the keys it offers.
        self.runner = engine::runner(&self.project, &self.db)?;
        let queue = self.db.queue()?;
        self.current = self.db.next()?;
        self.situation = cli::situation(&self.project, &self.db, &self.runner)?;
        self.replying = engine::replying(&self.project);
        self.waits = self.running() && self.db.runner_waits()?.is_some();
        self.limited = self.db.limited(self.replying, self.running())?;
        self.queued = queue.len();
        self.attention = queue
            .iter()
            .filter(|t| matches!(t.state.as_str(), "blocked" | "failed"))
            .count()
            + usize::from(self.stopped());
        self.front = self.current.clone().or_else(|| queue.into_iter().next());
        let count = |query: &str| self.db.conn.query_row(query, [], |r| r.get::<_, i64>(0));
        self.incoming = count("SELECT count(*) FROM tasks WHERE state='incoming'")? as usize;
        self.incoming_is_empty = self.incoming == 0;
        self.history =
            count("SELECT count(*) FROM tasks WHERE state IN ('done','canceled')")? as usize;
        self.unread = count("SELECT count(*) FROM messages WHERE author<>'owner' AND NOT seen")?;
        Ok(())
    }

    pub fn running(&self) -> bool {
        matches!(self.runner, Runner::Working)
    }

    /// The queue stopped without the owner asking for it.
    pub fn stopped(&self) -> bool {
        matches!(self.runner, Runner::Stopped(_))
    }

    /// What a task of this project is really doing.
    pub fn standing<'a>(&self, task: &'a Task) -> &'a str {
        cli::standing(task, &self.runner, self.waits)
    }

    /// How long the active task has been worked on, without the time it stood still.
    pub fn elapsed(&self) -> Option<Worked> {
        let task = self.current.as_ref().filter(|t| t.state == "active")?;
        let mut worked = self.db.worked(Some(task.id), self.running()).ok()?;
        worked.remove(&task.id)
    }
}
