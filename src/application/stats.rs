//! Where time and money go: what delivering a task costs, how that time divides, what the owner
//! spent, how often delivered work came back and what repair rounds paid, across every project
//! of the instance or for one. Every figure is read from recorded attempts, steps, calls and
//! events; a figure the records cannot give is absent and named in [`Stats::missing`], never
//! estimated. The Stats screen and `ktask stats` both render this one value.
use super::{Service, cause, interventions, queries, usage_report};
use crate::storage::Result;
use rusqlite::{Connection, params};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Whose records a report covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    Project(i64),
}

impl Scope {
    fn sql(self) -> Option<i64> {
        match self {
            Self::All => None,
            Self::Project(id) => Some(id),
        }
    }
}

/// A repair round pays off when at least this share of the tasks that reached it were delivered
/// in it; below, further rounds stop paying off.
const PAYOFF_SHARE: f64 = 0.2;
/// Fewer tasks than this reaching a round say nothing about it.
const PAYOFF_MIN_TASKS: i64 = 5;
/// Ranked lists show this many entries.
const TOP: usize = 5;

/// One way to break the delivered tasks down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dimension {
    Project,
    Model,
    Category,
    Version,
    Prompt,
    Week,
}

impl Dimension {
    pub const ALL: [Self; 6] = [
        Self::Project,
        Self::Model,
        Self::Category,
        Self::Version,
        Self::Prompt,
        Self::Week,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Model => "model",
            Self::Category => "category",
            Self::Version => "version",
            Self::Prompt => "prompt",
            Self::Week => "week",
        }
    }
}

/// What the figures of a group add up to.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Measures {
    /// None when no call reported a cost.
    pub cost_microusd: Option<i64>,
    pub work_ms: i64,
    pub checks_ms: i64,
    pub review_ms: i64,
    pub waits_ms: i64,
    pub idle_ms: i64,
    pub interventions: i64,
    pub owner_wait_ms: i64,
    pub escaped: i64,
    pub remediated: i64,
    pub repair_rounds: i64,
}

/// [`Measures`] per delivered task.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PerTask {
    pub cost_microusd: Option<i64>,
    pub work_ms: i64,
    pub checks_ms: i64,
    pub review_ms: i64,
    pub waits_ms: i64,
    pub idle_ms: i64,
    pub interventions: f64,
    pub owner_wait_ms: i64,
    pub escaped_share: f64,
    pub remediation_rate: f64,
    pub repair_rounds: f64,
}

/// The delivered tasks sharing one value of a dimension.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Group {
    pub key: String,
    pub tasks: i64,
    pub total: Measures,
    pub per_task: PerTask,
    /// Model calls of the group; cost is absent when none reported one.
    pub calls: i64,
    pub unreported_cost_calls: i64,
    /// Steps without an end time, left out of the time figures.
    pub unfinished_steps: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Breakdown {
    pub dimension: &'static str,
    pub groups: Vec<Group>,
}

/// A place time went, over every attempt of the scope, delivered or not.
#[derive(Clone, Debug, Serialize)]
pub struct Sink {
    pub name: String,
    pub ms: i64,
    pub cost_microusd: Option<i64>,
}

/// Time and cost lost to one cause, as one kind of record counts them (the kinds overlap, so
/// they are never added together).
#[derive(Clone, Debug, Serialize)]
pub struct CauseLoss {
    pub cause: String,
    pub source: String,
    pub records: i64,
    pub lost_ms: i64,
    pub cost_microusd: Option<i64>,
}

/// Delivered tasks that came back.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Escaped {
    pub tasks: i64,
    pub reverted: i64,
}

/// What reaching one repair round came to.
#[derive(Clone, Debug, Serialize)]
pub struct Round {
    pub round: i64,
    /// Tasks whose repairs reached this round.
    pub reached: i64,
    /// Delivered tasks whose last round was this one.
    pub delivered: i64,
    /// `delivered` of `reached`; absent when no task reached the round.
    pub delivered_share: Option<f64>,
}

/// Time and cost after the first passing project check of delivered tasks.
#[derive(Clone, Debug, Default, Serialize)]
pub struct AfterFirstPass {
    pub tasks: i64,
    /// Delivered tasks with no passing check of their own, left out.
    pub without_passing_check: i64,
    pub ms: i64,
    pub cost_microusd: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Payoff {
    /// Tasks with an attempt.
    pub tasks: i64,
    pub reached_round_3: i64,
    pub reached_round_5: i64,
    pub rounds: Vec<Round>,
    /// The first round (from 2) where fewer than [`PAYOFF_SHARE`] of the tasks that reached it
    /// were delivered in it.
    pub stops_paying_off_at: Option<i64>,
    pub verdict: String,
    pub after_first_pass: AfterFirstPass,
    /// The final judge's direction calls by kind.
    pub decisions: BTreeMap<String, i64>,
}

/// Counts and totals of the whole scope.
#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub projects: i64,
    pub tasks: i64,
    pub delivered: i64,
    pub attempts: i64,
    pub failed_attempts: i64,
    pub active_ms: i64,
    pub waiting_ms: i64,
    pub usage: usage_report::UsageTotals,
}

#[derive(Clone, Debug, Serialize)]
pub struct Stats {
    pub scope: String,
    pub summary: Summary,
    pub total: Group,
    pub breakdowns: Vec<Breakdown>,
    pub time_sinks: Vec<Sink>,
    pub failure_causes: Vec<CauseLoss>,
    pub escaped: Escaped,
    pub payoff: Payoff,
    /// How each breached resource limit was decided; one project's only.
    pub limits: Vec<super::resource_breach::LimitStats>,
    /// The factory reports of the instance, shown on the Totals page; read by the service.
    #[serde(skip)]
    pub factory: Option<super::factory::Overview>,
    /// What a simulated run shows instead of records; empty for stored data.
    pub simulated: Vec<String>,
    /// What the records cannot give, and how the figures treat it.
    pub missing: Vec<String>,
}

