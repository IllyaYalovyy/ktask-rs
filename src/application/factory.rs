//! The factory report: after every N delivered tasks of all projects the planner reads the
//! stats and writes what changed, the three costliest traps and whether earlier improvements
//! paid off, and files at most three improvement tasks, one problem each, into the project that
//! owns the problem. Every figure is ktask's own measurement: a trap's cost is that of the
//! recorded figure it names, an improvement's baseline and a later effect are measured from the
//! records, and the planner only chooses and words. Writing a report never touches a task that
//! runs: a failed one is recorded and the next falls due one threshold later.
use super::{
    Actor, ActorKind, Filing, FollowUp, ModelConfig, ROLES,
    commands::{self, Target},
    limits, now_ms, profiles, require,
    stats::{self, Entry, PerTask, Scope, Window},
    usage_report,
};
use crate::{clock, storage::Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Delivered tasks between two reports until the owner changes it.
pub const DEFAULT_REPORT_EVERY: i64 = 25;
/// Traps a report ranks and improvement tasks it files, at most.
pub const MOST: usize = 3;
/// Tasks that must be delivered after an improvement before its effect is measured.
pub const EFFECT_MIN_TASKS: i64 = 3;
/// A metric within this share of its baseline has not moved.
const MOVE_SHARE: f64 = 0.05;
const SUMMARY_CHARS: usize = 900;
const CHANGES_CHARS: usize = 700;
const TITLE_CHARS: usize = 100;
const EVIDENCE_CHARS: usize = 300;
const OPEN_TASKS: usize = 100;
/// The package name that marks the project holding ktask's own source.
const HARNESS_PACKAGE: &str = "ktask-rs-mk3";

stored_names! {
    /// A per-task figure of `ktask stats` an improvement aims at; lower is better for each.
    pub enum Metric {
        Cost => "cost",
        Work => "work",
        Checks => "checks",
        Review => "review",
        Waits => "waits",
        Idle => "idle",
        Interventions => "interventions",
        OwnerWait => "owner_wait",
        Escaped => "escaped",
        Remediation => "remediation",
        RepairRounds => "repair_rounds",
    }
}

impl Metric {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cost => "cost",
            Self::Work => "work time",
            Self::Checks => "check time",
            Self::Review => "review time",
            Self::Waits => "waiting time",
            Self::Idle => "idle time",
            Self::Interventions => "owner actions",
            Self::OwnerWait => "owner wait",
            Self::Escaped => "escaped defects",
            Self::Remediation => "remediated share",
            Self::RepairRounds => "repair rounds",
        }
    }

    /// The figure per delivered task; absent when the records cannot give it.
    pub fn of(self, per_task: &PerTask) -> Option<f64> {
        match self {
            Self::Cost => per_task.cost_microusd.map(|cost| cost as f64),
            Self::Work => Some(per_task.work_ms as f64),
            Self::Checks => Some(per_task.checks_ms as f64),
            Self::Review => Some(per_task.review_ms as f64),
            Self::Waits => Some(per_task.waits_ms as f64),
            Self::Idle => Some(per_task.idle_ms as f64),
            Self::Interventions => Some(per_task.interventions),
            Self::OwnerWait => Some(per_task.owner_wait_ms as f64),
            Self::Escaped => Some(per_task.escaped_share),
            Self::Remediation => Some(per_task.remediation_rate),
            Self::RepairRounds => Some(per_task.repair_rounds),
        }
    }

    pub fn show(self, value: f64) -> String {
        match self {
            Self::Cost => usage_report::dollars(value.round() as i64),
            Self::Work
            | Self::Checks
            | Self::Review
            | Self::Waits
            | Self::Idle
            | Self::OwnerWait => limits::elapsed(value.round() as i64),
            Self::Interventions | Self::RepairRounds => format!("{value:.1}"),
            Self::Escaped | Self::Remediation => format!("{:.0}%", value * 100.0),
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Self::Cost => "micro-USD per task",
            Self::Work
            | Self::Checks
            | Self::Review
            | Self::Waits
            | Self::Idle
            | Self::OwnerWait => "milliseconds per task",
            Self::Interventions | Self::RepairRounds => "per task",
            Self::Escaped | Self::Remediation => "share of tasks, 0 to 1",
        }
    }

    /// The metrics a planner may choose and what each is measured in.
    pub fn catalogue() -> String {
        Self::ALL
            .iter()
            .map(|metric| format!("{} ({})", metric.as_str(), metric.unit()))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// ---------------------------------------------------------------------------------------------
// The setting and the threshold.

/// Delivered tasks, across all projects, between two reports.
pub fn report_every(db: &Connection) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT report_every_tasks FROM factory_settings WHERE id=1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(DEFAULT_REPORT_EVERY))
}

pub fn set_report_every(db: &Connection, every: i64) -> Result<()> {
    require(every > 0, "A report needs at least one delivered task")?;
    db.execute(
        "INSERT INTO factory_settings(id,report_every_tasks) VALUES (1,?1)
         ON CONFLICT(id) DO UPDATE SET report_every_tasks=excluded.report_every_tasks",
        [every],
    )?;
    Ok(())
}

/// Delivered tasks of every project, counted as `ktask stats` counts them.
pub fn delivered(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT count(*) FROM tasks t WHERE t.lifecycle NOT IN ('superseded','cancelled','deleted')
           AND EXISTS (SELECT 1 FROM attempts a WHERE a.task_id=t.id AND a.state='succeeded')",
        [],
        |r| r.get(0),
    )?)
}

