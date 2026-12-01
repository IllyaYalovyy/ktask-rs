//! Read model of the attempt's recorded path. Step results and delivery receipts keep
//! their own authority. A resumed attempt reads the same records as before the pause.
use super::{
    delivery,
    execution::Run,
    progress::{Decision, Phase},
    *,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Delivery {
    #[default]
    Local,
    Direct,
    Pr,
}
impl Delivery {
    fn of(mode: &str) -> Self {
        match mode {
            "direct" => Self::Direct,
            "pr" => Self::Pr,
            _ => Self::Local,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Config {
    pub baseline: bool,
    pub delivery: Delivery,
}

pub(super) fn config(db: &Connection, project: i64) -> Result<Config> {
    let baseline = db.query_row(
        "SELECT check_before_task FROM projects WHERE id=?1",
        [project],
        |r| r.get(0),
    )?;
    Ok(Config {
        baseline,
        delivery: Delivery::of(&super::configuration::delivery(db, project)?.mode),
    })
}

stored_names! {
    pub enum Stage {
        Setup => "setup",
        Baseline => "baseline",
        Build => "implement",
        Repair => "repair",
        Sync => "sync",
        Verify => "verify",
        Review => "review",
        Validate => "validate",
        Commit => "commit",
        Push => "push",
        Pr => "pr",
    }
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Setup => "Setup",
            Self::Baseline => "Baseline",
            Self::Build => "Implement",
            Self::Repair => "Repair",
            Self::Sync => "Sync",
            Self::Verify => "Verify",
            Self::Review => "Review",
            Self::Validate => "Validate",
            Self::Commit => "Commit",
            Self::Push => "Push",
            Self::Pr => "PR",
        }
    }

    fn phase(phase: Phase) -> Option<Self> {
        Some(match phase {
            Phase::Baseline => Self::Baseline,
            Phase::Implement => Self::Build,
            Phase::Fix | Phase::Judge | Phase::FinalJudge => Self::Repair,
            Phase::Integrate => Self::Sync,
            Phase::Check | Phase::VerifyFix => Self::Verify,
            Phase::Review => Self::Review,
            Phase::Validate | Phase::Decide => Self::Validate,
            Phase::Complete | Phase::Replanned => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Active,
    Passed,
    Failed,
    ChangesRequested,
    Waiting,
    Skipped,
    Interrupted,
    Pending,
}
impl State {
    fn step(state: &str) -> Self {
        match state {
            "running" => Self::Active,
            "succeeded" => Self::Passed,
            "changes_requested" => Self::ChangesRequested,
            "skipped" => Self::Skipped,
            "interrupted" => Self::Interrupted,
            _ => Self::Failed,
        }
    }

    pub fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::ChangesRequested)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Visit {
    pub stage: Stage,
    pub state: State,
    pub elapsed_ms: Option<i64>,
    pub check: Option<String>,
    pub reused_from_task: Option<i64>,
    pub trigger: Option<String>,
    pub at: Option<i64>,
    pub pass: Option<i64>,
    remediator: bool,
}

impl Visit {
    pub fn new(stage: Stage, state: State, elapsed_ms: Option<i64>) -> Self {
        Self {
            stage,
            state,
            elapsed_ms,
            at: None,
            check: None,
            reused_from_task: None,
            trigger: None,
            pass: None,
            remediator: false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Loop {
    pub from: Option<Stage>,
    pub to: Stage,
    pub reason: String,
    pub at: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct Workflow {
    pub delivery: Option<Delivery>,
    pub current: Option<Current>,
    pub remediator: bool,
    pub visits: Vec<Visit>,
    pub loops: Vec<Loop>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Current {
    pub stage: Stage,
    pub state: State,
}

pub(crate) struct Recheck<'a>(pub Phase, pub &'a str);
impl Decision for Recheck<'_> {
    fn record(&self, tx: &Transaction<'_>, run: &Run) -> Result<()> {
        record_recheck(
            tx,
            run,
            Stage::phase(self.0).unwrap_or(Stage::Validate),
            self.1,
        )
    }
}

pub(super) fn record_recheck(db: &Connection, run: &Run, from: Stage, reason: &str) -> Result<()> {
    db.execute(
        "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message,workflow_key)
        SELECT project_id,task_id,id,?2,'workflow.recheck','info',?3,?4 FROM attempts WHERE id=?1",
        params![run.attempt, now_ms(), format!("{}\n{reason}", from.label()), from],
    )?;
    Ok(())
}

impl Service {
    pub(crate) fn record_publish(&self, run: &Run) -> Result<()> {
        self.db.connection().execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             SELECT project_id,task_id,id,?3,'workflow.publish','info','Publishing verified checkpoint'
             FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running'
             AND coalesce((SELECT kind FROM events WHERE attempt_id=?1
                 AND kind IN ('workflow.publish','workflow.recheck') ORDER BY id DESC LIMIT 1),'')<>'workflow.publish'",
            params![run.attempt,run.token,now_ms()],
        )?;
        Ok(())
    }
}

struct PhaseEvent {
    id: i64,
    pass: i64,
    at: i64,
    phase: Phase,
    round: Option<i64>,
    why: String,
}

fn phase_event(id: i64, at: i64, key: Option<&str>, message: &str) -> Option<PhaseEvent> {
    let (label, rest) = message
        .strip_prefix("Workflow · ")?
        .split_once(" · repair round ")?;
    let (round, why) = rest.split_once("\nWhy: ").unwrap_or((rest, ""));
    let phase = key.and_then(Phase::parse).or_else(|| legacy_phase(label))?;
    Some(PhaseEvent {
        id,
        pass: id,
        at,
        phase,
        round: round
            .split_once('/')
            .and_then(|(number, _)| number.parse().ok()),
        why: why.to_owned(),
    })
}

fn legacy_phase(label: &str) -> Option<Phase> {
    Some(match label {
        "Starting checks" => Phase::Baseline,
        "Implement" => Phase::Implement,
        "Remediate" => Phase::Judge,
        "Fix" => Phase::Fix,
        "Integrate remote changes" => Phase::Integrate,
        "Check" => Phase::Check,
        "Review" => Phase::Review,
        "Validate" => Phase::Validate,
        "Check the remediator's fix" => Phase::VerifyFix,
        // A replan ends the attempt, so any later work in the same attempt
        // could only have followed actual completion.
        "Complete" => Phase::Complete,
        _ => return None,
    })
}

fn step_stage(role: &str, phase: Option<Phase>) -> Stage {
    match role {
        "check" if phase == Some(Phase::Baseline) => Stage::Baseline,
        "check" => Stage::Verify,
        "review" => Stage::Review,
        "validation" => Stage::Validate,
        "remediation" => Stage::Repair,
        _ if phase == Some(Phase::Fix) => Stage::Repair,
        _ => Stage::Build,
    }
}

struct AttemptRow {
    state: String,
    start: i64,
    end: Option<i64>,
    phase: Option<Phase>,
    mode: Option<String>,
    delivery_stage: Option<delivery::Stage>,
    outcome: Option<String>,
}

enum DeliveryChange {
    Receipt(delivery::Stage),
    Publish,
    Recheck,
    Repair,
    Integrate,
}

type DeliveryBoundary = (i64, DeliveryChange);

struct Events {
    phase_events: Vec<PhaseEvent>,
    loops: Vec<Loop>,
    boundaries: Vec<DeliveryBoundary>,
    waits: Vec<(i64, i64)>,
    wait: Option<i64>,
}

fn events(db: &Connection, attempt: i64) -> Result<Events> {
    let mut phase_events = Vec::new();
    let mut loops = Vec::new();
    let mut boundaries = Vec::new();
    let mut waits = Vec::new();
    let mut wait = None;
    let mut last_stage = None;
    let mut statement = db.prepare_cached(
        "SELECT id,occurred_at_ms,kind,message,workflow_key FROM events WHERE attempt_id=?1 AND
         kind IN ('workflow.progress','workflow.delivery','workflow.publish','workflow.recheck',
         'attempt.waiting','attempt.paused','attempt.resumed','attempt.interrupted','attempt.succeeded','attempt.failed')
         ORDER BY id",
    )?;
    for event in statement.query_map([attempt], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })? {
        let (id, at, kind, message, key) = event?;
        match kind.as_str() {
            "workflow.progress" => {
                let Some(mut event) = phase_event(id, at, key.as_deref(), &message) else {
                    continue;
                };
                let previous: Option<&PhaseEvent> = phase_events.last();
                let continuing = previous.filter(|p| {
                    p.phase == event.phase && (p.round == event.round || p.round.is_none())
                });
                if let Some(previous) = continuing {
                    event.pass = previous.pass;
                }
                let repair_transition =
                    matches!(event.phase, Phase::Fix | Phase::Judge) && continuing.is_none();
                let reserved_repair =
                    continuing.is_none() && previous.is_some_and(|p| p.phase == event.phase);
                if (repair_transition || reserved_repair) && !event.why.is_empty() {
                    loops.push(Loop {
                        from: last_stage,
                        to: Stage::Repair,
                        reason: event.why.clone(),
                        at,
                    });
                }
                if let Some(stage) = Stage::phase(event.phase) {
                    last_stage = Some(stage);
                }
                match event.phase {
                    Phase::Fix => boundaries.push((at, DeliveryChange::Repair)),
                    Phase::Integrate => boundaries.push((at, DeliveryChange::Integrate)),
                    _ => {}
                }
                phase_events.push(event);
            }
            "workflow.recheck" => {
                let (from, reason) = message.split_once('\n').unwrap_or(("", &message));
                loops.push(Loop {
                    from: key
                        .as_deref()
                        .and_then(Stage::parse)
                        .or_else(|| Stage::parse(&from.to_ascii_lowercase())),
                    to: Stage::Verify,
                    reason: reason.to_owned(),
                    at,
                });
                last_stage = Some(Stage::Verify);
                phase_events.push(PhaseEvent {
                    id,
                    at,
                    pass: id,
                    phase: Phase::Check,
                    round: None,
                    why: String::new(),
                });
                boundaries.push((at, DeliveryChange::Recheck));
            }
            "workflow.delivery" => {
                if let Some(stage) = delivery::Stage::parse(&message) {
                    if stage == delivery::Stage::Integrating {
                        last_stage = Some(Stage::Sync);
                    }
                    boundaries.push((at, DeliveryChange::Receipt(stage)));
                }
            }
            "workflow.publish" => boundaries.push((at, DeliveryChange::Publish)),
            "attempt.waiting" | "attempt.paused" => {
                wait.get_or_insert(at);
            }
            _ => {
                if let Some(start) = wait.take() {
                    waits.push((start, at));
                }
            }
        }
    }
    Ok(Events {
        phase_events,
        loops,
        boundaries,
        waits,
        wait,
    })
}

pub(super) fn read(db: &Connection, attempt: i64) -> Result<Workflow> {
    let AttemptRow {
        state,
        start,
        end,
        phase,
        mode,
        delivery_stage,
        outcome,
    } = db.query_row(
        "SELECT a.state,a.started_at_ms,a.finished_at_ms,p.phase,d.mode,d.stage,a.outcome
         FROM attempts a LEFT JOIN attempt_progress p ON p.attempt_id=a.id
         LEFT JOIN attempt_delivery d ON d.attempt_id=a.id WHERE a.id=?1",
        [attempt],
        |r| {
            Ok(AttemptRow {
                state: r.get(0)?,
                start: r.get(1)?,
                end: r.get(2)?,
                phase: r.get(3)?,
                mode: r.get(4)?,
                delivery_stage: r.get(5)?,
                outcome: r.get(6)?,
            })
        },
    )?;
    let delivery = mode.as_deref().map(Delivery::of);
    let Events {
        phase_events,
        loops,
        boundaries,
        waits,
        wait,
    } = events(db, attempt)?;
    let running = state == "running";
    let clock = end.or(wait).or_else(|| running.then(now_ms));
    let elapsed = |start: i64, end: i64| {
        let paused = waits
            .iter()
            .map(|&(a, b)| (b.min(end) - a.max(start)).max(0))
            .sum::<i64>();
        (end - start - paused).max(0)
    };
    let mut visits = steps(db, attempt, &phase_events, clock)?;
    let producer = visits.iter().rfind(|visit| visit.state == State::Active);
    let remediator = producer.map_or(
        matches!(phase, Some(Phase::Judge | Phase::FinalJudge)),
        |visit| visit.remediator,
    );
    let producer = producer.map(|visit| visit.stage);
    let proof = delivery_visits(&mut visits, &boundaries, delivery, clock, elapsed);
    let setup_end = boundaries
        .iter()
        .find_map(|(at, change)| {
            matches!(change, DeliveryChange::Receipt(delivery::Stage::Work)).then_some(*at)
        })
        .or_else(|| {
            (delivery_stage != Some(delivery::Stage::Preparing))
                .then(|| {
                    phase_events
                        .first()
                        .map(|p| p.at)
                        .or_else(|| visits.first().and_then(|v| v.at))
                })
                .flatten()
        });
    let mut setup = Visit::new(
        Stage::Setup,
        if setup_end.is_some() || state == "succeeded" {
            State::Passed
        } else {
            State::Active
        },
        setup_end
            .or(clock.filter(|_| delivery_stage == Some(delivery::Stage::Preparing)))
            .map(|at| elapsed(start, at)),
    );
    setup.at = Some(start);
    visits.insert(0, setup);

    // Older attempts have a checkpoint receipt, but no timestamps for those Git stages.
    use delivery::Stage as D;
    let committed = matches!(
        delivery_stage,
        Some(D::Checkpointed | D::Integrating | D::Verified | D::Pushed | D::PrReady)
    );
    if committed
        && !visits
            .iter()
            .any(|v| v.stage == Stage::Commit && v.state == State::Passed)
    {
        visits.push(Visit::new(Stage::Commit, State::Passed, None));
    }
    if matches!(delivery_stage, Some(D::Pushed | D::PrReady))
        && !visits
            .iter()
            .any(|v| v.stage == Stage::Push && v.state == State::Passed)
    {
        visits.push(Visit::new(Stage::Push, State::Passed, None));
    }
    if delivery_stage == Some(D::PrReady)
        && !visits
            .iter()
            .any(|v| v.stage == Stage::Pr && v.state == State::Passed)
    {
        visits.push(Visit::new(Stage::Pr, State::Passed, None));
    }
    if state == "succeeded"
        && delivery == Some(Delivery::Pr)
        && delivery_stage == Some(D::Pushed)
        && outcome
            .as_deref()
            .is_some_and(|o| o.ends_with("no pull request needed"))
    {
        if let Some(pr) = visits.iter_mut().rev().find(|v| v.stage == Stage::Pr) {
            pr.state = State::Skipped;
            pr.elapsed_ms = None;
        } else {
            visits.push(Visit::new(Stage::Pr, State::Skipped, None));
        }
    }
    let current = if state == "succeeded" || phase == Some(Phase::Replanned) {
        None
    } else if let Some(stage) = producer {
        Some(stage)
    } else if phase == Some(Phase::Fix) {
        Some(Stage::Repair)
    } else if delivery_stage == Some(D::Preparing) {
        Some(Stage::Setup)
    } else if phase == Some(Phase::Complete) {
        proof.or(match delivery_stage {
            Some(D::Pushed | D::PrReady) if delivery == Some(Delivery::Pr) => Some(Stage::Pr),
            Some(D::Checkpointed | D::Pushed | D::Verified)
                if delivery != Some(Delivery::Local) =>
            {
                Some(Stage::Push)
            }
            _ => Some(Stage::Commit),
        })
    } else {
        phase
            .and_then(Stage::phase)
            .or_else(|| {
                visits
                    .iter()
                    .rev()
                    .find(|v| v.stage != Stage::Setup)
                    .map(|v| v.stage)
            })
            .or(Some(Stage::Setup))
    };
    let current_state = match state.as_str() {
        "waiting" | "paused" => State::Waiting,
        "failed" => State::Failed,
        "interrupted" => State::Interrupted,
        _ => State::Active,
    };
    let live = running
        .then(|| {
            visits
                .iter()
                .rposition(|v| Some(v.stage) == current && v.state == State::Active)
        })
        .flatten();
    for (index, visit) in visits.iter_mut().enumerate() {
        if visit.state == State::Active && Some(index) != live {
            visit.state = State::Interrupted;
        }
    }
    visits.sort_by_key(|v| v.at.unwrap_or(i64::MAX));
    Ok(Workflow {
        delivery,
        current: current.map(|stage| Current {
            stage,
            state: current_state,
        }),
        remediator,
        visits,
        loops,
    })
}

fn steps(
    db: &Connection,
    attempt: i64,
    phases: &[PhaseEvent],
    clock: Option<i64>,
) -> Result<Vec<Visit>> {
    let mut stmt = db.prepare_cached(
        "SELECT s.role,s.state,s.workflow_phase,s.started_at_ms,s.finished_at_ms,
                s.check_name,source.task_id,substr(s.report,1,512),s.workflow_event_id,s.id
         FROM attempt_steps s LEFT JOIN attempt_steps source ON source.id=s.reused_from_step_id
         WHERE s.attempt_id=?1 ORDER BY s.ordinal",
    )?;
    let mut previous = None;
    Ok(stmt
        .query_map([attempt], |r| {
            let role: String = r.get(0)?;
            let state = State::step(&r.get::<_, String>(1)?);
            let start: i64 = r.get(3)?;
            let end: Option<i64> = r.get(4)?;
            let recorded_phase: Option<Phase> = r.get(2)?;
            let event = r
                .get::<_, Option<i64>>(8)?
                .and_then(|id| phases.binary_search_by_key(&id, |p| p.id).ok())
                .map(|index| &phases[index])
                .or_else(|| {
                    phases.iter().rev().find(|p| {
                        p.at < start
                            || (p.at == start
                                && recorded_phase.is_none_or(|phase| p.phase == phase))
                    })
                });
            let phase = recorded_phase.or_else(|| event.map(|p| p.phase));
            let reused: Option<i64> = r.get(6)?;
            let elapsed = reused
                .is_none()
                .then(|| {
                    end.or(clock.filter(|_| state == State::Active))
                        .filter(|&end| end >= start)
                        .map(|end| end - start)
                })
                .flatten();
            let mut visit = Visit::new(step_stage(&role, phase), state, elapsed);
            visit.remediator = role == "remediation";
            visit.at = Some(start);
            visit.check = r.get(5)?;
            visit.reused_from_task = reused;
            let step: i64 = r.get(9)?;
            let pass = event.map(|event| event.pass).unwrap_or_else(|| {
                // Before phase history was recorded, only contiguous work in the
                // same stage can be attributed to one pass.
                previous
                    .filter(|&(stage, pass)| stage == visit.stage && pass < 0)
                    .map_or(-step, |(_, pass)| pass)
            });
            visit.pass = Some(pass);
            previous = Some((visit.stage, pass));
            if state == State::Failed && role == "check" {
                visit.trigger = r
                    .get::<_, Option<String>>(7)?
                    .and_then(|s| s.lines().next().map(str::to_owned));
            }
            Ok(visit)
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn delivery_visits(
    visits: &mut Vec<Visit>,
    boundaries: &[DeliveryBoundary],
    mode: Option<Delivery>,
    clock: Option<i64>,
    elapsed: impl Fn(i64, i64) -> i64,
) -> Option<Stage> {
    use delivery::Stage as D;
    let mut open = None;
    let mut record = |stage, state, start: Option<i64>, end| {
        let mut visit = Visit::new(stage, state, start.zip(end).map(|(a, b)| elapsed(a, b)));
        visit.at = start.or(end);
        visits.push(visit);
    };
    for (at, change) in boundaries {
        let at = *at;
        let (finished, next) = match change {
            DeliveryChange::Publish => (None, Some(Stage::Push)),
            DeliveryChange::Recheck => (
                open.map(|(stage, _)| stage)
                    .filter(|stage| matches!(stage, Stage::Sync | Stage::Commit)),
                None,
            ),
            DeliveryChange::Repair if open.is_some_and(|(stage, _)| stage == Stage::Sync) => {
                (None, None)
            }
            DeliveryChange::Receipt(D::Checkpointing)
                if !matches!(open, Some((Stage::Push | Stage::Pr, _))) =>
            {
                (None, Some(Stage::Commit))
            }
            DeliveryChange::Receipt(D::Integrating) | DeliveryChange::Integrate
                if !open.is_some_and(|(stage, _)| stage == Stage::Sync) =>
            {
                (None, Some(Stage::Sync))
            }
            DeliveryChange::Receipt(D::Checkpointed)
                if open.is_some_and(|(s, _)| s == Stage::Commit) =>
            {
                (Some(Stage::Commit), None)
            }
            DeliveryChange::Receipt(D::Pushed) if !matches!(open, Some((Stage::Pr, _))) => (
                Some(Stage::Push),
                (mode == Some(Delivery::Pr)).then_some(Stage::Pr),
            ),
            DeliveryChange::Receipt(D::PrReady) => (Some(Stage::Pr), None),
            _ => continue,
        };
        if let Some(stage) = finished {
            let start = open
                .take()
                .filter(|(s, _)| *s == stage)
                .map(|(_, start)| start);
            record(stage, State::Passed, start, Some(at));
        } else if let Some((stage, start)) = open.take() {
            record(stage, State::Interrupted, Some(start), Some(at));
        }
        open = next.map(|stage| (stage, at));
    }
    if let Some((stage, start)) = open {
        record(stage, State::Active, Some(start), clock);
    }
    open.map(|(stage, _)| stage)
}
