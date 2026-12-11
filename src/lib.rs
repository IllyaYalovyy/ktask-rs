/// User-facing product name; instance names stay `ktask`/`ktask-dev` for paths.
pub const PRODUCT: &str = "ktask RS";
/// A diagnostic line on stderr. Unlike `eprintln!` it never panics: a closed or full error
/// stream (a detached runner's launcher is gone, a pipe reader exited) loses the line only.
macro_rules! note {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

mod actions;
mod app;
pub mod application;
mod backend;
mod cache_ui;
mod category_ui;
mod cli;
pub(crate) mod clock;
mod config_browser;
mod configuration_ui;
mod demo;
mod dialog;
mod discussion_ui;
mod evidence_path;
mod forms;
pub mod instance;
mod lens_ui;
mod limits_ui;
mod mock;
mod persistent;
pub use persistent::REFRESH_INTERVAL;
mod presentation;
mod profile_ui;
mod project_view;
mod projection;
mod projects;
mod readiness;
pub(crate) mod resource;
pub mod runner;
pub mod scratch;
mod selection;
mod settings_ui;
mod startup;
mod stats_ui;
pub mod storage;
mod sync;
mod ui;

use std::io;

use ratatui::crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyEventKind, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
};

pub fn launch(instance: instance::Instance) -> std::process::ExitCode {
    if std::env::args_os().nth(1).is_some_and(|a| a == "__logger") {
        let Some(path) = std::env::args_os().nth(2) else {
            return std::process::ExitCode::FAILURE;
        };
        return match runner::rotate_log(
            std::io::stdin(),
            std::path::Path::new(&path),
            resource::limit("KTASK_RUNNER_LOG_BYTES", 8 * 1024 * 1024),
        ) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(_) => std::process::ExitCode::FAILURE,
        };
    }
    if std::env::args_os().nth(1).is_some_and(|a| a == "__worker") {
        return match runner::process::worker(instance) {
            Ok(runner::process::WorkerResult::Delivered) => std::process::ExitCode::SUCCESS,
            Ok(runner::process::WorkerResult::ResourceUndelivered(resource)) => {
                std::process::ExitCode::from(resource.exit_code())
            }
            Err(storage::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::BrokenPipe
                ) =>
            {
                // A stalled output pipe cannot carry a fallback diagnostic.
                std::process::ExitCode::FAILURE
            }
            Err(error) => {
                // The supervisor re-raises this as a conflict; send the bare message once.
                let message = match error {
                    storage::Error::Conflict(message) => message,
                    other => other.to_string(),
                };
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stdout(),
                    "{}",
                    serde_json::to_string(&runner::process::Message::Error(message))
                        .expect("error JSON")
                );
                std::process::ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == "__dependency_probe")
    {
        use application::dependency::{LocalProbe, probe_capability, probe_executable};
        let mut args = std::env::args().skip(2);
        let (Some(kind), Some(item)) = (args.next(), args.next()) else {
            return std::process::ExitCode::FAILURE;
        };
        return match LocalProbe::for_kind(&kind) {
            Some(LocalProbe::Executable) => probe_executable(&item),
            Some(LocalProbe::Capability) => {
                use std::io::Write as _;
                let _ = writeln!(std::io::stdout(), "{}", probe_capability(&item));
                std::process::ExitCode::SUCCESS
            }
            None => std::process::ExitCode::FAILURE,
        };
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == "__observer")
    {
        return runner::observer::main(instance);
    }
    cli::launch(instance)
}

/// The project the TUI opens, and the start folder when that is not it. A registered
/// folder, an explicit choice and the first project of an instance open as themselves.
/// Any other folder opens the first project that still exists, on the Projects screen,
/// which offers to add the folder: starting elsewhere never registers a project by itself.
fn startup_project(
    db: storage::Database,
    root: &std::path::Path,
    project_name: Option<&str>,
    explicit: bool,
) -> storage::Result<(application::Service, Option<std::path::PathBuf>)> {
    use application::Service;
    if explicit {
        return Ok((Service::open(db, root, project_name)?, None));
    }
    Service::prepare_instance(&db)?;
    let root = root.canonicalize()?;
    if let Some((id, name)) = Service::project_at(db.connection(), &root)? {
        return Ok((Service::registered(db, id, name)?, None));
    }
    let other = application::overview::projects(&db)?
        .into_iter()
        .find(|project| project.root.is_dir());
    Ok(match other {
        Some(project) => (
            Service::registered(db, project.id, project.name)?,
            Some(root),
        ),
        None => (Service::open(db, &root, project_name)?, None),
    })
}