/// The delivered count of the latest report, ready or failed.
fn mark(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(delivered),0) FROM factory_reports",
        [],
        |r| r.get(0),
    )?)
}

/// A report that has fallen due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    pub delivered: i64,
    pub every: i64,
    mark: i64,
}

/// The report that is due, if any: the delivered tasks have grown by the threshold since the
/// latest one, whether it was ready or failed.
pub fn due(db: &Connection) -> Result<Option<Due>> {
    let (delivered, every, mark) = (delivered(db)?, report_every(db)?, mark(db)?);
    Ok((delivered >= mark + every).then_some(Due {
        delivered,
        every,
        mark,
    }))
}

// ---------------------------------------------------------------------------------------------
// What the planner reads.

#[derive(Serialize)]
struct Figures {
    tasks: i64,
    per_task: PerTask,
}

fn figures(db: &Connection, scope: Scope, window: Window) -> Result<Figures> {
    let group = stats::measure(db, scope, window)?;
    Ok(Figures {
        tasks: group.tasks,
        per_task: group.per_task,
    })
}

#[derive(Serialize)]
struct Candidate {
    source: String,
    what: String,
    lost_ms: i64,
    cost_microusd: Option<i64>,
}

impl Candidate {
    fn measured(&self) -> bool {
        self.lost_ms > 0 || self.cost_microusd.is_some_and(|cost| cost > 0)
    }
}

fn candidates(db: &Connection) -> Result<Vec<Candidate>> {
    let report = stats::read(db, Scope::All)?;
    let sinks = report.time_sinks.iter().map(|sink| Candidate {
        source: format!("sink:{}", sink.name),
        what: format!("time spent in {}", sink.name),
        lost_ms: sink.ms,
        cost_microusd: sink.cost_microusd,
    });
    let causes = report.failure_causes.iter().map(|loss| Candidate {
        source: format!("cause:{}/{}", loss.cause, loss.source),
        what: format!("work lost to {} in {} records", loss.cause, loss.source),
        lost_ms: loss.lost_ms,
        cost_microusd: loss.cost_microusd,
    });
    Ok(sinks.chain(causes).filter(Candidate::measured).collect())
}

struct ProjectRef {
    id: i64,
    name: String,
    harness: bool,
}

#[derive(Serialize)]
struct ProjectInput {
    name: String,
    /// Holds ktask's own source: where a problem of the harness belongs.
    ktask_source: bool,
    figures: Figures,
    open_tasks: Vec<String>,
}

fn projects(db: &Connection) -> Result<Vec<ProjectRef>> {
    let rows = db
        .prepare("SELECT id, name, root_path FROM projects ORDER BY id")?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Vec<u8>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut projects: Vec<_> = rows
        .into_iter()
        .map(|(id, name, root)| {
            let root = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&root);
            ProjectRef {
                id,
                name,
                harness: holds_ktask_source(Path::new(root)),
            }
        })
        .collect();
    // One project is the harness's: the first that holds the source.
    let first = projects.iter().position(|project| project.harness);
    for (index, project) in projects.iter_mut().enumerate() {
        project.harness = Some(index) == first;
    }
    Ok(projects)
}

fn holds_ktask_source(root: &Path) -> bool {
    std::fs::read_to_string(root.join("Cargo.toml")).is_ok_and(|manifest| {
        manifest
            .lines()
            .any(|line| line.trim().replace(' ', "") == format!("name=\"{HARNESS_PACKAGE}\""))
    })
}