struct Item {
    role: String,
    model: Option<String>,
    version: Option<String>,
    prompt: Option<String>,
    check: Option<String>,
    /// A step, as opposed to a call that belongs to no step.
    step: bool,
    baseline: bool,
    passed: bool,
    ms: Option<i64>,
    calls: i64,
    unreported: i64,
    cost: Option<i64>,
}

#[derive(Default)]
struct Facts {
    project: String,
    category: Option<String>,
    delivered: bool,
    delivered_at_ms: i64,
    rounds: i64,
    remediated: bool,
    interventions: i64,
    owner_wait_ms: i64,
    wall_ms: i64,
    waits_ms: i64,
    escaped: bool,
    items: Vec<Item>,
}

impl Facts {
    fn step_ms(&self) -> i64 {
        self.items.iter().filter_map(|item| item.ms).sum()
    }

    fn idle_ms(&self) -> i64 {
        (self.wall_ms - self.waits_ms - self.step_ms()).max(0)
    }
}

#[derive(Default)]
struct Accumulator {
    tasks: BTreeSet<i64>,
    total: Measures,
    calls: i64,
    unreported: i64,
    unfinished: i64,
}

impl Accumulator {
    fn add_task(&mut self, id: i64, facts: &Facts) {
        if !self.tasks.insert(id) {
            return;
        }
        let total = &mut self.total;
        total.waits_ms += facts.waits_ms;
        total.idle_ms += facts.idle_ms();
        total.interventions += facts.interventions;
        total.owner_wait_ms += facts.owner_wait_ms;
        total.escaped += i64::from(facts.escaped);
        total.remediated += i64::from(facts.remediated);
        total.repair_rounds += facts.rounds;
    }

    fn add_item(&mut self, item: &Item) {
        let total = &mut self.total;
        match (item.ms, item.role.as_str()) {
            (Some(ms), "execution" | "remediation") => total.work_ms += ms,
            (Some(ms), "check") => total.checks_ms += ms,
            (Some(ms), "review" | "validation") => total.review_ms += ms,
            _ => {}
        }
        if item.step && item.ms.is_none() {
            self.unfinished += 1;
        }
        self.calls += item.calls;
        self.unreported += item.unreported;
        if let Some(cost) = item.cost {
            total.cost_microusd = Some(total.cost_microusd.unwrap_or(0).saturating_add(cost));
        }
    }

    fn finish(self, key: String) -> Group {
        let tasks = self.tasks.len() as i64;
        let each = |ms: i64| ms / tasks.max(1);
        let share = |n: i64| n as f64 / tasks.max(1) as f64;
        let total = self.total;
        Group {
            key,
            tasks,
            per_task: PerTask {
                cost_microusd: total.cost_microusd.map(each),
                work_ms: each(total.work_ms),
                checks_ms: each(total.checks_ms),
                review_ms: each(total.review_ms),
                waits_ms: each(total.waits_ms),
                idle_ms: each(total.idle_ms),
                interventions: share(total.interventions),
                owner_wait_ms: each(total.owner_wait_ms),
                escaped_share: share(total.escaped),
                remediation_rate: share(total.remediated),
                repair_rounds: share(total.repair_rounds),
            },
            total,
            calls: self.calls,
            unreported_cost_calls: self.unreported,
            unfinished_steps: self.unfinished,
        }
    }
}

fn model_key(item: &Item) -> String {
    match &item.model {
        Some(model) => format!("{} · {model}", item.role),
        None => item.role.clone(),
    }
}

fn week(ms: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).map_or_else(
        |_| "unknown".into(),
        |at| {
            let (year, week, _) = at.date().to_iso_week_date();
            format!("{year}-W{week:02}")
        },
    )
}

fn key_of(dimension: Dimension, facts: &Facts, item: Option<&Item>) -> String {
    let unrecorded = || "unrecorded".to_owned();
    match dimension {
        Dimension::Project => facts.project.clone(),
        Dimension::Category => facts
            .category
            .clone()
            .unwrap_or_else(|| "(no category)".into()),
        Dimension::Week => week(facts.delivered_at_ms),
        Dimension::Model => item.map_or_else(unrecorded, model_key),
        Dimension::Version => item
            .and_then(|item| item.version.clone())
            .unwrap_or_else(unrecorded),
        Dimension::Prompt => item
            .and_then(|item| item.prompt.as_deref())
            .map_or_else(|| "none".into(), |hash| hash.chars().take(12).collect()),
    }
}

/// The groups of one dimension: a delivered task joins every group it touched, once, and a
/// group counts the steps and calls of its own value only.
fn breakdown(dimension: Dimension, delivered: &BTreeMap<i64, &Facts>) -> Breakdown {
    let mut groups: BTreeMap<String, Accumulator> = BTreeMap::new();
    let task_level = matches!(
        dimension,
        Dimension::Project | Dimension::Category | Dimension::Week
    );
    for (&id, &facts) in delivered {
        if task_level {
            let group = groups.entry(key_of(dimension, facts, None)).or_default();
            group.add_task(id, facts);
            facts.items.iter().for_each(|item| group.add_item(item));
        } else if facts.items.is_empty() {
            groups
                .entry(key_of(dimension, facts, None))
                .or_default()
                .add_task(id, facts);
        } else {
            for item in &facts.items {
                let group = groups
                    .entry(key_of(dimension, facts, Some(item)))
                    .or_default();
                group.add_task(id, facts);
                group.add_item(item);
            }
        }
    }
    let mut groups: Vec<_> = groups
        .into_iter()
        .map(|(key, accumulator)| accumulator.finish(key))
        .collect();
    if dimension == Dimension::Week {
        groups.reverse();
    } else {
        groups.sort_by(|a, b| b.tasks.cmp(&a.tasks).then_with(|| a.key.cmp(&b.key)));
    }
    Breakdown {
        dimension: dimension.name(),
        groups,
    }
}

