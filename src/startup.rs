//! Progress shared by the terminal and the workspace it is opening.
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use ratatui::{
    DefaultTerminal,
    crossterm::{
        event::{
            self, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton,
            MouseEventKind,
        },
        execute,
    },
    layout::Position,
};
use rusqlite::{
    Connection,
    trace::{TraceEvent, TraceEventCodes},
};

use crate::{
    app::App,
    instance::{Instance, Session},
    storage, sync, ui,
};

pub(crate) const OPENING: &str = "Opening database";
pub(crate) const WAITING: &str = "Waiting for another ktask process";
const RETRY: Duration = Duration::from_millis(25);

#[derive(Clone)]
pub(crate) struct Progress(Arc<Launch>);

struct Launch {
    log: Option<File>,
    started: Instant,
    state: Mutex<State>,
}

struct State {
    step: &'static str,
    since: Instant,
    waiting: Option<Instant>,
    finished: bool,
}

impl Progress {
    pub(crate) fn new(state: &Path, started: Instant) -> Self {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(state.join("tui-startup.log"))
            .map_err(|error| note!("Cannot open TUI startup log: {error}"))
            .ok();
        Self(Arc::new(Launch {
            log,
            started,
            state: Mutex::new(State {
                step: OPENING,
                since: Instant::now(),
                waiting: None,
                finished: false,
            }),
        }))
    }

    pub(crate) fn step(&self, next: &'static str) {
        self.transition(Some(next), "finished");
    }

    pub(crate) fn finish(&self, outcome: &str) {
        self.transition(None, outcome);
    }

    fn transition(&self, next: Option<&'static str>, outcome: &str) {
        let now = Instant::now();
        let (step, since, waiting) = {
            let mut state = self.0.state.lock().unwrap();
            if state.finished {
                return;
            }
            let previous = (state.step, state.since, state.waiting.take());
            if let Some(next) = next {
                state.step = next;
                state.since = now;
            } else {
                state.finished = true;
            }
            previous
        };
        if let Some(waiting) = waiting {
            self.record(WAITING, now - waiting, step);
        }
        self.record(step, now - since, outcome);
        if next.is_none() {
            self.record("Launch total", now - self.0.started, outcome);
        }
    }

    pub(crate) fn record(&self, step: &str, elapsed: Duration, outcome: &str) {
        if let Some(mut log) = self.0.log.as_ref() {
            let line = format!(
                "{} pid={} {step}: {:.3} ms ({outcome})\n",
                crate::application::now_ms(),
                std::process::id(),
                elapsed.as_secs_f64() * 1000.0,
            );
            if let Err(error) = log.write_all(line.as_bytes()) {
                note!("Cannot write TUI startup log: {error}");
            }
        }
    }

    pub(crate) fn status(&self) -> (&'static str, bool) {
        let state = self.0.state.lock().unwrap();
        (state.step, state.waiting.is_some())
    }

    pub(crate) fn wait(&self, started: Instant, timeout: Duration) -> bool {
        let remaining = timeout.saturating_sub(started.elapsed());
        {
            let mut state = self.0.state.lock().unwrap();
            if state.finished || remaining.is_zero() {
                return false;
            }
            state.waiting.get_or_insert(started);
        }
        std::thread::sleep(RETRY.min(remaining));
        !self.0.state.lock().unwrap().finished
    }

    pub(crate) fn end_wait(&self) {
        let (step, waiting) = {
            let mut state = self.0.state.lock().unwrap();
            (state.step, state.waiting.take())
        };
        if let Some(waiting) = waiting {
            self.record(WAITING, waiting.elapsed(), step);
        }
    }

    pub(crate) fn watch(&self, connection: &mut Connection, timeout: Duration) -> io::Result<()> {
        let progress = self.clone();
        let mut started = Instant::now();
        connection
            .busy_handler(Some(move |retries| {
                if retries == 0 {
                    progress.end_wait();
                    started = Instant::now();
                }
                progress.wait(started, timeout)
            }))
            .map_err(io::Error::other)?;
        // A statement with too few opcodes for the progress callback still ends its wait.
        let progress = self.clone();
        connection
            .trace_v2(
                TraceEventCodes::SQLITE_TRACE_PROFILE,
                Some(move |_: TraceEvent<'_>| {
                    progress.end_wait();
                }),
            )
            .map_err(io::Error::other)?;
        let progress = self.clone();
        connection
            .progress_handler(
                1000,
                Some(move || {
                    progress.end_wait();
                    progress.0.state.lock().unwrap().finished
                }),
            )
            .map_err(io::Error::other)
    }
}

pub(crate) fn wait_for_app(
    terminal: &mut DefaultTerminal,
    instance: Instance,
    session: &Session,
    progress: &Progress,
    worker: JoinHandle<storage::Result<App>>,
) -> io::Result<Option<(App, Option<sync::Request>)>> {
    execute!(terminal.backend_mut(), EnableMouseCapture)?;
    let mut shown = (OPENING, false);
    let mut size = terminal.size()?;
    let mut pending = None;
    let synchronised = sync::enabled();
    loop {
        let status = progress.status();
        if status != shown || terminal.size()? != size {
            size = crate::draw_frame(terminal, |frame| {
                ui::draw_loading(frame, instance, status.0, status.1);
            })?;
            shown = status;
        }
        if session.close_requested()? {
            return Ok(None);
        }
        let ready = worker.is_finished();
        // Crossterm's tty source skips reading the device for a zero timeout.
        if !event::poll(if ready {
            Duration::from_millis(1)
        } else {
            RETRY
        })? {
            if ready {
                let app = worker
                    .join()
                    .map_err(|_| io::Error::other("TUI startup panicked"))?
                    .map_err(io::Error::other)?;
                return Ok(Some((app, pending)));
            }
            continue;
        }
        // Drain input while this is the only screen the user has seen. A test request
        // for the workspace is answered after its first frame, using the usual sync.
        match event::read()? {
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && (key.code == KeyCode::Char('q')
                        || (key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL))) =>
            {
                return Ok(None);
            }
            Event::Mouse(mouse)
                if mouse.kind == MouseEventKind::Up(MouseButton::Left)
                    && ui::loading_quit(ratatui::layout::Rect::new(
                        0,
                        0,
                        size.width,
                        size.height,
                    ))
                    .contains(Position::new(mouse.column, mouse.row)) =>
            {
                return Ok(None);
            }
            Event::Paste(text) if synchronised => {
                if let Some(request) = sync::request(&text) {
                    if request.loading {
                        crate::answer_sync(terminal, &request.id, size)?;
                    } else {
                        pending = Some(request);
                    }
                }
            }
            _ => {}
        }
    }
}
