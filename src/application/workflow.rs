//! Read model of the attempt's recorded path. Step results and delivery receipts keep
//! their own authority. A resumed attempt reads the same records as before the pause.
use super::{
    delivery, direction,
    execution::{ORPHANED_PAUSE, Run, SUPERVISOR_DIAGNOSIS_SCOPE, legacy_orphan_report},
    lenses,
    progress::{BLOCKING_REVIEW_HEADER, Decision, Phase, Progress},
    repair_round::{self, RepairRound},
    *,
};

stored_names! {
    #[derive(Default)]
    pub enum Delivery {
        #[default]
        Local => "local",
        Direct => "direct",
        Pr => "pr",
    }
}

impl Delivery {
    fn of(mode: &str) -> Self {
        Self::parse(mode).unwrap_or_default()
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
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Loop {
    pub from: Option<Stage>,
    pub to: Stage,
    pub reason: String,
    pub at: i64,
    pub round: Option<i64>,
}

#[derive(Clone, Debug)]
pub(crate) struct Workflow {
    pub delivery: Option<Delivery>,
    pub current: Option<Current>,
    pub repair_round: i64,
    pub repair_reason: Option<String>,
    pub live_repair: Option<RepairRound>,
    /// The latest direction call of the attempt when it redirected the work.
    pub redirect: Option<direction::Recorded>,
    pub review_summary: Option<String>,
    pub visits: Vec<Visit>,
    pub loops: Vec<Loop>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Current {
    pub stage: Stage,
    pub state: State,
}

struct Recheck<'a>(Stage, &'a str);
impl Decision for Recheck<'_> {
    fn record(&self, tx: &Transaction<'_>, run: &Run) -> Result<()> {
        record_recheck(tx, run, self.0, self.1)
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
    pub(crate) fn recheck_workflow(
        &mut self,
        run: &Run,
        progress: &Progress,
        previous: Phase,
        reason: &str,
    ) -> Result<()> {
        let from = match Stage::phase(previous) {
            Some(stage) => stage,
            None => {
                // Complete leaves the phase unchanged during delivery and supervisor repair.
                // Read the recorded stage before saving the transition to Check.
                let mode = Delivery::of(&self.attempt_delivery(run)?.mode);
                events(self.db.connection(), run.attempt, Some(mode), &[])?
                    .stages
                    .last
                    .unwrap_or(Stage::Validate)
            }
        };
        self.save_decision(run, progress, &Recheck(from, reason))
    }

    pub(crate) fn record_publish(&self, run: &Run) -> Result<()> {
        self.db.connection().execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             SELECT project_id,task_id,id,?3,'workflow.publish','info','Publishing verified checkpoint'
             FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running'",
            params![run.attempt,run.token,now_ms()],
        )?;
        Ok(())
    }
}

pub(super) struct PhaseEvent {
    id: i64,
    pass: i64,
    at: i64,
    phase: Phase,
    pub(super) round: Option<i64>,
    why: String,
}

pub(super) fn phase_event(
    id: i64,
    at: i64,
    key: Option<&str>,
    message: &str,
) -> Option<PhaseEvent> {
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
        "Fix" | "Repair" => Phase::Fix,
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

pub(crate) fn event_stage(label: &str) -> Option<Stage> {
    legacy_phase(label).and_then(Stage::phase)
}

fn step_stage(role: &str, phase: Option<Phase>) -> Stage {
    match role {
        "check" if phase == Some(Phase::Baseline) => Stage::Baseline,
        "check" => Stage::Verify,
        "review" => Stage::Review,
        "validation" => Stage::Validate,
        "remediation" => Stage::Repair,
        // A worker turn in the starting phase repairs a failing start.
        _ if matches!(phase, Some(Phase::Fix | Phase::Baseline)) => Stage::Repair,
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
    repair_round: Option<i64>,
    repair_reason: Option<String>,
}

struct DeliveryVisit {
    stage: Stage,
    state: State,
    start: Option<i64>,
    end: Option<i64>,
}

struct DeliveryTiming {
    start: i64,
    last_try: i64,
}

#[derive(Default)]
struct Stages {
    last: Option<Stage>,
    delivery_timing: Option<DeliveryTiming>,
    delivery: Vec<DeliveryVisit>,
}

impl Stages {
    fn open(&self) -> Option<Stage> {
        self.delivery_timing.as_ref().and(self.last)
    }

    fn close_delivery(&mut self, state: State, at: Option<i64>) {
        if let Some(stage) = self.open() {
            self.delivery.push(DeliveryVisit {
                stage,
                state,
                start: self.delivery_timing.take().map(|timing| timing.start),
                end: at,
            });
        }
    }

    fn fail_delivery_for_repair(
        &mut self,
        db: &Connection,
        attempt: i64,
        reserve_id: i64,
        reserved_at: i64,
    ) -> Result<()> {
        if let Some(timing) = &self.delivery_timing {
            // Diagnosis has its own Repair visit. Earlier diagnoses can have extended
            // delivery, so use the first turn after the latest delivery try.
            let diagnosis_start: Option<i64> = db.query_row(
                "SELECT min(s.started_at_ms)
                 FROM attempt_steps s JOIN ai_sessions ai ON ai.id=s.session_id
                 WHERE s.attempt_id=?1 AND s.role='remediation'
                   AND ai.provider_scope LIKE ('%#' || ?5)
                   AND s.started_at_ms BETWEEN ?2 AND ?3
                   AND (s.workflow_event_id IS NULL OR s.workflow_event_id<?4)",
                params![
                    attempt,
                    timing.last_try,
                    reserved_at,
                    reserve_id,
                    SUPERVISOR_DIAGNOSIS_SCOPE
                ],
                |row| row.get(0),
            )?;
            self.close_delivery(State::Failed, Some(diagnosis_start.unwrap_or(reserved_at)));
        }
        Ok(())
    }

    fn enter(&mut self, stage: Stage, at: i64) {
        self.close_delivery(State::Interrupted, Some(at));
        self.last = Some(stage);
    }

    fn start_delivery_try(&mut self, stage: Stage, at: i64) {
        if self.last == Some(stage)
            && let Some(timing) = &mut self.delivery_timing
        {
            timing.last_try = at;
            return;
        }
        self.enter(stage, at);
        self.delivery_timing = Some(DeliveryTiming {
            start: at,
            last_try: at,
        });
    }

    fn pass_delivery(&mut self, stage: Stage, at: i64) {
        if self.open() == Some(stage) {
            self.close_delivery(State::Passed, Some(at));
        } else {
            self.enter(stage, at);
            self.delivery.push(DeliveryVisit {
                stage,
                state: State::Passed,
                start: None,
                end: Some(at),
            });
        }
    }

    fn receipt(&mut self, receipt: delivery::Stage, mode: Option<Delivery>, at: i64) {
        use delivery::Stage as D;
        match receipt {
            D::Checkpointing if !matches!(self.open(), Some(Stage::Push | Stage::Pr)) => {
                self.start_delivery_try(Stage::Commit, at);
            }
            D::Integrating if self.open() != Some(Stage::Sync) => {
                self.start_delivery_try(Stage::Sync, at);
            }
            D::Checkpointed if self.open() == Some(Stage::Commit) => {
                self.pass_delivery(Stage::Commit, at);
            }
            D::Pushed if self.open() != Some(Stage::Pr) => {
                self.pass_delivery(Stage::Push, at);
                if mode == Some(Delivery::Pr) {
                    self.start_delivery_try(Stage::Pr, at);
                }
            }
            D::PrReady => self.pass_delivery(Stage::Pr, at),
            _ => {}
        }
    }
}

struct Events {
    phase_events: Vec<PhaseEvent>,
    loops: Vec<Loop>,
    stages: Stages,
    prepared_at: Option<i64>,
    waits: Vec<(i64, i64)>,
    wait: Option<i64>,
    first_unknown_stop: Option<i64>,
}

fn events(
    db: &Connection,
    attempt: i64,
    mode: Option<Delivery>,
    repairs: &[RepairRound],
) -> Result<Events> {
    let mut phase_events = Vec::new();
    let mut loops = Vec::new();
    let mut stages = Stages::default();
    let mut prepared_at = None;
    let mut waits = Vec::new();
    let mut wait = None;
    let mut first_unknown_stop = None;
    let mut statement = db.prepare_cached(
        "SELECT id,occurred_at_ms,kind,message,workflow_key,level='warning' FROM events WHERE attempt_id=?1 AND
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
            r.get::<_, bool>(5)?,
        ))
    })? {
        let (id, at, kind, message, key, warning) = event?;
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
                if let Ok(index) = repairs.binary_search_by_key(&id, |repair| repair.event) {
                    let repair = &repairs[index];
                    loops.push(Loop {
                        from: Some(repair.stage),
                        to: Stage::Repair,
                        reason: repair.reason(),
                        at,
                        round: Some(repair.round),
                    });
                } else if (repair_transition || reserved_repair) && !event.why.is_empty() {
                    loops.push(Loop {
                        from: stages.last,
                        to: Stage::Repair,
                        reason: event.why.clone(),
                        at,
                        round: None,
                    });
                    if event.phase == Phase::Complete {
                        // Supervisor repair reserves its round without changing the saved
                        // phase. The next delivery intent starts a new visit.
                        stages.fail_delivery_for_repair(db, attempt, id, at)?;
                        stages.enter(Stage::Repair, at);
                    }
                }
                match event.phase {
                    Phase::Integrate => stages.receipt(delivery::Stage::Integrating, mode, at),
                    phase => {
                        if let Some(stage) = Stage::phase(phase) {
                            stages.enter(stage, at);
                        }
                    }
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
                    round: None,
                });
                if matches!(stages.open(), Some(Stage::Sync | Stage::Commit)) {
                    stages.close_delivery(State::Passed, Some(at));
                }
                stages.enter(Stage::Verify, at);
                phase_events.push(PhaseEvent {
                    id,
                    at,
                    pass: id,
                    phase: Phase::Check,
                    round: None,
                    why: String::new(),
                });
            }
            "workflow.delivery" => {
                if let Some(stage) = delivery::Stage::parse(&message) {
                    if stage == delivery::Stage::Work {
                        prepared_at.get_or_insert(at);
                    }
                    stages.receipt(stage, mode, at);
                }
            }
            "workflow.publish" => {
                // Publishing can be called again while a push or PR is still being
                // reconciled. Keep the open visit and record the new try in it.
                let stage = if stages.open() == Some(Stage::Pr) {
                    Stage::Pr
                } else {
                    Stage::Push
                };
                stages.start_delivery_try(stage, at);
            }
            "attempt.waiting" | "attempt.paused" => {
                if key.as_deref() == Some(ORPHANED_PAUSE)
                    || (kind == "attempt.paused" && warning && legacy_orphan_report(&message))
                {
                    // If the supervisor died during an existing wait, the stage
                    // already had a known boundary. Otherwise its duration is unknown.
                    stages.close_delivery(State::Interrupted, wait);
                    if wait.is_none() && prepared_at.is_none() {
                        first_unknown_stop.get_or_insert(at);
                    }
                }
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
        stages,
        prepared_at,
        waits,
        wait,
        first_unknown_stop,
    })
}