fn scoped_ids(text: &str) -> BTreeSet<i64> {
    text.split('#')
        .skip(1)
        .filter_map(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .collect()
}

impl Stats {
    /// A simulated run records no attempts, steps or usage: nothing is measured, and the
    /// simulation's own totals are shown as such.
    pub fn simulated(lines: Vec<String>) -> Self {
        let facts = BTreeMap::new();
        let delivered = BTreeMap::new();
        let mut stats = Self {
            scope: "simulated".into(),
            summary: Summary {
                projects: 1,
                tasks: 0,
                delivered: 0,
                attempts: 0,
                failed_attempts: 0,
                active_ms: 0,
                waiting_ms: 0,
                usage: usage_report::UsageTotals::default(),
            },
            total: Accumulator::default().finish("all delivered tasks".into()),
            breakdowns: Dimension::ALL
                .into_iter()
                .map(|dimension| breakdown(dimension, &delivered))
                .collect(),
            time_sinks: Vec::new(),
            failure_causes: Vec::new(),
            escaped: Escaped::default(),
            payoff: payoff(&facts, BTreeMap::new()),
            limits: Vec::new(),
            factory: None,
            simulated: lines,
            missing: Vec::new(),
        };
        stats.missing = missing(&stats);
        stats
    }
}

impl Service {
    /// Every figure of `scope`, read from the records.
    pub fn stats(&self, scope: Scope) -> Result<Stats> {
        let mut stats = read(self.db.connection(), scope)?;
        stats.factory = Some(super::factory::overview(self.db.connection())?);
        match scope {
            // Breach decisions are kept per project.
            Scope::Project(_) => stats.limits = self.resource_limit_stats()?,
            Scope::All => stats
                .missing
                .push("Resource limit decisions are reported per project".into()),
        }
        Ok(stats)
    }
}

pub(crate) fn read(db: &Connection, scope: Scope) -> Result<Stats> {
    let key = scope.sql();
    let (facts, projects, escaped) = load_facts(db, key)?;
    let delivered: BTreeMap<i64, &Facts> = facts
        .iter()
        .filter(|(_, facts)| facts.delivered)
        .map(|(id, facts)| (*id, facts))
        .collect();
    let mut all = Accumulator::default();
    for (&id, &facts) in &delivered {
        all.add_task(id, facts);
        facts.items.iter().for_each(|item| all.add_item(item));
    }
    let total = all.finish("all delivered tasks".into());
    let breakdowns = Dimension::ALL
        .into_iter()
        .map(|dimension| breakdown(dimension, &delivered))
        .collect();
    let summary = summary(db, key, &facts, projects, delivered.len() as i64)?;
    let payoff = payoff(&facts, direction_calls(db, key)?);
    let mut stats = Stats {
        scope: match scope {
            Scope::All => "all projects".into(),
            Scope::Project(id) => project_name(db, id)?,
        },
        summary,
        time_sinks: sinks(&facts),
        failure_causes: causes(db, key)?,
        escaped,
        payoff,
        limits: Vec::new(),
        factory: None,
        simulated: Vec::new(),
        missing: Vec::new(),
        breakdowns,
        total,
    };
    stats.missing = missing(&stats);
    Ok(stats)
}

/// Every task with an attempt, with what the records say of it.
fn load_facts(db: &Connection, scope: Option<i64>) -> Result<(BTreeMap<i64, Facts>, i64, Escaped)> {
    let (mut facts, projects) = load_tasks(db, scope)?;
    load_attempts(db, scope, &mut facts)?;
    load_items(db, scope, &mut facts)?;
    let escaped = mark_escaped(db, scope, &mut facts)?;
    Ok((facts, projects, escaped))
}

/// The delivered tasks whose delivery falls after `after_ms` and up to `until_ms`.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub after_ms: i64,
    pub until_ms: i64,
}

impl Window {
    pub const EVER: Self = Self {
        after_ms: -1,
        until_ms: i64::MAX,
    };
}

/// What the tasks of `scope` delivered inside `window` add up to, per task.
pub(crate) fn measure(db: &Connection, scope: Scope, window: Window) -> Result<Group> {
    let (facts, _, _) = load_facts(db, scope.sql())?;
    let mut all = Accumulator::default();
    for (&id, task) in &facts {
        if task.delivered
            && task.delivered_at_ms > window.after_ms
            && task.delivered_at_ms <= window.until_ms
        {
            all.add_task(id, task);
            task.items.iter().for_each(|item| all.add_item(item));
        }
    }
    Ok(all.finish("measured".into()))
}

fn project_name(db: &Connection, id: i64) -> Result<String> {
    Ok(db.query_row("SELECT name FROM projects WHERE id=?1", [id], |r| r.get(0))?)
}

