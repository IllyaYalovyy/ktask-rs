//! Automatic retries of operational failures within the same attempt, and the waits that
//! precede them. Pause, Stop and the task's time limit end every wait.
use super::{Context, Outcome, context::interrupted};
use crate::{
    application::{Service, execution::Run, now_ms},
    storage::Result,
};
use std::{
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

/// How many times an operational failure is retried before its outcome stands.
const RETRIES: u32 = 2;

/// How a bounded retry is announced: what failed, and what the retry keeps.
#[derive(Clone, Copy)]
pub(super) struct Notice {
    pub(super) failed: &'static str,
    pub(super) retained: &'static str,
}

/// Runs `once` until it ends with an outcome that is not `retryable`, retrying at most
/// [`RETRIES`] times after an announced, exponentially growing backoff. An interruption
/// during the backoff is the result.
pub(super) fn bounded<'a>(
    service: &mut Service,
    run: &Run,
    ctx: &mut Context<'a>,
    notice: Notice,
    retryable: impl Fn(&Outcome) -> bool,
    mut once: impl FnMut(&mut Service, &mut Context<'a>) -> Result<Outcome>,
) -> Result<Outcome> {
    let mut retry = 0;
    loop {
        let outcome = once(service, ctx)?;
        if retry == RETRIES || !retryable(&outcome) {
            return Ok(outcome);
        }
        // The wait is counted from before its announcement: whoever reads the announcement
        // sees a wait whose end is already fixed.
        let backoff = Backoff::start(ctx, retry);
        service.note(
            run,
            &format!(
                "{} · automatic retry {}/{RETRIES} after {}s · {}; Pause cancels",
                notice.failed,
                retry + 1,
                1 << retry,
                notice.retained,
            ),
        )?;
        if let Some(outcome) = backoff.wait(service, run, ctx)? {
            return Ok(outcome);
        }
        retry += 1;
    }
}

/// Waits 2^`retry` seconds of active time. Some outcome when Pause, Stop or the time
/// limit ended the wait first.
pub(super) fn operational_backoff(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    retry: u32,
) -> Result<Option<Outcome>> {
    Backoff::start(ctx, retry).wait(service, run, ctx)
}

/// Announces `notice`, then waits like [`operational_backoff`]. The wait is counted from
/// before its announcement, as in [`bounded`].
pub(super) fn announced_backoff(
    service: &Service,
    run: &Run,
    ctx: &Context<'_>,
    retry: u32,
    notice: &str,
) -> Result<Option<Outcome>> {
    let backoff = Backoff::start(ctx, retry);
    service.note(run, notice)?;
    backoff.wait(service, run, ctx)
}

/// A wait of 2^`retry` seconds of active time, counted from its start.
struct Backoff {
    until: Instant,
    /// The end on the attempt's fixture clock, when the attempt has one.
    fixture_until: Option<i64>,
}

impl Backoff {
    fn start(ctx: &Context<'_>, retry: u32) -> Self {
        let delay = Duration::from_secs(1 << retry);
        Self {
            until: Instant::now() + delay,
            fixture_until: ctx.fixture_ms().map(|now| now + delay.as_millis() as i64),
        }
    }

    /// Some outcome when Pause, Stop or the time limit ended the wait first.
    fn wait(self, service: &Service, run: &Run, ctx: &Context<'_>) -> Result<Option<Outcome>> {
        loop {
            if ctx.interrupted(service, run)? {
                ctx.persist_active_time(service, run)?;
                return Ok(Some(Outcome::Paused));
            }
            if let Some(outcome) = ctx.deadline_outcome(run) {
                ctx.persist_active_time(service, run)?;
                return Ok(Some(outcome));
            }
            let elapsed = self
                .fixture_until
                .and_then(|until| ctx.fixture_ms().map(|now| now >= until))
                .unwrap_or_else(|| Instant::now() >= self.until);
            if elapsed {
                ctx.persist_active_time(service, run)?;
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// How often a rate-limit wait looks at the database; Pause, Stop and resume-now take
/// effect within one interval.
const LIMIT_WAIT_POLL: Duration = Duration::from_millis(500);

/// Idle until the provider limit holding `run` ends: true when the attempt may resume,
/// false when paused, stopped or the task is no longer current. A poll reads only the
/// control cursor, the current task id and its resume time.
pub fn wait_for_limit_reset(
    service: &Service,
    run: &Run,
    cursor: i64,
    stop: &AtomicBool,
) -> Result<bool> {
    wait_for_limit_reset_on(service, run, cursor, stop, now_ms, std::thread::sleep)
}

/// [`wait_for_limit_reset`] on a given clock: `now` reads it in milliseconds and `sleep`
/// lets it pass. A test steps its own clock instead of waiting.
pub fn wait_for_limit_reset_on(
    service: &Service,
    run: &Run,
    cursor: i64,
    stop: &AtomicBool,
    now: impl Fn() -> i64,
    mut sleep: impl FnMut(Duration),
) -> Result<bool> {
    service.note(run,"Automatic rate-limit backoff; Pause stops the scheduler without discarding the wait or session")?;
    loop {
        if interrupted(service, run, stop, cursor)? {
            service.output(
                run,
                "system",
                "Automatic continuation stopped; resume eligibility is retained",
            )?;
            return Ok(false);
        }
        let Some((task, resume_at_ms)) = service.limit_wait()? else {
            return Ok(false);
        };
        if task != run.task {
            return Ok(false);
        }
        let remaining = resume_at_ms.map(|at| at.saturating_sub(now()));
        match remaining {
            Some(ms) if ms <= 0 => return Ok(true),
            Some(ms) => sleep(LIMIT_WAIT_POLL.min(Duration::from_millis(ms as u64))),
            None => sleep(LIMIT_WAIT_POLL),
        }
    }
}