pub(super) fn read(
    db: &Connection,
    attempt: i64,
    repairs: &[RepairRound],
    last_call: Option<&direction::Recorded>,
) -> Result<Workflow> {
    let AttemptRow {
        state,
        start,
        end,
        phase,
        mode,
        delivery_stage,
        outcome,
        repair_round,
        repair_reason,
    } = db.query_row(
        "SELECT a.state,a.started_at_ms,a.finished_at_ms,p.phase,d.mode,d.stage,a.outcome,p.repair_round,nullif(p.why,'')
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
                repair_round: r.get(7)?,
                repair_reason: r.get(8)?,
            })
        },
    )?;
    let delivery = mode.as_deref().map(Delivery::of);
    let Events {
        phase_events,
        loops,
        mut stages,
        prepared_at,
        waits,
        wait,
        first_unknown_stop,
    } = events(db, attempt, delivery, repairs)?;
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
    let producer = producer.map(|visit| visit.stage);
    let proof = stages.open().or_else(|| {
        stages
            .delivery
            .last()
            .filter(|v| v.state == State::Interrupted && Some(v.stage) == stages.last)
            .map(|v| v.stage)
    });
    stages.close_delivery(State::Active, clock);
    let setup_end = prepared_at.or_else(|| {
        (delivery_stage != Some(delivery::Stage::Preparing))
            .then(|| {
                phase_events
                    .first()
                    .map(|p| p.at)
                    .or_else(|| visits.first().and_then(|v| v.at))
            })
            .flatten()
    });
    visits.extend(stages.delivery.into_iter().map(|record| {
        let time = record.start.zip(record.end).map(|(a, b)| elapsed(a, b));
        let mut visit = Visit::new(record.stage, record.state, time);
        visit.at = record.start.or(record.end);
        visit
    }));
    let setup_clock = match setup_end {
        Some(at) if first_unknown_stop.is_none_or(|stop| at <= stop) => Some(at),
        None if first_unknown_stop.is_none()
            && delivery_stage == Some(delivery::Stage::Preparing) =>
        {
            clock
        }
        _ => None,
    };
    let mut setup = Visit::new(
        Stage::Setup,
        if setup_end.is_some() || state == "succeeded" {
            State::Passed
        } else {
            State::Active
        },
        setup_clock.map(|at| elapsed(start, at)),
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
        if let Some(pr) = visits
            .iter_mut()
            .rfind(|v| v.stage == Stage::Pr)
            .filter(|v| !v.state.is_failure())
        {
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
        proof
            .or(stages.last.filter(|&stage| stage == Stage::Repair))
            .or(match delivery_stage {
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
    let review_summary = (phase == Some(Phase::Validate) && running)
        .then(|| review_summary(db, attempt))
        .transpose()?
        .flatten();
    Ok(Workflow {
        delivery,
        current: current.map(|stage| Current {
            stage,
            state: current_state,
        }),
        repair_round: repair_round
            .or_else(|| phase_events.last().and_then(|event| event.round))
            .unwrap_or(0),
        repair_reason,
        live_repair: repairs.iter().find(|repair| repair.active).cloned(),
        redirect: last_call
            .filter(|call| call.call == direction::Call::Redirect)
            .cloned(),
        review_summary,
        visits,
        loops,
    })
}

fn review_summary(db: &Connection, attempt: i64) -> Result<Option<String>> {
    let blockers = lenses::current_critical_findings(db, attempt)?;
    if blockers.len() > 1 {
        use std::fmt::Write as _;
        let mut text = String::new();
        let mut details = String::new();
        for blocker in &blockers {
            let lens = &blocker.lens;
            let finding = repair_round::finding_summary(&blocker.description);
            let summary = blocker
                .repair_summary
                .as_deref()
                .filter(|_| blocker.critical_in_lens == 1)
                .map(repair_round::without_summary_notices)
                .filter(|text| !text.is_empty());
            let summary_name = summary.and_then(repair_round::finding_summary);
            let fits_name = |name: &&str| name.chars().count() <= 64;
            let name = finding
                .as_deref()
                .filter(fits_name)
                .or_else(|| summary_name.as_deref().filter(fits_name));
            let (out, wording) = match name {
                Some(name) => (&mut text, name),
                None => (
                    &mut details,
                    summary
                        .or(finding.as_deref())
                        .unwrap_or("Finding details are in the log."),
                ),
            };
            let _ = write!(out, " {lens} · {wording}");
            if !repair_round::ends_with_sentence_punctuation(wording) {
                out.push('.');
            }
        }
        text.push_str(&details);
        return Ok(Some(format!(
            "Review found {} blockers · awaiting validation\n{}",
            blockers.len(),
            text.trim_start()
        )));
    }
    let message = if let Some(blocker) = blockers.into_iter().next() {
        blocker
            .repair_summary
            .as_deref()
            .map(repair_round::without_summary_notices)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .or_else(|| repair_round::finding_summary(&blocker.description))
    } else {
        let review = db
            .prepare_cached(
                "SELECT id,repair_summary FROM attempt_steps
                 WHERE id=(SELECT id FROM attempt_steps WHERE attempt_id=?1 AND role='review'
                           ORDER BY ordinal DESC LIMIT 1) AND state='changes_requested'",
            )?
            .query_row([attempt], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .optional()?;
        let Some((step, summary)) = review else {
            return Ok(None);
        };
        match summary
            .as_deref()
            .map(repair_round::without_summary_notices)
            .filter(|text| !text.is_empty())
        {
            Some(summary) => Some(summary.to_owned()),
            None => saved_review_summary(db, attempt, step)?,
        }
    };
    Ok(Some(match message {
        Some(summary) => format!("Review · awaiting validation · {summary}"),
        None => repair_round::unavailable(Stage::Review, None, false),
    }))
}

/// Older ordinary reviews kept the verdict in progress evidence without saving a display summary.
fn saved_review_summary(db: &Connection, attempt: i64, step: i64) -> Result<Option<String>> {
    let evidence: Option<String> = db
        .prepare_cached("SELECT evidence FROM attempt_progress WHERE attempt_id=?1")?
        .query_row([attempt], |row| row.get(0))
        .optional()?;
    let verdict = evidence.and_then(|evidence| {
        let (_, report) = evidence.rsplit_once(BLOCKING_REVIEW_HEADER)?;
        let verdict: serde_json::Value = serde_json::from_str(report.lines().next()?).ok()?;
        if verdict["role"] != "review"
            || verdict["attempt_id"] != attempt
            || verdict["step_id"] != step
        {
            return None;
        }
        Some(verdict)
    });
    let Some(verdict) = verdict else {
        return Ok(None);
    };
    Ok(repair_round::CheckFraming::for_verdict(db, attempt, step)?
        .recorded_verdict_summary(&verdict))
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
            let report: Option<String> = r.get(7)?;
            let legacy_orphan =
                state == State::Interrupted && report.as_deref().is_some_and(legacy_orphan_report);
            let elapsed = (reused.is_none() && !legacy_orphan)
                .then(|| {
                    end.or(clock.filter(|_| state == State::Active))
                        .filter(|&end| end >= start)
                        .map(|end| end - start)
                })
                .flatten();
            let mut visit = Visit::new(step_stage(&role, phase), state, elapsed);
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
                visit.trigger = report.and_then(|s| s.lines().next().map(str::to_owned));
            }
            Ok(visit)
        })?
        .collect::<rusqlite::Result<_>>()?)
}