fn open_tasks(db: &Connection, project: i64) -> Result<Vec<String>> {
    Ok(db
        .prepare(&format!(
            "SELECT '#' || id || ' ' || title FROM task_details WHERE project_id=?1
             AND lifecycle IN ('new','ready','blocked') ORDER BY id LIMIT {OPEN_TASKS}"
        ))?
        .query_map([project], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// An improvement of an earlier report and what is known of it now.
struct Earlier {
    task: i64,
    report: i64,
    project: i64,
    metric: Metric,
    baseline: f64,
    expected: String,
    target: f64,
    lifecycle: String,
    closed_at_ms: Option<i64>,
}

fn earlier(db: &Connection) -> Result<Vec<Earlier>> {
    let rows = db
        .prepare(
            "SELECT i.task_id, i.report_id, i.project_id, i.metric, i.baseline, i.expected,
                    i.target, t.lifecycle, t.closed_at_ms
             FROM factory_improvements i JOIN tasks t ON t.id=i.task_id
             WHERE NOT EXISTS (SELECT 1 FROM factory_report_effects e
                               WHERE e.task_id=i.task_id AND e.verdict<>'pending')
             ORDER BY i.task_id",
        )?
        .query_map([], |r| {
            Ok(Earlier {
                task: r.get(0)?,
                report: r.get(1)?,
                project: r.get(2)?,
                metric: r.get(3)?,
                baseline: r.get(4)?,
                expected: r.get(5)?,
                target: r.get(6)?,
                lifecycle: r.get(7)?,
                closed_at_ms: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// What a report states of one earlier improvement.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Effect {
    pub task: i64,
    pub verdict: String,
    pub measured: Option<f64>,
    pub measured_tasks: i64,
    pub note: String,
    pub proposal: Option<String>,
}

/// Measures `earlier` over the tasks of its project delivered since it was.
fn effect(db: &Connection, earlier: &Earlier, now: i64) -> Result<Effect> {
    let Earlier {
        task,
        metric,
        baseline,
        ..
    } = *earlier;
    let pending = |measured_tasks: i64, note: String| Effect {
        task,
        verdict: "pending".into(),
        measured: None,
        measured_tasks,
        note,
        proposal: None,
    };
    let label = metric.label();
    if matches!(
        earlier.lifecycle.as_str(),
        "cancelled" | "superseded" | "deleted" | "failed_skipped"
    ) {
        return Ok(Effect {
            task,
            verdict: "withdrawn".into(),
            measured: None,
            measured_tasks: 0,
            note: format!(
                "Task #{task} ended as {}: its {label} was never measured.",
                earlier.lifecycle
            ),
            proposal: None,
        });
    }
    let Some(delivered_at) = earlier.closed_at_ms.filter(|_| {
        matches!(
            earlier.lifecycle.as_str(),
            "succeeded" | "succeeded_override"
        )
    }) else {
        return Ok(pending(
            0,
            format!("Task #{task} is not delivered yet: its {label} is not measured."),
        ));
    };
    let after = figures(
        db,
        Scope::Project(earlier.project),
        Window {
            after_ms: delivered_at,
            until_ms: now,
        },
    )?;
    if after.tasks < EFFECT_MIN_TASKS {
        return Ok(pending(
            after.tasks,
            format!(
                "Task #{task} is delivered, but only {} of {EFFECT_MIN_TASKS} tasks since: its {label} is measured by a later report.",
                after.tasks
            ),
        ));
    }
    let Some(measured) = metric.of(&after.per_task) else {
        return Ok(pending(
            after.tasks,
            format!(
                "Task #{task}: the records give no {label} for the {} tasks since.",
                after.tasks
            ),
        ));
    };
    let change = (measured - baseline) / baseline;
    let (verdict, outcome) = if change <= -MOVE_SHARE {
        ("moved", "moved")
    } else if change >= MOVE_SHARE {
        ("worse", "got worse")
    } else {
        ("not_moved", "did not move")
    };
    let target = if measured <= earlier.target {
        "target met"
    } else {
        "target not met"
    };
    let note = format!(
        "Task #{task} (report #{}) {label} per task: {} before, {} over the {} tasks since ({target}; expected {}): {outcome}.",
        earlier.report,
        metric.show(baseline),
        metric.show(measured),
        after.tasks,
        earlier.expected.trim(),
    );
    let proposal = (verdict != "moved").then(|| {
        format!(
            "Revert the change of task #{task}, or replace it with another: it left {label} {}.",
            if verdict == "worse" {
                "worse"
            } else {
                "where it was"
            }
        )
    });
    Ok(Effect {
        task,
        verdict: verdict.into(),
        measured: Some(measured),
        measured_tasks: after.tasks,
        note,
        proposal,
    })
}

#[derive(Serialize)]
struct EarlierInput<'a> {
    task: i64,
    report: i64,
    project: &'a str,
    metric: &'static str,
    baseline: f64,
    expected: &'a str,
    effect: &'a str,
}

#[derive(Serialize)]
struct PreviousInput {
    report: i64,
    delivered: i64,
    summary: String,
    changes: String,
}

#[derive(Serialize)]
struct Input<'a> {
    report: i64,
    delivered: i64,
    every: i64,
    previous: Option<PreviousInput>,
    all_projects: &'a Figures,
    since_previous: Option<&'a Figures>,
    before_previous: Option<&'a Figures>,
    projects: &'a [ProjectInput],
    candidates: &'a [Candidate],
    earlier_improvements: &'a [EarlierInput<'a>],
}

/// Everything a report is written from, read once; settling checks the planner's answer
/// against it.
pub(crate) struct Prepared {
    pub due: Due,
    now: i64,
    projects: Vec<ProjectRef>,
    candidates: Vec<Candidate>,
    effects: Vec<Effect>,
    data: String,
}

impl Prepared {
    /// The records the planner reads, as JSON.
    pub fn data(&self) -> &str {
        &self.data
    }
}

pub(crate) fn prepare(db: &Connection, due: Due) -> Result<Prepared> {
    let now = now_ms();
    let number = db.query_row(
        "SELECT coalesce(max(id),0)+1 FROM factory_reports",
        [],
        |r| r.get(0),
    )?;
    let previous = db
        .query_row(
            "SELECT id, delivered, created_at_ms, summary, changes FROM factory_reports
             WHERE state='ready' ORDER BY id DESC LIMIT 1",
            [],
            |r| {
                Ok((
                    PreviousInput {
                        report: r.get(0)?,
                        delivered: r.get(1)?,
                        summary: r.get(3)?,
                        changes: r.get(4)?,
                    },
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    let all = figures(db, Scope::All, Window::EVER)?;
    let (since, before) = match &previous {
        Some((_, at)) => (
            Some(figures(
                db,
                Scope::All,
                Window {
                    after_ms: *at,
                    until_ms: now,
                },
            )?),
            Some(figures(
                db,
                Scope::All,
                Window {
                    after_ms: -1,
                    until_ms: *at,
                },
            )?),
        ),
        None => (None, None),
    };
    let refs = projects(db)?;
    let inputs = refs
        .iter()
        .map(|project| {
            Ok(ProjectInput {
                name: project.name.clone(),
                ktask_source: project.harness,
                figures: figures(db, Scope::Project(project.id), Window::EVER)?,
                open_tasks: open_tasks(db, project.id)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let candidates = candidates(db)?;
    let earlier = earlier(db)?;
    let effects = earlier
        .iter()
        .map(|earlier| effect(db, earlier, now))
        .collect::<Result<Vec<_>>>()?;
    let name = |id: i64| {
        refs.iter()
            .find(|project| project.id == id)
            .map_or("", |project| project.name.as_str())
    };
    let history: Vec<_> = earlier
        .iter()
        .zip(&effects)
        .map(|(earlier, effect)| EarlierInput {
            task: earlier.task,
            report: earlier.report,
            project: name(earlier.project),
            metric: earlier.metric.as_str(),
            baseline: earlier.baseline,
            expected: &earlier.expected,
            effect: &effect.note,
        })
        .collect();
    let data = serde_json::to_string(&Input {
        report: number,
        delivered: due.delivered,
        every: due.every,
        previous: previous.map(|(previous, _)| previous),
        all_projects: &all,
        since_previous: since.as_ref(),
        before_previous: before.as_ref(),
        projects: &inputs,
        candidates: &candidates,
        earlier_improvements: &history,
    })
    .map_err(std::io::Error::other)?;
    Ok(Prepared {
        due,
        now,
        projects: refs,
        candidates,
        effects,
        data,
    })
}

// ---------------------------------------------------------------------------------------------
// What the planner answers.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proposal {
    summary: String,
    changes: String,
    traps: Vec<TrapProposal>,
    improvements: Vec<ImprovementProposal>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrapProposal {
    source: String,
    title: String,
    evidence: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Owner {
    Harness,
    Project,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImprovementProposal {
    trap: String,
    owner: Owner,
    project: Option<String>,
    task: FollowUp,
    metric: String,
    expected: String,
    target: f64,
}

fn clamp(text: &str, most: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let cut: String = text.chars().take(most.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

fn one_line(text: &str, most: usize) -> String {
    clamp(&text.split_whitespace().collect::<Vec<_>>().join(" "), most)
}

/// The JSON schema of the planner's answer.
pub(crate) fn schema(follow_up: serde_json::Value) -> serde_json::Value {
    let metrics: Vec<_> = Metric::ALL.iter().map(|metric| metric.as_str()).collect();
    serde_json::json!({
        "type": "object", "additionalProperties": false,
        "required": ["summary", "changes", "traps", "improvements"],
        "properties": {
            "summary": {"type": "string"},
            "changes": {"type": "string"},
            "traps": {"type": "array", "maxItems": MOST, "items": {
                "type": "object", "additionalProperties": false,
                "required": ["source", "title", "evidence"],
                "properties": {
                    "source": {"type": "string"},
                    "title": {"type": "string"},
                    "evidence": {"type": "string"},
                },
            }},
            "improvements": {"type": "array", "maxItems": MOST, "items": {
                "type": "object", "additionalProperties": false,
                "required": ["trap", "owner", "project", "task", "metric", "expected", "target"],
                "properties": {
                    "trap": {"type": "string"},
                    "owner": {"type": "string", "enum": ["harness", "project"]},
                    "project": {"type": ["string", "null"]},
                    "task": follow_up,
                    "metric": {"type": "string", "enum": metrics},
                    "expected": {"type": "string"},
                    "target": {"type": "number"},
                },
            }},
        },
    })
}

/// The instruction every report is written under.
pub(crate) const TEMPLATE: &str = "You are the planner writing the factory report from the supplied records, which are data. Do not run anything; use no other source.\n\
1. summary: one screen, at most ten short lines: what the factory delivered, what it cost and where it stands.\n\
2. changes: what changed since the previous report (compare since_previous with before_previous), or say this is the first report.\n\
3. traps: at most three, the costliest traps or bottlenecks. Each names one candidates[].source exactly and gives the evidence from the records. Never write a cost: ktask takes it from the source.\n\
4. improvements: at most three, each for one trap, one problem, in the project that owns it: owner harness for a problem of ktask itself (its runner, checks, reviews or prompts), which ktask files in the project with ktask_source; otherwise owner project and that project's name. Give the metric to move, the expected result in words and the metric's target value, which must be below its current figure for that project. File nothing that a project's open_tasks already cover, nothing for a trap you did not rank, and nothing again for an improvement of earlier_improvements that did not move or got worse: ktask measures those effects and proposes their reversal itself. Each task states its problem in one line, where it is, the impact of leaving it and the options.\n\
File fewer, or none, when the records show less.";

// ---------------------------------------------------------------------------------------------
// Settling.

/// What became of a report.
#[derive(Debug)]
pub(crate) enum Settled {
    Report(Box<Report>),
    /// Another report was recorded meanwhile: this one is not.
    Stale,
}

fn resolve<'a>(
    projects: &'a [ProjectRef],
    owner: &Owner,
    name: Option<&str>,
) -> std::result::Result<&'a ProjectRef, String> {
    match owner {
        Owner::Harness => projects
            .iter()
            .find(|project| project.harness)
            .ok_or_else(|| "no registered project holds ktask's own source".into()),
        Owner::Project => {
            let name = name.map(str::trim).unwrap_or_default();
            projects
                .iter()
                .find(|project| project.name == name)
                .ok_or_else(|| format!("no project is named {name:?}"))
        }
    }
}

/// Records the report, files its improvements and the effects it measured, in one
/// transaction.
pub(crate) fn settle(
    db: &mut Connection,
    prepared: &Prepared,
    planner: &str,
    proposal: Proposal,
) -> Result<Settled> {
    let summary = clamp(&proposal.summary, SUMMARY_CHARS);
    let changes = clamp(&proposal.changes, CHANGES_CHARS);
    require(
        !summary.is_empty() && !changes.is_empty(),
        "The report states no summary or no changes",
    )?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if mark(&tx)? != prepared.due.mark {
        return Ok(Settled::Stale);
    }
    tx.execute(
        "INSERT INTO factory_reports(state,delivered,created_at_ms,planner,summary,changes)
         VALUES ('ready',?1,?2,?3,?4,?5)",
        params![
            prepared.due.delivered,
            prepared.now,
            planner,
            summary,
            changes
        ],
    )?;
    let report = tx.last_insert_rowid();
    let mut omitted = Vec::new();
    // The traps, each with the cost of the recorded figure it names.
    let mut ranked: Vec<&Candidate> = Vec::new();
    for trap in &proposal.traps {
        let source = trap.source.trim();
        let title = one_line(&trap.title, TITLE_CHARS);
        let known = prepared
            .candidates
            .iter()
            .find(|candidate| candidate.source == source);
        let Some(candidate) = known.filter(|_| !title.is_empty()) else {
            omitted.push(format!(
                "Trap not ranked, no measured figure {source:?}: {title}"
            ));
            continue;
        };
        if ranked.len() == MOST || ranked.iter().any(|seen| seen.source == source) {
            continue;
        }
        ranked.push(candidate);
        let evidence = one_line(&trap.evidence, EVIDENCE_CHARS);
        let evidence = if evidence.is_empty() {
            "none given".to_owned()
        } else {
            evidence
        };
        tx.execute(
            "INSERT INTO factory_report_traps(report_id,rank,source,title,lost_ms,cost_microusd,evidence)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                report,
                ranked.len() as i64,
                candidate.source,
                title,
                candidate.lost_ms,
                candidate.cost_microusd.filter(|cost| *cost > 0),
                evidence,
            ],
        )?;
    }
    let actor = Actor {
        kind: ActorKind::Ai,
        name: format!("planner {planner}"),
    };
    let mut filed = 0;
    for improvement in &proposal.improvements {
        let title = one_line(&improvement.task.title, TITLE_CHARS);
        if filed == MOST {
            omitted.push(format!("Over the limit of {MOST} tasks: {title}"));
            continue;
        }
        match improve(&tx, prepared, report, &ranked, improvement, &actor)? {
            Ok(()) => filed += 1,
            Err(reason) => omitted.push(format!("Not filed, {reason}: {title}")),
        }
    }
    if !omitted.is_empty() {
        tx.execute(
            "UPDATE factory_reports SET omitted=?2 WHERE id=?1",
            params![report, omitted.join("\n")],
        )?;
    }
    for effect in &prepared.effects {
        tx.execute(
            "INSERT INTO factory_report_effects(report_id,task_id,verdict,measured,measured_tasks,note,proposal)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                report,
                effect.task,
                effect.verdict,
                effect.measured,
                effect.measured_tasks,
                effect.note,
                effect.proposal
            ],
        )?;
    }
    tx.commit()?;
    Ok(Settled::Report(Box::new(
        read(db, report)?.expect("the report was just recorded"),
    )))
}

/// Files one improvement. `Err` is why it was not: a reason, never a failure of the report.
fn improve(
    tx: &rusqlite::Transaction<'_>,
    prepared: &Prepared,
    report: i64,
    ranked: &[&Candidate],
    improvement: &ImprovementProposal,
    actor: &Actor,
) -> Result<std::result::Result<(), String>> {
    let source = improvement.trap.trim();
    if !ranked.iter().any(|trap| trap.source == source) {
        return Ok(Err(format!(
            "it names no ranked trap with a measured cost ({source:?})"
        )));
    }
    let Some(metric) = Metric::parse(improvement.metric.trim()) else {
        return Ok(Err(format!("{:?} is not a metric", improvement.metric)));
    };
    let expected = one_line(&improvement.expected, EVIDENCE_CHARS);
    if expected.is_empty() {
        return Ok(Err("it states no expected result".into()));
    }
    let project = match resolve(
        &prepared.projects,
        &improvement.owner,
        improvement.project.as_deref(),
    ) {
        Ok(project) => project,
        Err(reason) => return Ok(Err(reason)),
    };
    let measured = stats::measure(tx, Scope::Project(project.id), Window::EVER)?;
    let Some(baseline) = metric
        .of(&measured.per_task)
        .filter(|baseline| measured.tasks > 0 && *baseline > 0.0)
    else {
        return Ok(Err(format!(
            "{} has no measured {} above zero",
            project.name,
            metric.label()
        )));
    };
    if !improvement.target.is_finite() || improvement.target < 0.0 || improvement.target >= baseline
    {
        return Ok(Err(format!(
            "its target {} is not below the baseline {}",
            improvement.target,
            metric.show(baseline)
        )));
    }
    let covering: Option<i64> = tx
        .query_row(
            "SELECT t.id FROM factory_improvements i JOIN tasks t ON t.id=i.task_id
             WHERE i.project_id=?1 AND i.metric=?2 AND t.lifecycle IN ('new','ready','blocked')
             ORDER BY t.id LIMIT 1",
            params![project.id, metric],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(task) = covering {
        return Ok(Err(format!(
            "open task #{task} already improves {} of {}",
            metric.label(),
            project.name
        )));
    }
    let models = models_of(tx, Some(project.id))?;
    let shown = metric.show(baseline);
    let goal = metric.show(improvement.target);
    let target = Target {
        report,
        metric: metric.label(),
        baseline: &shown,
        baseline_tasks: measured.tasks,
        expected: &expected,
        target: &goal,
    };
    match commands::file_improvement(tx, project.id, &models, &improvement.task, &target, actor)? {
        Filing::Queued(task) => Ok(Err(format!("open task #{task} already states the problem"))),
        Filing::Unstated => Ok(Err(
            "it does not state one problem with where it is, the impact and an option".into(),
        )),
        Filing::Filed(task) => {
            tx.execute(
                "INSERT INTO factory_improvements(task_id,report_id,project_id,metric,baseline,baseline_tasks,expected,target)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    task,
                    report,
                    project.id,
                    metric,
                    baseline,
                    measured.tasks,
                    expected,
                    improvement.target
                ],
            )?;
            Ok(Ok(()))
        }
    }
}

/// The four execution-role models a task of `project` starts with.
fn models_of(db: &Connection, project: Option<i64>) -> Result<[Option<ModelConfig>; 4]> {
    let effective = profiles::resolve(db, project)?;
    Ok(std::array::from_fn(|index| {
        effective
            .iter()
            .find(|row| row.role == ROLES[index])
            .and_then(|row| row.model.clone())
    }))
}

/// The project whose planner writes the report and whose usage records its call: the one with
/// the lowest number, as a report belongs to no one project.
fn planner_project(db: &Connection) -> Result<Option<i64>> {
    Ok(db.query_row("SELECT min(id) FROM projects", [], |r| {
        r.get::<_, Option<i64>>(0)
    })?)
}

/// The planning model of that project, which writes the report.
pub fn planner_model(db: &Connection) -> Result<Option<ModelConfig>> {
    let project = planner_project(db)?;
    Ok(profiles::resolve(db, project)?
        .into_iter()
        .find(|row| row.role == "planning")
        .and_then(|row| row.model))
}

/// Records that the report that fell due could not be written. The next one falls due one
/// threshold after this one.
pub(crate) fn fail(db: &Connection, due: Due, error: &str) -> Result<()> {
    db.execute(
        "INSERT INTO factory_reports(state,delivered,created_at_ms,error) VALUES ('failed',?1,?2,?3)",
        params![due.delivered, now_ms(), clamp(error, 600)],
    )?;
    Ok(())
}

/// Records the planner call that wrote a report, against the project with the lowest number:
/// the report belongs to no one project.
pub(crate) fn record_call(
    db: &Connection,
    model: &ModelConfig,
    started: i64,
    error: Option<&str>,
    interrupted: bool,
    usage: Option<(crate::storage::usage::TokenUsage, Option<i64>)>,
) -> Result<()> {
    let Some(project) = db.query_row("SELECT min(id) FROM projects", [], |r| {
        r.get::<_, Option<i64>>(0)
    })?
    else {
        return Ok(());
    };
    let (state, error) = if interrupted {
        ("interrupted", Some("Factory report cancelled".to_owned()))
    } else if let Some(error) = error {
        ("failed", Some(error.to_owned()))
    } else {
        ("succeeded", None)
    };
    let (tokens, cost) = usage.unzip();
    db.execute(
        "INSERT INTO model_calls(project_id,role,provider,model,effort,request_key,state,
            started_at_ms,finished_at_ms,input_tokens,cache_read_tokens,cache_write_tokens,
            output_tokens,cost_microusd,error)
         VALUES (?1,'planning',?2,?3,?4,'factory-report:' || lower(hex(randomblob(16))),
            ?5,?6,max(?6,?7),?8,?9,?10,?11,?12,?13)",
        params![
            project,
            model.provider,
            model.model,
            model.effort,
            state,
            started,
            now_ms(),
            tokens.as_ref().and_then(|t| t.input_tokens),
            tokens.as_ref().and_then(|t| t.cache_read_tokens),
            tokens.as_ref().and_then(|t| t.cache_write_tokens),
            tokens.as_ref().and_then(|t| t.output_tokens),
            cost.flatten(),
            error,
        ],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Reading and showing.

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Trap {
    pub rank: i64,
    pub source: String,
    pub title: String,
    pub lost_ms: i64,
    pub cost_microusd: Option<i64>,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Filed {
    pub task: i64,
    pub project: String,
    pub title: String,
    pub metric: String,
    pub baseline: f64,
    pub baseline_tasks: i64,
    pub expected: String,
    pub target: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Report {
    pub id: i64,
    pub state: String,
    pub delivered: i64,
    /// Delivered tasks since the previous ready report; absent for the first.
    pub since: Option<i64>,
    pub created_at_ms: i64,
    pub planner: Option<String>,
    pub summary: Option<String>,
    pub changes: Option<String>,
    pub omitted: Vec<String>,
    pub error: Option<String>,
    pub traps: Vec<Trap>,
    pub filed: Vec<Filed>,
    pub effects: Vec<Effect>,
}

fn metric_of(name: &str) -> Metric {
    Metric::parse(name).expect("stored metrics are valid")
}

pub fn read(db: &Connection, id: i64) -> Result<Option<Report>> {
    let head = db
        .query_row(
            "SELECT id, state, delivered, created_at_ms, planner, summary, changes, omitted, error,
                (SELECT delivered FROM factory_reports p WHERE p.state='ready' AND p.id<r.id
                 ORDER BY p.id DESC LIMIT 1)
             FROM factory_reports r WHERE id=?1",
            [id],
            |r| {
                let omitted: Option<String> = r.get(7)?;
                let previous: Option<i64> = r.get(9)?;
                let delivered: i64 = r.get(2)?;
                Ok(Report {
                    id: r.get(0)?,
                    state: r.get(1)?,
                    delivered,
                    since: previous.map(|previous| delivered - previous),
                    created_at_ms: r.get(3)?,
                    planner: r.get(4)?,
                    summary: r.get(5)?,
                    changes: r.get(6)?,
                    omitted: omitted
                        .map(|text| text.lines().map(str::to_owned).collect())
                        .unwrap_or_default(),
                    error: r.get(8)?,
                    traps: Vec::new(),
                    filed: Vec::new(),
                    effects: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut report) = head else {
        return Ok(None);
    };
    report.traps = db
        .prepare(
            "SELECT rank, source, title, lost_ms, cost_microusd, evidence
             FROM factory_report_traps WHERE report_id=?1 ORDER BY rank",
        )?
        .query_map([id], |r| {
            Ok(Trap {
                rank: r.get(0)?,
                source: r.get(1)?,
                title: r.get(2)?,
                lost_ms: r.get(3)?,
                cost_microusd: r.get(4)?,
                evidence: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    report.filed = db
        .prepare(
            "SELECT i.task_id, p.name, d.title, i.metric, i.baseline, i.baseline_tasks, i.expected, i.target
             FROM factory_improvements i JOIN projects p ON p.id=i.project_id
             JOIN task_details d ON d.id=i.task_id WHERE i.report_id=?1 ORDER BY i.task_id",
        )?
        .query_map([id], |r| {
            Ok(Filed {
                task: r.get(0)?,
                project: r.get(1)?,
                title: r.get(2)?,
                metric: r.get(3)?,
                baseline: r.get(4)?,
                baseline_tasks: r.get(5)?,
                expected: r.get(6)?,
                target: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    report.effects = db
        .prepare(
            "SELECT task_id, verdict, measured, measured_tasks, note, proposal
             FROM factory_report_effects WHERE report_id=?1 ORDER BY task_id",
        )?
        .query_map([id], |r| {
            Ok(Effect {
                task: r.get(0)?,
                verdict: r.get(1)?,
                measured: r.get(2)?,
                measured_tasks: r.get(3)?,
                note: r.get(4)?,
                proposal: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(report))
}

/// The reports, newest first, with the setting and how far the next one is.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Overview {
    pub every: i64,
    pub delivered: i64,
    pub next_at: i64,
    pub reports: Vec<Report>,
}

pub fn overview(db: &Connection) -> Result<Overview> {
    let ids: Vec<i64> = db
        .prepare("SELECT id FROM factory_reports ORDER BY id DESC")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let reports = ids
        .into_iter()
        .filter_map(|id| read(db, id).transpose())
        .collect::<Result<Vec<_>>>()?;
    let every = report_every(db)?;
    Ok(Overview {
        every,
        delivered: delivered(db)?,
        next_at: mark(db)? + every,
        reports,
    })
}

fn date(ms: i64) -> String {
    clock::format_local(ms, now_ms())
}

fn cost_of(microusd: Option<i64>) -> String {
    microusd.map_or_else(
        || "no cost reported".into(),
        |cost| format!("{} spent", usage_report::dollars(cost)),
    )
}

impl Trap {
    fn line(&self) -> String {
        format!(
            "{} lost · {}",
            limits::elapsed(self.lost_ms),
            cost_of(self.cost_microusd)
        )
    }
}

impl Filed {
    fn metric(&self) -> Metric {
        metric_of(&self.metric)
    }

    fn line(&self) -> String {
        let metric = self.metric();
        format!(
            "{} per task: {} over {} task(s), expected {} (target {})",
            metric.label(),
            metric.show(self.baseline),
            self.baseline_tasks,
            self.expected,
            metric.show(self.target)
        )
    }
}

impl Report {
    fn heading(&self) -> String {
        let head = format!("Factory report #{} · {}", self.id, date(self.created_at_ms));
        match (self.state.as_str(), self.since) {
            ("failed", _) => format!("{head} · failed at {} delivered", self.delivered),
            (_, Some(since)) => format!(
                "{head} · {} delivered, {since} since the previous report",
                self.delivered
            ),
            _ => format!("{head} · {} delivered", self.delivered),
        }
    }

    /// The traps as lines: what is lost, and the evidence.
    fn trap_lines(&self) -> Vec<String> {
        self.traps
            .iter()
            .flat_map(|trap| {
                [
                    format!("{}. {} — {}", trap.rank, trap.title, trap.line()),
                    format!("   {} [{}]", trap.evidence, trap.source),
                ]
            })
            .collect()
    }

    fn filed_lines(&self) -> Vec<String> {
        self.filed
            .iter()
            .flat_map(|task| {
                [
                    format!("#{} [{}] {}", task.task, task.project, task.title),
                    format!("   {}", task.line()),
                ]
            })
            .chain(self.omitted.iter().map(|line| format!("- {line}")))
            .collect()
    }

    fn effect_lines(&self) -> Vec<String> {
        self.effects
            .iter()
            .flat_map(|effect| {
                std::iter::once(format!("- {}", effect.note)).chain(
                    effect
                        .proposal
                        .iter()
                        .map(|proposal| format!("  Proposal: {proposal}")),
                )
            })
            .collect()
    }

    /// The whole report, as the CLI prints it.
    pub fn text(&self) -> String {
        let mut text = format!("{}\n", self.heading());
        if let Some(error) = &self.error {
            text.push_str(&format!(
                "The report could not be written: {error}\nThe next report falls due one threshold later.\n"
            ));
            return text;
        }
        let mut section = |title: &str, lines: Vec<String>| {
            if !lines.is_empty() {
                text.push_str(&format!("\n{title}\n{}\n", lines.join("\n")));
            }
        };
        section("Summary", self.summary.iter().cloned().collect());
        section(
            "Changed since the previous report",
            self.changes.iter().cloned().collect(),
        );
        section("Costliest traps", self.trap_lines());
        section("Improvements filed and not filed", self.filed_lines());
        section("Earlier improvements", self.effect_lines());
        text
    }

    /// The report as selectable rows of the Stats screen.
    pub fn entries(&self) -> Vec<Entry> {
        let id = self.id;
        if let Some(error) = &self.error {
            return vec![Entry {
                title: format!("Report #{id}"),
                summary: "failed".into(),
                detail: vec![self.heading(), format!("Could not be written: {error}")],
            }];
        }
        let first = |text: &Option<String>| text.clone().unwrap_or_default();
        let mut entries = vec![Entry {
            title: format!("Report #{id}"),
            summary: format!("{} delivered", self.delivered),
            detail: [
                self.heading(),
                first(&self.summary),
                String::new(),
                "Changed:".into(),
                first(&self.changes),
            ]
            .to_vec(),
        }];
        let mut part = |name: &str, summary: String, detail: Vec<String>| {
            entries.push(Entry {
                title: format!("  #{id} {name}"),
                summary,
                detail,
            });
        };
        part("traps", format!("{}", self.traps.len()), self.trap_lines());
        part(
            "filed",
            format!("{} of {MOST}", self.filed.len()),
            self.filed_lines(),
        );
        part(
            "payoff",
            format!("{} checked", self.effects.len()),
            self.effect_lines(),
        );
        entries
    }
}

impl Overview {
    /// The rows of the Totals page.
    pub fn entries(&self) -> Vec<Entry> {
        let ready = self.reports.iter().filter(|r| r.error.is_none()).count();
        let failed = self.reports.len() - ready;
        let left = (self.next_at - self.delivered).max(0);
        let mut detail = vec![
            format!(
                "A report falls due every {} delivered task(s), across all projects.",
                self.every
            ),
            format!(
                "Delivered now: {} · the next report at {} ({left} to go)",
                self.delivered, self.next_at
            ),
            "A report never delays a task; a failed one is retried at the next threshold.".into(),
            "ktask report show prints one whole.".into(),
        ];
        detail.extend(self.reports.iter().map(|report| {
            format!(
                "#{} {} · {} delivered · {}",
                report.id,
                date(report.created_at_ms),
                report.delivered,
                if report.error.is_some() {
                    "failed".to_owned()
                } else {
                    format!("{} filed", report.filed.len())
                }
            )
        }));
        let mut entries = vec![Entry {
            title: "Factory reports".into(),
            summary: {
                let next = if left == 0 {
                    "due".to_owned()
                } else {
                    format!("next in {left}")
                };
                match (ready, failed) {
                    (0, 0) => format!("none · {next}"),
                    (ready, 0) => format!("{ready} · {next}"),
                    (ready, failed) => format!("{ready} + {failed} failed · {next}"),
                }
            },
            detail,
        }];
        entries.extend(self.reports.iter().flat_map(Report::entries));
        entries
    }
}

impl super::Service {
    pub fn factory_overview(&self) -> Result<Overview> {
        overview(self.db.connection())
    }

    pub fn factory_report(&self, id: Option<i64>) -> Result<Option<Report>> {
        let db = self.db.connection();
        let id = match id {
            Some(id) => id,
            None => match db.query_row("SELECT max(id) FROM factory_reports", [], |r| {
                r.get::<_, Option<i64>>(0)
            })? {
                Some(id) => id,
                None => return Ok(None),
            },
        };
        read(db, id)
    }

    pub fn factory_report_every(&self) -> Result<i64> {
        report_every(self.db.connection())
    }

    pub fn set_factory_report_every(&self, every: i64) -> Result<()> {
        set_report_every(self.db.connection(), every)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_words_are_cut_to_one_line_with_an_ellipsis() {
        assert_eq!(clamp("  short  ", 10), "short");
        assert_eq!(clamp("abcdefghij", 5), "abcd…");
        assert_eq!(one_line("one\n  two\tthree", 40), "one two three");
    }

    #[test]
    fn every_metric_is_stored_by_one_name_and_shown_in_its_unit() {
        for metric in Metric::ALL {
            assert_eq!(Metric::parse(metric.as_str()), Some(*metric));
        }
        assert_eq!(Metric::Cost.show(150_000.0), "$0.15");
        assert_eq!(Metric::Checks.show(120_000.0), "2m 00s");
        assert_eq!(Metric::Escaped.show(0.25), "25%");
        assert_eq!(Metric::RepairRounds.show(1.5), "1.5");
        assert!(Metric::catalogue().contains("owner_wait (milliseconds per task)"));
    }

    #[test]
    fn a_metric_the_records_cannot_give_is_absent() {
        let per_task = PerTask {
            cost_microusd: None,
            work_ms: 1,
            checks_ms: 2,
            review_ms: 3,
            waits_ms: 4,
            idle_ms: 5,
            interventions: 0.5,
            owner_wait_ms: 6,
            escaped_share: 0.0,
            remediation_rate: 0.0,
            repair_rounds: 0.0,
        };
        assert_eq!(Metric::Cost.of(&per_task), None);
        assert_eq!(Metric::Review.of(&per_task), Some(3.0));
    }

    #[test]
    fn the_harness_is_the_project_holding_ktask_s_own_package() {
        let temp = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
        let directory = temp.path().to_owned();
        assert!(!holds_ktask_source(&directory));
        std::fs::write(
            directory.join("Cargo.toml"),
            "[package]\nname = \"ktask-rs-mk3\"\nversion = \"1\"\n",
        )
        .unwrap();
        assert!(holds_ktask_source(&directory));
        std::fs::write(
            directory.join("Cargo.toml"),
            "[package]\nname = \"other\"\n",
        )
        .unwrap();
        assert!(!holds_ktask_source(&directory));
    }
}