/// The tasks with an attempt, and how many projects the scope spans.
fn load_tasks(db: &Connection, scope: Option<i64>) -> Result<(BTreeMap<i64, Facts>, i64)> {
    let columns = interventions::effort_columns("task_id=t.id");
    let mut statement = db.prepare(&format!(
        "SELECT t.id, p.name,
            (SELECT max(a.finished_at_ms) FROM attempts a WHERE a.task_id=t.id AND a.state='succeeded'),
            t.lifecycle NOT IN ('superseded','cancelled','deleted'),
            (SELECT cs.name FROM attempts a
                JOIN revision_categories rc ON rc.task_id=a.task_id AND rc.revision=a.revision
                JOIN category_snapshots cs ON cs.id=rc.snapshot_id
                WHERE a.task_id=t.id AND a.state='succeeded' ORDER BY a.number DESC LIMIT 1),
            (SELECT coalesce(max(g.repair_round),0) FROM attempt_progress g
                JOIN attempts a ON a.id=g.attempt_id WHERE a.task_id=t.id),
            EXISTS(SELECT 1 FROM attempt_steps s JOIN ai_sessions ai ON ai.id=s.session_id
                WHERE s.task_id=t.id AND s.role='remediation' AND ai.provider_scope LIKE '%#remediator'),
            {columns}
         FROM tasks t JOIN projects p ON p.id=t.project_id
         WHERE (?1 IS NULL OR t.project_id=?1)
           AND EXISTS(SELECT 1 FROM attempts a WHERE a.task_id=t.id)"
    ))?;
    let mut facts = BTreeMap::new();
    let rows = statement.query_map(params![scope], |row| {
        let delivered_at: Option<i64> = row.get(2)?;
        let live: bool = row.get(3)?;
        Ok((
            row.get::<_, i64>(0)?,
            Facts {
                project: row.get(1)?,
                delivered: delivered_at.is_some() && live,
                delivered_at_ms: delivered_at.unwrap_or(0),
                category: row.get(4)?,
                rounds: row.get(5)?,
                remediated: row.get(6)?,
                interventions: row.get(7)?,
                owner_wait_ms: row.get(8)?,
                ..Facts::default()
            },
        ))
    })?;
    for row in rows {
        let (id, task) = row?;
        facts.insert(id, task);
    }
    let projects = db.query_row(
        "SELECT count(*) FROM projects WHERE ?1 IS NULL OR id=?1",
        params![scope],
        |r| r.get(0),
    )?;
    Ok((facts, projects))
}

fn load_attempts(
    db: &Connection,
    scope: Option<i64>,
    facts: &mut BTreeMap<i64, Facts>,
) -> Result<()> {
    let mut statement = db.prepare(
        "SELECT a.id, a.task_id, a.started_at_ms, a.finished_at_ms FROM attempts a
         WHERE ?1 IS NULL OR a.project_id=?1",
    )?;
    let rows: Vec<(i64, i64, i64, Option<i64>)> = statement
        .query_map(params![scope], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (id, task, started, finished) in rows {
        if let Some(task) = facts.get_mut(&task) {
            // A running attempt has no end: the time so far is not a recorded duration.
            task.wall_ms += finished.map_or(0, |end| end - started);
            task.waits_ms += queries::waiting_time(db, id)?;
        }
    }
    Ok(())
}

fn load_items(db: &Connection, scope: Option<i64>, facts: &mut BTreeMap<i64, Facts>) -> Result<()> {
    let mut steps = db.prepare(
        "SELECT s.task_id, s.role, s.provider || '/' || s.model, s.ktask_version, s.prompt_hash,
            s.check_name, s.workflow_phase IS 'baseline', s.state='succeeded',
            CASE WHEN s.finished_at_ms IS NULL THEN NULL ELSE s.finished_at_ms-s.started_at_ms END,
            coalesce(m.calls,0), coalesce(m.unreported,0), m.cost
         FROM attempt_steps s
         LEFT JOIN (SELECT step_id, count(*) AS calls, sum(cost_microusd IS NULL) AS unreported,
                           sum(cost_microusd) AS cost
                    FROM model_calls WHERE step_id IS NOT NULL GROUP BY step_id) m ON m.step_id=s.id
         WHERE ?1 IS NULL OR s.project_id=?1 ORDER BY s.id",
    )?;
    let rows = steps.query_map(params![scope], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            Item {
                role: r.get(1)?,
                model: r.get(2)?,
                version: r.get(3)?,
                prompt: r.get(4)?,
                check: r.get(5)?,
                step: true,
                baseline: r.get(6)?,
                passed: r.get(7)?,
                ms: r.get(8)?,
                calls: r.get(9)?,
                unreported: r.get(10)?,
                cost: r.get(11)?,
            },
        ))
    })?;
    for row in rows {
        let (task, item) = row?;
        if let Some(task) = facts.get_mut(&task) {
            task.items.push(item);
        }
    }
    let mut calls = db.prepare(
        "SELECT task_id, role, provider || '/' || model, cost_microusd FROM model_calls
         WHERE step_id IS NULL AND task_id IS NOT NULL AND (?1 IS NULL OR project_id=?1)",
    )?;
    let rows = calls.query_map(params![scope], |r| {
        let cost: Option<i64> = r.get(3)?;
        Ok((
            r.get::<_, i64>(0)?,
            Item {
                role: r.get(1)?,
                model: r.get(2)?,
                version: None,
                prompt: None,
                check: None,
                step: false,
                baseline: false,
                passed: false,
                ms: None,
                calls: 1,
                unreported: i64::from(cost.is_none()),
                cost,
            },
        ))
    })?;
    for row in rows {
        let (task, item) = row?;
        if let Some(task) = facts.get_mut(&task) {
            task.items.push(item);
        }
    }
    Ok(())
}