pub(crate) fn launch_tui(
    instance: instance::Instance,
    root: &std::path::Path,
    project_name: Option<&str>,
    explicit: bool,
    demo: bool,
) -> io::Result<()> {
    let started = std::time::Instant::now();
    let mut session = None;
    let mut scratch = None;
    let mut worker_reclaim = None;
    let result = terminal_session(|terminal| {
        if !demo {
            draw_frame(terminal, |frame| {
                ui::draw_loading(frame, instance, startup::OPENING, false)
            })?;
        }
        let first_frame = started.elapsed();
        let registering = std::time::Instant::now();
        let paths = instance.paths()?;
        let registered = session.insert(instance::Session::register(&paths)?);
        let registration = registering.elapsed();
        let preparing = std::time::Instant::now();
        scratch = Some(scratch::Scratch::new_in_background(
            &paths.cache.join("scratch"),
        )?);
        let (app, pending, progress) = if demo {
            (app::App::demo(instance), None, None)
        } else {
            let progress = startup::Progress::new(&paths.state, started);
            progress.record("First loading frame", first_frame, "finished");
            progress.record("Registering terminal session", registration, "finished");
            progress.record("Preparing scratch", preparing.elapsed(), "finished");
            let work_paths = paths.clone();
            let work_progress = progress.clone();
            let root = root.to_owned();
            let project_name = project_name.map(str::to_owned);
            let worker = std::thread::spawn(move || {
                let db = storage::Database::open_for_startup(&work_paths, &work_progress)?;
                work_progress.step("Selecting project");
                let (service, unregistered) =
                    startup_project(db, &root, project_name.as_deref(), explicit)?;
                work_progress.step("Starting instance observer");
                if service.instance_needs_observer().unwrap_or(false) {
                    runner::observer::ensure(&work_paths);
                }
                app::App::persistent(instance, &work_paths, service, unregistered, &work_progress)
                    .map_err(|error| io::Error::other(error).into())
            });
            let loaded = startup::wait_for_app(terminal, instance, registered, &progress, worker);
            match loaded {
                Ok(Some((app, pending))) => (app, pending, Some(progress)),
                Ok(None) => {
                    // The executable exits after restoring the terminal. Dropping the startup
                    // handle lets it quit even if the worker is in an uninterruptible call.
                    // Uncommitted SQLite work is rolled back and the next launch retries.
                    progress.finish("cancelled");
                    return Ok(());
                }
                Err(error) => {
                    progress.finish("failed");
                    return Err(error);
                }
            }
        };
        let workers = paths.cache.join("workers");
        worker_reclaim = Some(std::thread::spawn(move || {
            scratch::Scratch::reclaim(&workers)
        }));
        run(terminal, app, registered, progress, pending)
    });
    let worker_cleanup = worker_reclaim.map_or(Ok(0), |worker| {
        worker
            .join()
            .map_err(|_| io::Error::other("worker scratch reclamation panicked"))?
    });
    let scratch_cleanup = scratch.map_or(Ok(()), scratch::Scratch::close);
    let session_cleanup = session.map_or(Ok(()), instance::Session::close);
    result
        .and(worker_cleanup)
        .and(scratch_cleanup)
        .and(session_cleanup)
}

fn terminal_session(
    run: impl FnOnce(&mut ratatui::DefaultTerminal) -> io::Result<()>,
) -> io::Result<()> {
    let mut terminal = ratatui::try_init()?;
    let mut input_restore = RestoreInput {
        keyboard_pushed: false,
    };
    let setup = execute!(
        terminal.backend_mut(),
        EnableBracketedPaste,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    input_restore.keyboard_pushed = setup.is_ok();
    let result = setup.and_then(|_| run(&mut terminal));
    let mouse_restored = execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        DisableBracketedPaste
    );
    let keyboard_restored = if input_restore.keyboard_pushed {
        let restored = execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags);
        if restored.is_ok() {
            input_restore.keyboard_pushed = false;
        }
        restored
    } else {
        Ok(())
    };
    ratatui::restore();
    result.and(mouse_restored).and(keyboard_restored)
}

