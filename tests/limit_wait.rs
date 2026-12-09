//! A provider rate-limit wait idles on a few tiny queries instead of reloading the task.
//! Its own test binary: the read measurement is the process's I/O counter, so nothing else
//! may run beside it.
#[allow(dead_code)]
mod support;

use ktask_rs_mk3::application::execution::Run;
use ktask_rs_mk3::application::{Definition, Kind, ModelConfig, Service, VersionedTask};
use ktask_rs_mk3::runner::wait_for_limit_reset_on;
use ktask_rs_mk3::storage::{Database, Result as StorageResult};
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use support::Result;

/// The read measurement counts the whole process, so these tests take turns.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
/// The wait's clock starts here, in milliseconds, and passes only as the wait sleeps.
const START_MS: i64 = 1_800_000_000_000;
static STATEMENTS: AtomicUsize = AtomicUsize::new(0);

fn count(event: TraceEvent<'_>) {
    if matches!(event, TraceEvent::Stmt(..)) {
        STATEMENTS.fetch_add(1, Ordering::Relaxed);
    }
}

fn bytes_read() -> u64 {
    std::fs::read_to_string("/proc/self/io")
        .expect("io counters")
        .lines()
        .find_map(|line| line.strip_prefix("rchar: "))
        .expect("rchar")
        .trim()
        .parse()
        .expect("number")
}

fn definition() -> Definition {
    Definition {
        title: "Rate limited".into(),
        goal: "Wait for the provider".into(),
        criteria: vec!["Resumes".into()],
        kind: Kind::Ai,
        category: None,
        lenses: None,
        models: std::array::from_fn(|role| {
            Some(ModelConfig {
                provider: "codex".into(),
                model: format!("fixture-{role}"),
                effort: None,
            })
        }),
        attempt_limit: Some(5),
        timeout_ms: Some(600_000),
        stage_timeout_ms: None,
        check_runs: 1,
    }
}

/// A task with three attempts of 2,000 output rows each, the last waiting for the provider
/// until `resume_in_ms` from now.
fn waiting(db: Database, root: &Path, resume_in_ms: u64) -> Result<(Service, Run)> {
    let mut service = Service::open(db, root, None)?;
    let id = service.create(&[definition()], None, true)?[0];
    let mut last = None;
    for attempt in 1..=3 {
        let version = service.current_task()?.expect("current task").version;
        let run = service.begin_run(
            VersionedTask { id, version },
            &format!("attempt-{attempt}"),
            "base",
            true,
        )?;
        let rows: Vec<_> = (0..2000)
            .map(|n| {
                (
                    "stdout".to_string(),
                    format!("output line {n} {}", "x".repeat(150)),
                )
            })
            .collect();
        service.output_rows(&run, &rows)?;
        if attempt < 3 {
            service.finish_run(&run, "failed", Some("agent"), "failed", None)?;
        }
        last = Some(run);
    }
    let run = last.expect("three attempts");
    service.rate_wait(&run, None)?;
    Database::open_in(&root.join("state"))?
        .connection()
        .execute(
            "UPDATE attempts SET resume_at_ms = ?2 WHERE id = ?1",
            rusqlite::params![run.attempt, START_MS + resume_in_ms as i64],
        )?;
    Ok((service, run))
}

#[test]
fn rate_limit_wait_reads_a_few_small_rows_instead_of_reloading_the_task() -> Result {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = support::sandbox()?;
    let root = scratch.path().canonicalize()?;
    let mut db = Database::open_in(&root.join("state"))?;
    // Read every page from the file, as when another process keeps changing the database.
    db.connection().pragma_update(None, "cache_size", 0)?;
    db.connection_mut()
        .trace_v2(TraceEventCodes::SQLITE_TRACE_STMT, Some(count))?;
    let (mut service, run) = waiting(db, &root, 5_000)?;
    let cursor = service.control_cursor(&run)?;

    // What every 100 ms poll cost before: the whole task, 3 x 2,000 output rows included.
    let (queries, read) = (STATEMENTS.load(Ordering::Relaxed), bytes_read());
    assert_eq!(service.current_task()?.expect("task").attempts.len(), 3);
    let (reload_queries, reload) = (
        STATEMENTS.load(Ordering::Relaxed) - queries,
        bytes_read() - read,
    );
    assert!(reload > 1_000_000, "one reload read only {reload} bytes");

    let (queries, read) = (STATEMENTS.load(Ordering::Relaxed), bytes_read());
    let clock = Cell::new(START_MS);
    assert!(wait_for_limit_reset_on(
        &service,
        &run,
        cursor,
        &AtomicBool::new(false),
        || clock.get(),
        |delay| clock.set(clock.get() + delay.as_millis() as i64),
    )?);
    let (queries, read) = (
        STATEMENTS.load(Ordering::Relaxed) - queries,
        bytes_read() - read,
    );
    assert_eq!(
        clock.get(),
        START_MS + 5_000,
        "the wait lasts until the reset"
    );
    // The notice (about ten statements), then a cursor read and a task read per half second.
    // That task read includes one page to pass over tasks that asked the owner.
    assert!(queries <= 40, "{queries} queries");
    assert!(read < 550_000, "{read} bytes read; a reload reads {reload}");
    eprintln!(
        "5 s wait: {queries} statements, {read} bytes; one task reload: {reload_queries} statements, {reload} bytes"
    );
    Ok(())
}