/// Marks delivered tasks named by a task titled "Revert … #N" that was filed after their
/// delivery. ktask reads no git history, so a revert made outside the queue is not recognised.
/// Reopens and findings are not read: nothing records a reopen any more, and a finding is filed
/// while the task it names is still running.
fn mark_escaped(
    db: &Connection,
    scope: Option<i64>,
    facts: &mut BTreeMap<i64, Facts>,
) -> Result<Escaped> {
    let mut statement = db.prepare(
        "SELECT t.id, t.created_at_ms,
            coalesce((SELECT title FROM task_revisions r WHERE r.task_id=t.id ORDER BY revision DESC LIMIT 1),'')
         FROM tasks t WHERE (?1 IS NULL OR t.project_id=?1)",
    )?;
    let rows: Vec<(i64, i64, String)> = statement
        .query_map(params![scope], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut reverted = BTreeSet::new();
    for (id, created, title) in rows {
        if !title.to_ascii_lowercase().starts_with("revert") {
            continue;
        }
        for named in scoped_ids(&title) {
            let after = facts
                .get(&named)
                .is_some_and(|task| task.delivered && created > task.delivered_at_ms);
            if after && named != id {
                reverted.insert(named);
            }
        }
    }
    for (id, task) in facts.iter_mut() {
        task.escaped = task.delivered && reverted.contains(id);
    }
    Ok(Escaped {
        tasks: reverted.len() as i64,
        reverted: reverted.len() as i64,
    })
}

fn sinks(facts: &BTreeMap<i64, Facts>) -> Vec<Sink> {
    let mut sinks: BTreeMap<String, Sink> = BTreeMap::new();
    let mut add = |name: String, ms: i64, cost: Option<i64>| {
        let sink = sinks.entry(name.clone()).or_insert(Sink {
            name,
            ms: 0,
            cost_microusd: None,
        });
        sink.ms += ms;
        if let Some(cost) = cost {
            sink.cost_microusd = Some(sink.cost_microusd.unwrap_or(0) + cost);
        }
    };
    for task in facts.values() {
        for item in task.items.iter().filter(|item| item.step) {
            let name = match &item.check {
                Some(check) => format!("check {check}"),
                None => format!("{} turns", item.role),
            };
            add(name, item.ms.unwrap_or(0), item.cost);
        }
        add("waits inside attempts".into(), task.waits_ms, None);
        add("idle between steps".into(), task.idle_ms(), None);
        add("owner wait".into(), task.owner_wait_ms, None);
    }
    let mut ranked: Vec<_> = sinks.into_values().filter(|sink| sink.ms > 0).collect();
    ranked.sort_by(|a, b| {
        b.ms.cmp(&a.ms)
            .then_with(|| b.cost_microusd.cmp(&a.cost_microusd))
            .then_with(|| a.name.cmp(&b.name))
    });
    ranked.truncate(TOP);
    ranked
}

fn causes(db: &Connection, scope: Option<i64>) -> Result<Vec<CauseLoss>> {
    let mut by_cause: BTreeMap<(String, String), CauseLoss> = BTreeMap::new();
    for row in cause::tagged_in(db, scope)? {
        let loss = by_cause
            .entry((row.cause.clone(), row.source.clone()))
            .or_insert(CauseLoss {
                cause: row.cause,
                source: row.source,
                records: 0,
                lost_ms: 0,
                cost_microusd: None,
            });
        loss.records += 1;
        loss.lost_ms += row.lost_ms;
        if let Some(cost) = row.cost_microusd {
            loss.cost_microusd = Some(loss.cost_microusd.unwrap_or(0) + cost);
        }
    }
    let mut ranked: Vec<_> = by_cause.into_values().collect();
    ranked.sort_by(|a, b| {
        b.lost_ms
            .cmp(&a.lost_ms)
            .then_with(|| b.cost_microusd.cmp(&a.cost_microusd))
            .then_with(|| (&a.cause, &a.source).cmp(&(&b.cause, &b.source)))
    });
    ranked.truncate(TOP);
    Ok(ranked)
}

fn summary(
    db: &Connection,
    scope: Option<i64>,
    facts: &BTreeMap<i64, Facts>,
    projects: i64,
    delivered: i64,
) -> Result<Summary> {
    let (attempts, failed, active_ms) = db.query_row(
        "SELECT count(*), coalesce(sum(state IN ('failed','interrupted')),0), coalesce(sum(active_ms),0)
         FROM attempts WHERE ?1 IS NULL OR project_id=?1",
        params![scope],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let tasks = db.query_row(
        "SELECT count(*) FROM tasks WHERE (?1 IS NULL OR project_id=?1) AND lifecycle<>'deleted'",
        params![scope],
        |r| r.get(0),
    )?;
    Ok(Summary {
        projects,
        tasks,
        delivered,
        attempts,
        failed_attempts: failed,
        active_ms,
        waiting_ms: facts.values().map(|task| task.waits_ms).sum(),
        usage: usage_report::project(db, scope)?,
    })
}

fn payoff(facts: &BTreeMap<i64, Facts>, decisions: BTreeMap<String, i64>) -> Payoff {
    let reached = |round: i64| facts.values().filter(|task| task.rounds >= round).count() as i64;
    let rounds: Vec<Round> = (1..=10)
        .map(|round| {
            let delivered = facts
                .values()
                .filter(|task| task.delivered && task.rounds == round)
                .count() as i64;
            let reached = reached(round);
            Round {
                round,
                reached,
                delivered,
                delivered_share: (reached > 0).then(|| delivered as f64 / reached as f64),
            }
        })
        .collect();
    let stops_paying_off_at = rounds
        .iter()
        .skip(1)
        .find(|round| {
            round.reached >= PAYOFF_MIN_TASKS
                && round
                    .delivered_share
                    .is_some_and(|share| share < PAYOFF_SHARE)
        })
        .map(|round| round.round);
    let verdict = match stops_paying_off_at {
        Some(at) => {
            let round = &rounds[(at - 1) as usize];
            format!(
                "Round {at} stops paying off: {} of the {} tasks that reached it were delivered in it",
                round.delivered, round.reached
            )
        }
        None if rounds[1].reached < PAYOFF_MIN_TASKS => format!(
            "Not enough data: {} task(s) reached round 2; {PAYOFF_MIN_TASKS} are needed",
            rounds[1].reached
        ),
        None => {
            "Every round reached by enough tasks still delivered at least a fifth of them".into()
        }
    };
    Payoff {
        tasks: facts.len() as i64,
        reached_round_3: reached(3),
        reached_round_5: reached(5),
        rounds,
        stops_paying_off_at,
        verdict,
        after_first_pass: after_first_pass(facts),
        decisions,
    }
}

/// The final judge's direction calls by kind.
fn direction_calls(db: &Connection, scope: Option<i64>) -> Result<BTreeMap<String, i64>> {
    let mut decisions = BTreeMap::new();
    let mut statement = db.prepare(
        "SELECT d.call, count(*) FROM direction_calls d JOIN tasks t ON t.id=d.task_id
         WHERE ?1 IS NULL OR t.project_id=?1 GROUP BY d.call",
    )?;
    for row in statement.query_map(params![scope], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))? {
        let (call, count) = row?;
        decisions.insert(call, count);
    }
    Ok(decisions)
}

/// Steps after a delivered task's first passing project check (not the baseline check).
fn after_first_pass(facts: &BTreeMap<i64, Facts>) -> AfterFirstPass {
    let mut after = AfterFirstPass::default();
    for task in facts.values().filter(|task| task.delivered) {
        let Some(first) = task
            .items
            .iter()
            .position(|item| item.step && item.role == "check" && item.passed && !item.baseline)
        else {
            after.without_passing_check += 1;
            continue;
        };
        after.tasks += 1;
        for item in task.items[first + 1..].iter().filter(|item| item.step) {
            after.ms += item.ms.unwrap_or(0);
            if let Some(cost) = item.cost {
                after.cost_microusd = Some(after.cost_microusd.unwrap_or(0) + cost);
            }
        }
    }
    after
}

fn missing(stats: &Stats) -> Vec<String> {
    let mut missing = Vec::new();
    let total = &stats.total;
    if total.tasks == 0 {
        missing.push("No task has been delivered yet: every per-task figure is empty".into());
    }
    if total.unfinished_steps > 0 {
        missing.push(format!(
            "{} step(s) have no end time and add nothing to the time figures",
            total.unfinished_steps
        ));
    }
    if total.unreported_cost_calls > 0 {
        missing.push(format!(
            "{} model call(s) reported no cost and add nothing to the cost figures",
            total.unreported_cost_calls
        ));
    }
    missing.extend(
        [
            "Reverts are recognised only from tasks titled 'Revert … #N'; ktask reads no git history",
            "Reopens are not recorded, and a finding names its own task, not a delivered one",
            "Lines added and removed during repair rounds are not recorded",
            "Repeated findings are not recorded",
        ]
        .map(String::from),
    );
    missing
}

// ---------------------------------------------------------------------------------------------
// Text: the one rendering the screen and the CLI share.

/// The pages of the Stats screen, in selector order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Totals,
    By(Dimension),
    Sinks,
    Causes,
    Rounds,
}