struct RestoreInput {
    keyboard_pushed: bool,
}
impl Drop for RestoreInput {
    fn drop(&mut self) {
        // Also runs during unwinding; ratatui's panic hook restores raw/alternate mode.
        let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        if self.keyboard_pushed {
            let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        }
    }
}

fn run(
    terminal: &mut ratatui::DefaultTerminal,
    mut app: app::App,
    session: &instance::Session,
    mut startup: Option<startup::Progress>,
    mut pending: Option<sync::Request>,
) -> io::Result<()> {
    let mut captured = startup.is_some();
    let synchronised = sync::enabled();
    // The request whose answer follows the next frame.
    let mut answer: Option<String> = None;
    loop {
        if captured != app.mouse_enabled {
            if app.mouse_enabled {
                execute!(terminal.backend_mut(), EnableMouseCapture)?;
            } else {
                execute!(terminal.backend_mut(), DisableMouseCapture)?;
            }
            captured = app.mouse_enabled;
        }
        if let Some(progress) = &startup {
            progress.step("Drawing first data frame");
        }
        let drawn = draw_frame(terminal, |frame| ui::draw(frame, &mut app));
        if let Some(progress) = startup.take() {
            progress.finish(if drawn.is_ok() { "finished" } else { "failed" });
        }
        let drawn_size = drawn?;
        if let Some(request) = pending.take() {
            app.synchronise(request.time);
            answer = Some(request.id);
            continue;
        }
        if let Some(copy) = app.copy_pending.take() {
            let encoded = selection::base64(copy.as_bytes());
            use std::io::Write;
            terminal
                .backend_mut()
                .write_all(format!("\x1b]52;c;{encoded}\x07").as_bytes())?;
            terminal.backend_mut().flush()?;
        }
        if let Some(id) = answer.take() {
            answer_sync(terminal, &id, drawn_size)?;
        }
        loop {
            let has_event = event::poll(std::time::Duration::from_millis(40))?;
            if session.close_requested()? {
                return Ok(());
            }
            if has_event {
                let fits = ui::fits(terminal.size()?);
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => app.key(key, fits),
                    Event::Mouse(mouse) if mouse.kind == event::MouseEventKind::Moved => {
                        // Hover does not change the UI, but must not starve live
                        // state refresh or resize handling during continuous motion.
                        if (!synchronised && app.tick()) || terminal.size()? != drawn_size {
                            break;
                        }
                        continue;
                    }
                    Event::Mouse(mouse) => app.mouse(mouse, fits),
                    Event::Paste(text) => {
                        match synchronised.then(|| sync::request(&text)).flatten() {
                            Some(request) => {
                                app.synchronise(request.time);
                                answer = Some(request.id);
                            }
                            None => app.paste(&text, fits),
                        }
                    }
                    _ => {}
                }
                break;
            }
            // Resize notifications can be lost (e.g. a sandbox blocks the signal wakeup).
            if (!synchronised && app.tick()) || terminal.size()? != drawn_size {
                break;
            }
        }
        if app.quit {
            return Ok(());
        }
        // A synchronised UI reads and advances only when asked, so that nothing on the
        // screen moves between a request's answer and the input that follows it.
        if !synchronised {
            app.tick();
        }
    }
}

fn draw_frame(
    terminal: &mut ratatui::DefaultTerminal,
    draw: impl FnOnce(&mut ratatui::Frame),
) -> io::Result<ratatui::layout::Size> {
    execute!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let drawn = terminal.draw(draw).map(|frame| frame.area.as_size());
    execute!(terminal.backend_mut(), EndSynchronizedUpdate)?;
    drawn
}

fn answer_sync(
    terminal: &mut ratatui::DefaultTerminal,
    id: &str,
    size: ratatui::layout::Size,
) -> io::Result<()> {
    use std::io::Write;
    terminal
        .backend_mut()
        .write_all(sync::acknowledgement(id, (size.width, size.height)).as_bytes())?;
    terminal.backend_mut().flush()
}