/// Issue the control after the first reset-time read, then count reset-time reads on
/// subsequent polls. SQLite profiles the completed statement after it has read the old reset.
fn interrupted_by(
    interrupt: impl FnOnce(&mut Service, VersionedTask, &AtomicBool) -> StorageResult<()>
    + Send
    + 'static,
) -> Result<(bool, usize)> {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = support::sandbox()?;
    let root = scratch.path().canonicalize()?;
    let state = root.join("state");
    let (mut owner, run) = waiting(Database::open_in(&state)?, &root, 60_000)?;
    let task = owner.current_task()?.expect("waiting task");
    let target = VersionedTask {
        id: task.id,
        version: task.version,
    };
    let cursor = owner.control_cursor(&run)?;
    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let (sent, issued) = mpsc::channel();
    let mut interrupt = Some(interrupt);
    let mut db = Database::open_in(&state)?;
    db.connection_mut().trace_v2(
        TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some({
            let stop = Arc::clone(&stop);
            let reads = Arc::clone(&reads);
            move |event: TraceEvent<'_>| {
                if let TraceEvent::Profile(statement, _) = event
                    && statement
                        .sql()
                        .starts_with("SELECT id, resume_at_ms FROM current_tasks")
                {
                    if reads.fetch_add(1, Ordering::Relaxed) >= 2 {
                        // All three controls should have taken effect before a third read.
                        // Stop here so regressions needn't wait for the provider reset.
                        stop.store(true, Ordering::Relaxed);
                    }
                    if let Some(interrupt) = interrupt.take() {
                        let result = interrupt(&mut owner, target, &stop);
                        if result.is_err() {
                            stop.store(true, Ordering::Relaxed);
                        }
                        let _ = sent.send(result);
                    }
                }
            }
        }),
    )?;
    let service = Service::open(db, &root, None)?;
    let clock = Cell::new(START_MS);
    let resumed = wait_for_limit_reset_on(
        &service,
        &run,
        cursor,
        &stop,
        || clock.get(),
        |delay| clock.set(clock.get() + delay.as_millis() as i64),
    )?;
    issued
        .try_recv()
        .expect("the wait must poll before the control is issued")?;
    Ok((resumed, reads.load(Ordering::Relaxed) - 1))
}

#[test]
fn stop_interrupts_the_wait_on_the_next_poll() -> Result {
    let (resumed, reads) = interrupted_by(|_, _, stop| {
        stop.store(true, Ordering::Relaxed);
        Ok(())
    })?;
    assert!(!resumed);
    assert_eq!(
        reads, 0,
        "Stop should interrupt before another reset-time read"
    );
    Ok(())
}

#[test]
fn pause_interrupts_the_wait_on_the_next_poll() -> Result {
    let (resumed, reads) = interrupted_by(|owner, target, _| owner.request_pause(target))?;
    assert!(!resumed);
    assert_eq!(
        reads, 0,
        "Pause should interrupt before another reset-time read"
    );
    Ok(())
}

#[test]
fn resume_now_ends_the_wait_on_the_next_poll() -> Result {
    let (resumed, reads) = interrupted_by(|owner, _, _| owner.end_limit_wait())?;
    assert!(resumed);
    assert_eq!(reads, 1, "Resume Now should use the next reset-time read");
    Ok(())
}