impl Page {
    pub const ALL: [Self; 10] = [
        Self::Totals,
        Self::By(Dimension::Project),
        Self::By(Dimension::Model),
        Self::By(Dimension::Category),
        Self::By(Dimension::Version),
        Self::By(Dimension::Prompt),
        Self::By(Dimension::Week),
        Self::Sinks,
        Self::Causes,
        Self::Rounds,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Totals => "Totals",
            Self::By(Dimension::Project) => "Project",
            Self::By(Dimension::Model) => "Model",
            Self::By(Dimension::Category) => "Category",
            Self::By(Dimension::Version) => "Version",
            Self::By(Dimension::Prompt) => "Prompt",
            Self::By(Dimension::Week) => "Week",
            Self::Sinks => "Sinks",
            Self::Causes => "Causes",
            Self::Rounds => "Rounds",
        }
    }
}

/// One selectable row of a page: a line for the list and the lines that explain it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    pub summary: String,
    pub detail: Vec<String>,
}

fn time(ms: i64) -> String {
    super::limits::elapsed(ms)
}

fn money(cost: Option<i64>) -> String {
    cost.map_or_else(|| "not reported".into(), usage_report::dollars)
}

fn percent(share: f64) -> String {
    format!("{:.0}%", share * 100.0)
}

fn rate(share: Option<f64>) -> String {
    share.map_or_else(|| "none".into(), percent)
}

impl Group {
    fn entry(&self, title: &str) -> Entry {
        let empty = self.tasks == 0;
        let cost = money_or_dash(self.per_task.cost_microusd);
        let total = &self.per_task;
        let cost_line = match (self.total.cost_microusd, self.calls) {
            (_, 0) => "Cost: no model call recorded".to_owned(),
            (None, _) => format!(
                "Cost: not reported ({} call(s))",
                self.unreported_cost_calls
            ),
            (Some(sum), _) => format!(
                "Cost: {} · {}/task",
                money(Some(sum)),
                money(total.cost_microusd)
            ),
        };
        let mut detail = vec![format!("Delivered: {} task(s)", self.tasks), cost_line];
        if self.unreported_cost_calls > 0 && self.total.cost_microusd.is_some() {
            detail.push(format!(
                "  {} call(s) unreported",
                self.unreported_cost_calls
            ));
        }
        detail.extend([
            format!("Per task: work {}", time(total.work_ms)),
            format!(
                "  checks {} · review {}",
                time(total.checks_ms),
                time(total.review_ms)
            ),
            format!(
                "  waits {} · idle {}",
                time(total.waits_ms),
                time(total.idle_ms)
            ),
            format!(
                "Owner: {:.1} action(s) · {} wait",
                total.interventions,
                time(total.owner_wait_ms)
            ),
            format!(
                "Escaped: {} of {} ({})",
                self.total.escaped,
                self.tasks,
                percent(total.escaped_share)
            ),
            format!(
                "Remediated: {} of {} ({})",
                self.total.remediated,
                self.tasks,
                percent(total.remediation_rate)
            ),
            format!("Repair rounds: {:.1} per task", total.repair_rounds),
        ]);
        if self.unfinished_steps > 0 {
            detail.push(format!(
                "{} step(s) without an end left out",
                self.unfinished_steps
            ));
        }
        Entry {
            title: title.to_owned(),
            summary: if empty {
                "no delivered task".into()
            } else {
                format!("{}× {cost}", self.tasks)
            },
            detail,
        }
    }
}

impl Stats {
    pub fn page(&self, page: Page) -> Vec<Entry> {
        match page {
            Page::Totals => self.totals(),
            Page::By(dimension) => {
                let groups = self
                    .breakdowns
                    .iter()
                    .find(|b| b.dimension == dimension.name())
                    .map_or(&[][..], |b| &b.groups);
                std::iter::once(self.total.entry("All"))
                    .chain(groups.iter().map(|group| group.entry(&group.key)))
                    .collect()
            }
            Page::Sinks => self
                .time_sinks
                .iter()
                .enumerate()
                .map(|(n, sink)| Entry {
                    title: sink.name.clone(),
                    summary: time(sink.ms),
                    detail: vec![
                        format!("Rank: {} of {}", n + 1, self.time_sinks.len()),
                        format!("Time: {}", time(sink.ms)),
                        format!("Cost: {}", money(sink.cost_microusd)),
                        "Over every attempt, delivered or not".into(),
                    ],
                })
                .collect(),
            Page::Causes => self
                .failure_causes
                .iter()
                .enumerate()
                .map(|(n, loss)| Entry {
                    title: format!("{} · {}", loss.cause, loss.source),
                    summary: time(loss.lost_ms),
                    detail: vec![
                        format!("Rank: {} of {}", n + 1, self.failure_causes.len()),
                        format!("Cause: {}", loss.cause),
                        format!("Seen in: {} record(s) of {}", loss.records, loss.source),
                        format!("Time lost: {}", time(loss.lost_ms)),
                        format!("Cost lost: {}", money(loss.cost_microusd)),
                    ],
                })
                .collect(),
            Page::Rounds => self.rounds(),
        }
    }

    fn totals(&self) -> Vec<Entry> {
        let summary = &self.summary;
        let entry = |title: &str, summary: String, detail: Vec<String>| Entry {
            title: title.into(),
            summary,
            detail,
        };
        let mut entries = vec![
            entry(
                "Usage",
                format!("{} calls", summary.usage.calls),
                usage_lines(&summary.usage, summary.projects),
            ),
            entry(
                "Attempts",
                format!("{} ({} failed)", summary.attempts, summary.failed_attempts),
                vec![
                    format!("Attempts: {}", summary.attempts),
                    format!("Failed or interrupted: {}", summary.failed_attempts),
                    format!("Active time: {}", time(summary.active_ms)),
                    format!("Waiting time: {}", time(summary.waiting_ms)),
                ],
            ),
            entry(
                "Scope",
                self.scope.clone(),
                vec![
                    format!("Scope: {}", self.scope),
                    format!("Projects: {}", summary.projects),
                    format!("Tasks: {}", summary.tasks),
                    format!("Delivered: {}", summary.delivered),
                ],
            ),
        ];
        if !self.simulated.is_empty() {
            entries.insert(
                0,
                entry(
                    "Simulated totals",
                    "no recorded attempts".into(),
                    self.simulated.clone(),
                ),
            );
        }
        let escaped = &self.escaped;
        entries.push(entry(
            "Escaped defects",
            format!("{} delivered task(s)", escaped.tasks),
            vec![format!("Reverted: {}", escaped.reverted)],
        ));
        let breached: Vec<_> = self
            .limits
            .iter()
            .filter(|limit| limit.repaired + limit.extended + limit.escalated > 0)
            .collect();
        if !breached.is_empty() {
            entries.push(entry(
                "Resource limit breaches",
                format!("{} limit(s)", breached.len()),
                breached.iter().map(|limit| limit.label()).collect(),
            ));
        }
        if !self.missing.is_empty() {
            entries.push(entry(
                "Missing data",
                format!("{} note(s)", self.missing.len()),
                self.missing.clone(),
            ));
        }
        if let Some(factory) = &self.factory {
            entries.extend(factory.entries());
        }
        entries
    }

    fn rounds(&self) -> Vec<Entry> {
        let payoff = &self.payoff;
        let share = |n: i64| {
            if payoff.tasks == 0 {
                "none".into()
            } else {
                percent(n as f64 / payoff.tasks as f64)
            }
        };
        let after = &payoff.after_first_pass;
        let mut entries = vec![
            Entry {
                title: "Payoff".into(),
                summary: payoff
                    .stops_paying_off_at
                    .map_or_else(|| "no stop yet".into(), |at| format!("stops at {at}")),
                detail: vec![payoff.verdict.clone()],
            },
            Entry {
                title: "Reach".into(),
                summary: format!(
                    "round 3 {} · round 5 {}",
                    share(payoff.reached_round_3),
                    share(payoff.reached_round_5)
                ),
                detail: vec![
                    format!("Tasks with an attempt: {}", payoff.tasks),
                    format!("Reached round 3: {}", payoff.reached_round_3),
                    format!("Reached round 5: {}", payoff.reached_round_5),
                ],
            },
            Entry {
                title: "After first pass".into(),
                summary: format!(
                    "{} · {}",
                    time(after.ms),
                    money_or_dash(after.cost_microusd)
                ),
                detail: vec![
                    format!("Delivered tasks counted: {}", after.tasks),
                    format!("Time after the first passing check: {}", time(after.ms)),
                    format!("Cost after it: {}", money(after.cost_microusd)),
                    format!(
                        "No passing check of their own: {}",
                        after.without_passing_check
                    ),
                ],
            },
            Entry {
                title: "Decisions".into(),
                summary: decisions(&payoff.decisions),
                detail: vec![format!("Final judge: {}", decisions(&payoff.decisions))],
            },
        ];
        entries.extend(
            payoff
                .rounds
                .iter()
                .filter(|round| round.reached > 0)
                .map(|round| Entry {
                    title: format!("Round {}", round.round),
                    summary: format!("{} reached · {} delivered", round.reached, round.delivered),
                    detail: vec![
                        format!("Reached: {} task(s)", round.reached),
                        format!("Delivered in it: {}", round.delivered),
                        format!("Share delivered: {}", rate(round.delivered_share)),
                    ],
                }),
        );
        entries
    }

    /// Every page as text, for the command line.
    pub fn text(&self) -> String {
        let mut text = format!("Stats for {}\n", self.scope);
        for page in Page::ALL {
            text.push_str(&format!("\n{}\n", page.label()));
            let entries = self.page(page);
            if entries.is_empty() {
                text.push_str("  nothing recorded\n");
            }
            for entry in entries {
                text.push_str(&format!("  {}: {}\n", entry.title, entry.summary));
                for line in entry.detail.iter().filter(|line| **line != entry.summary) {
                    text.push_str(&format!("      {line}\n"));
                }
            }
        }
        text
    }
}

/// The usage label one fact per line, so a narrow pane never cuts one.
fn usage_lines(usage: &usage_report::UsageTotals, projects: i64) -> Vec<String> {
    let label = usage.label();
    let mut lines: Vec<String> = label.split(" · ").map(str::to_owned).collect();
    let whose = if projects > 1 { "Instance" } else { "Project" };
    lines[0] = format!("{whose} usage: {}", lines[0]);
    lines
}

fn decisions(decisions: &BTreeMap<String, i64>) -> String {
    if decisions.is_empty() {
        return "none recorded".into();
    }
    decisions
        .iter()
        .map(|(call, count)| format!("{call} {count}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn money_or_dash(cost: Option<i64>) -> String {
    cost.map_or_else(|| "—".into(), usage_report::dollars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weeks_follow_iso_numbering() {
        // Monday 2026-12-07 00:00 UTC is in ISO week 50.
        assert_eq!(week(1_796_601_600_000), "2026-W50");
        assert_eq!(week(1_796_601_600_000 - 1), "2026-W49");
    }

    #[test]
    fn only_the_numbers_after_a_hash_name_tasks() {
        assert_eq!(
            scoped_ids("Revert #12 and #7, not 9 or #x")
                .into_iter()
                .collect::<Vec<_>>(),
            [7, 12]
        );
    }

    fn task(rounds: i64, delivered: bool) -> Facts {
        Facts {
            rounds,
            delivered,
            ..Facts::default()
        }
    }

    fn check(role: &str, passed: bool, baseline: bool, ms: i64) -> Item {
        Item {
            role: role.into(),
            model: None,
            version: None,
            prompt: None,
            check: (role == "check").then(|| "full".into()),
            step: true,
            baseline,
            passed,
            ms: Some(ms),
            calls: 1,
            unreported: 0,
            cost: Some(ms),
        }
    }

    #[test]
    fn rounds_stop_paying_off_where_a_fifth_of_five_tasks_are_not_delivered_in_them() {
        let mut facts: BTreeMap<i64, Facts> = (0..5).map(|n| (n, task(1, n < 3))).collect();
        // Six tasks reach round 2 and none is delivered there; four were delivered in round 1.
        facts.extend((10..16).map(|n| (n, task(2, false))));
        let payoff = payoff(&facts, BTreeMap::new());
        assert_eq!(payoff.stops_paying_off_at, Some(2));
        assert!(
            payoff.verdict.contains("0 of the 6 tasks"),
            "{}",
            payoff.verdict
        );
        assert_eq!((payoff.reached_round_3, payoff.reached_round_5), (0, 0));
        // Fewer than five tasks reaching a round decide nothing.
        let few: BTreeMap<i64, Facts> = (0..4).map(|n| (n, task(2, false))).collect();
        let payoff = super::payoff(&few, BTreeMap::new());
        assert_eq!(payoff.stops_paying_off_at, None);
        assert!(
            payoff.verdict.starts_with("Not enough data"),
            "{}",
            payoff.verdict
        );
    }

    #[test]
    fn time_after_the_first_passing_check_skips_the_baseline_and_failed_checks() {
        let mut subject = task(0, true);
        subject.items = vec![
            check("check", true, true, 1),
            check("execution", false, false, 10),
            check("check", false, false, 100),
            check("check", true, false, 1_000),
            check("review", false, false, 20),
            check("check", true, false, 3),
        ];
        let mut none = task(0, true);
        none.items = vec![check("check", true, true, 1)];
        let facts = BTreeMap::from([(1, subject), (2, none)]);
        let after = after_first_pass(&facts);
        assert_eq!((after.tasks, after.without_passing_check), (1, 1));
        assert_eq!((after.ms, after.cost_microusd), (23, Some(23)));
    }

    #[test]
    fn idle_time_is_what_waits_and_steps_leave_of_the_attempts_and_never_negative() {
        let mut subject = task(0, true);
        subject.wall_ms = 100;
        subject.waits_ms = 10;
        subject.items = vec![check("execution", false, false, 60)];
        assert_eq!(subject.idle_ms(), 30);
        // Steps that ran in parallel can add up to more than the attempt lasted.
        subject.items.push(check("review", false, false, 60));
        assert_eq!(subject.idle_ms(), 0);
    }

    #[test]
    fn a_group_without_tasks_divides_by_nothing() {
        let group = Accumulator::default().finish("none".into());
        assert_eq!((group.tasks, group.per_task.work_ms), (0, 0));
        assert_eq!(group.per_task.cost_microusd, None);
    }
}
