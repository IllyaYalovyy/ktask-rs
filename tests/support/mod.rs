pub mod gate;
pub mod golden;
pub mod normalise;
mod screens;
#[allow(unused_imports)] // not every test binary records screens
pub use screens::{accepted, record};

use std::{
    io::{Read, Write},
    path::Path,
    process::Stdio,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use ktask_rs_mk3::scratch::Scratch;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use unicode_width::UnicodeWidthChar;

pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
/// How long a test waits for something it expects. A wait ends as soon as the condition
/// holds, so this only turns a hang into a failure. It must never bound how fast work runs:
/// the suite runs tests in parallel on a host that other work shares, so it is far longer
/// than anything a busy host needs.
pub const PATIENCE: Duration = Duration::from_secs(600);
const FRAME_END: &[u8] = b"\x1b[?2026l";
/// How often a wait for another process has the UI recheck what the store does not hold.
const RECHECK: Duration = Duration::from_millis(500);

/// What the UI sends after the frame a synchronisation request asked for: an operating
/// system command with the request's id (`src/sync.rs`).
const ANSWER: &[u8] = b"\x1b]7770;";
const ANSWER_END: u8 = 7;
/// The Escape key as a terminal sends it once the UI has asked it to disambiguate escape
/// codes, which it does at startup.
const ESCAPE_KEY: &str = "\x1b[27u";

/// The frame a synchronisation request was answered with.
pub(crate) struct Answer {
    id: u64,
    /// The size the UI drew the frame at.
    size: (u16, u16),
    screen: String,
}

impl Answer {
    pub(crate) fn parts(self) -> (u64, (u16, u16), String) {
        (self.id, self.size, self.screen)
    }
}

/// Feeds the emulator and publishes the screen as it is at each answer.
pub(crate) fn parse_frames(
    parser: &mut vt100::Parser,
    pending: &mut Vec<u8>,
    answers: &mpsc::Sender<Answer>,
) {
    loop {
        let Some(start) = pending
            .windows(ANSWER.len())
            .position(|window| window == ANSWER)
        else {
            // Keep what may be the start of an answer for the next read.
            let keep = (1..ANSWER.len())
                .rev()
                .find(|&length| pending.ends_with(&ANSWER[..length]))
                .unwrap_or(0);
            let parsed = pending.len() - keep;
            parser.process(&pending[..parsed]);
            pending.drain(..parsed);
            return;
        };
        let Some(length) = pending[start..].iter().position(|&byte| byte == ANSWER_END) else {
            // The answer is not complete yet; the frame before it is.
            parser.process(&pending[..start]);
            pending.drain(..start);
            return;
        };
        parser.process(&pending[..start]);
        let fields = std::str::from_utf8(&pending[start + ANSWER.len()..start + length])
            .ok()
            .map(|answer| answer.split(';').collect::<Vec<_>>());
        if let Some([id, columns, rows]) = fields.as_deref()
            && let (Ok(id), Ok(columns), Ok(rows)) = (id.parse(), columns.parse(), rows.parse())
        {
            let _ = answers.send(Answer {
                id,
                size: (columns, rows),
                screen: parser.screen().contents(),
            });
        }
        pending.drain(..=start + length);
    }
}

/// A private Git baseline for storage fixtures; generated fixture/state files stay ignored.
pub fn empty_repository(root: &Path) -> Result {
    let git = |args: &[&str]| -> Result {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    // The detected delivery branch appears in recorded terminal screens.
    git(&["init", "-q", "-b", "master"])?;
    std::fs::write(root.join(".git/info/exclude"), "*\n")?;
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-qm",
        "baseline",
    ])?;
    git(&["config", "user.name", "Test"])?;
    git(&["config", "user.email", "test@example.com"])
}

/// Tests run on parallel threads, and a child that another thread starts holds copies of
/// all of this process's open files until it execs. Launching a file this process has just
/// written then fails with ETXTBSY. So a short-lived child writes every executable a test
/// launches and renames it into place; this process never opens it for writing.
fn install_executable(to: &Path, source: Stdio, script: Option<&[u8]>) -> Result {
    let staged = to.with_extension("installing");
    let mut child = std::process::Command::new("sh")
        .args([
            "-c",
            r#"cat > "$2" && chmod 755 "$2" && mv -f -- "$2" "$1""#,
            "sh",
        ])
        .args([to, &staged])
        .stdin(source)
        .spawn()?;
    if let Some(script) = script {
        child
            .stdin
            .take()
            .ok_or("installer stdin")?
            .write_all(script)?;
    }
    let status = child.wait()?;
    assert!(
        status.success(),
        "installing {} failed: {status}",
        to.display()
    );
    Ok(())
}

pub fn copy_executable(from: impl AsRef<Path>, to: &Path) -> Result {
    install_executable(to, std::fs::File::open(from)?.into(), None)
}

pub fn write_executable(to: &Path, script: impl AsRef<[u8]>) -> Result {
    install_executable(to, Stdio::piped(), Some(script.as_ref()))
}

/// Before a fake `codex` does anything else, it answers the planner's check of a task against
/// earlier decisions: with the events in `$HOME/reversal-reply`, or else "clear". Each check
/// is counted in `$HOME/reversal-checks` and its prompt kept in `$HOME/prompt-reversal`.
const ANSWER_CHECKS: &str = r#"prompt_file=$(mktemp -p "$HOME" prompt.XXXXXX) || exit 70
cat > "$prompt_file"
if grep -q 'Check this task against what was already decided' "$prompt_file"; then
 mv "$prompt_file" "$HOME/prompt-reversal"
 printf 'check\n' >> "$HOME/reversal-checks"
 if [ -f "$HOME/reversal-reply" ]; then
  cat "$HOME/reversal-reply"
 else
  printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"{\"decision\":{\"verdict\":\"clear\"}}"}}'
 fi
 printf '%s\n' '{"type":"turn.completed","usage":{}}'
 exit 0
fi
# The script reads the prompt as it was sent.
exec < "$prompt_file"
rm "$prompt_file"
"#;

/// Writes a fake `codex` that also serves as the planning model.
pub fn write_planner(to: &Path, script: impl AsRef<[u8]>) -> Result {
    let script = std::str::from_utf8(script.as_ref())?;
    let (interpreter, body) = script
        .split_once('\n')
        .ok_or("a script with a shebang line")?;
    write_executable(to, format!("{interpreter}\n{ANSWER_CHECKS}{body}"))
}

/// Holds the instance observer's lease of the instance whose state is in `state`, so that
/// no observer starts there until the returned file is dropped.
fn hold_observer(state: &Path) -> Result<std::fs::File> {
    let runners = state.join("runners");
    std::fs::create_dir_all(&runners)?;
    let lease = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(runners.join(".observer.lock"))?;
    lease.try_lock()?;
    Ok(lease)
}

/// Whether no owner holds the lease at `path`. This is ktask's own status check: a shared
/// lock held for an instant, which an owner taking the lease retries and no other check
/// mistakes for an owner. A test that asks with an exclusive lock is an owner to them.
pub fn lease_free(path: &Path) -> Result<bool> {
    let lease = std::fs::File::open(path)?;
    match lease.try_lock_shared() {
        Ok(()) => {
            lease.unlock()?;
            Ok(true)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// The kernel start time of `pid`, or None once it no longer exists. Unlike the pid,
/// which the kernel reuses, the pair identifies one process.
pub fn start_time(pid: u32) -> Result<Option<u64>> {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return Ok(None);
    };
    // Field 22 of proc_pid_stat(5); the command name before it may contain spaces.
    let after_name = &stat[stat.rfind(')').ok_or("bad stat")? + 2..];
    let started = after_name.split(' ').nth(19).ok_or("short stat")?;
    Ok(Some(started.parse()?))
}

/// Whether `pid` has exited: it is gone, or a zombie its parent has not reaped yet. An
/// orphan's parent is the subreaper that adopted it, such as the guardian of the check
/// running this suite, which reaps only when its command ends.
pub fn exited(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        stat.rsplit_once(')')
            .is_some_and(|(_, rest)| rest.starts_with(" Z"))
    })
}

/// Whether the scrolling dialog on `screen` shows the end of its text, which leaves the
/// line above its scrolling hint empty. A wait for text near the end is met before the
/// last scroll step is handled; a wait for that text at the end is met by the last alone.
pub fn scrolled_to_end(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    let hint = lines.iter().enumerate().find_map(|(row, line)| {
        let byte = line.find("Wheel / PgUp / PgDn: scroll")?;
        Some((row, line[..byte].chars().count()))
    });
    hint.is_some_and(|(row, column)| {
        row > 0
            && lines[row - 1]
                .chars()
                .skip(column)
                .take_while(|&c| c != '│')
                .all(|c| c == ' ')
    })
}

/// How much later than needed every wait returns, when `KTASK_TEST_LATE_MS` says so. A test
/// is deterministic only if it passes and records the same screens whether it reads at the
/// first possible moment or later: run the suite both ways and compare. Never set by `make`.
fn late() -> Option<Duration> {
    static LATE: OnceLock<Option<Duration>> = OnceLock::new();
    *LATE.get_or_init(|| {
        let late = std::env::var("KTASK_TEST_LATE_MS").ok()?;
        Some(Duration::from_millis(
            late.parse().expect("KTASK_TEST_LATE_MS is milliseconds"),
        ))
    })
}

/// Polls `probe` until it yields a value, failing with `what` after PATIENCE.
pub fn eventually<T>(what: &str, mut probe: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(value) = probe()? {
            if let Some(delay) = late() {
                thread::sleep(delay);
            }
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(format!("{what}: not reached within {PATIENCE:?}").into());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Current can show a task that has stopped before its supervisor exits.
fn leaving(screen: &str) -> bool {
    let status = screen.lines().nth(3).unwrap_or_default();
    (status.starts_with("│Starting") || status.starts_with("│Running"))
        && !screen.lines().next().unwrap_or_default().contains(" : ▶ #")
}

pub fn finished(screen: &str) -> bool {
    screen.contains("Queue run · complete")
}

/// Current shows a settled pause: the header has read paused since the request, but the
/// supervisor has yielded, and so offers Resume, only once the pause has settled.
pub fn paused(screen: &str) -> bool {
    screen.contains(" : ‖ #") && screen.contains("[r Resume]")
}

fn terminal_width(text: &str) -> usize {
    // vt100 advances by character widths and omits wide continuation cells from its text.
    text.chars().map(|ch| ch.width().unwrap_or(1)).sum()
}

pub fn location(screen: &str, needle: &str) -> Result<(usize, usize)> {
    screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            line.find(needle)
                .map(|byte| (terminal_width(&line[..byte]), row))
        })
        .ok_or_else(|| format!("missing {needle:?} in screen:\n{screen}").into())
}

fn after_border(line: &str, column: usize, border: char) -> Option<&str> {
    line.match_indices(border).find_map(|(byte, symbol)| {
        (terminal_width(&line[..byte]) == column).then_some(&line[byte + symbol.len()..])
    })
}

pub(super) fn dialog_rows(
    screen: &str,
    (left, top): (usize, usize),
) -> impl Iterator<Item = (usize, &str)> {
    screen
        .lines()
        .enumerate()
        .skip(top + 1)
        .map_while(move |(row, line)| {
            let cells = after_border(line, left, '│')?;
            Some((row, cells.split_once('│').map_or(cells, |(body, _)| body)))
        })
}

/// Join wrapped dialog rows without pulling in the screen behind the modal.
pub fn dialog_text(screen: &str, title: &str, stop_at: Option<&str>) -> String {
    let Ok(corner) = location(screen, &format!("╭ {title}")) else {
        return String::new();
    };
    dialog_rows(screen, corner)
        .map(|(_, row)| row.trim())
        .take_while(|row| Some(*row) != stop_at)
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

const MORE_ACTIONS: &str = "╭ More actions ";

pub fn more_position(screen: &str) -> Option<(usize, usize, usize)> {
    let (left, top) = location(screen, MORE_ACTIONS).ok()?;
    let bottom = screen
        .lines()
        .skip(top + 1)
        .find_map(|line| after_border(line, left, '╰'))?;
    let (first, rest) = bottom.strip_prefix(' ')?.split_once('–')?;
    let (last, rest) = rest.split_once(" of ")?;
    Some((
        first.parse().ok()?,
        last.parse().ok()?,
        rest.split_whitespace().next()?.parse().ok()?,
    ))
}

fn more_action_entries(
    screen: &str,
    corner: (usize, usize),
) -> impl Iterator<Item = (usize, &str)> {
    dialog_rows(screen, corner).filter_map(|(row, cells)| {
        let entry = cells
            .strip_prefix("  ")
            .or_else(|| cells.strip_prefix("› "))?;
        let (_, label) = entry.split_once("  ")?;
        Some((row, label.trim()))
    })
}

pub(super) fn unique_more_action(
    screen: &str,
    corner: (usize, usize),
    name: &str,
    mut found: Option<usize>,
) -> Result<Option<usize>> {
    let first = more_position(screen).map_or(1, |(first, _, _)| first);
    for (offset, (_, label)) in more_action_entries(screen, corner).enumerate() {
        if label == name {
            let entry = first + offset;
            // The same entry can appear on consecutive pages.
            if let Some(previous) = found
                && previous != entry
            {
                return Err(format!(
                    "More actions label {name:?} is ambiguous (entries {previous} and {entry}):\n{screen}"
                )
                .into());
            }
            found = Some(entry);
        }
    }
    Ok(found)
}

pub fn drag(t: &mut Terminal, from: (usize, usize), to: (usize, usize)) -> Result {
    let (x, y) = from;
    let (end_x, end_y) = to;
    t.send(&format!(
        "\x1b[<0;{};{}M\x1b[<32;{};{}M\x1b[<0;{};{}m",
        x + 1,
        y + 1,
        end_x + 1,
        end_y + 1,
        end_x + 1,
        end_y + 1
    ))
}

pub fn copied(t: &Terminal) -> Result<String> {
    let raw = t.output_bytes();
    let start = raw
        .windows(7)
        .rposition(|w| w == b"\x1b]52;c;")
        .ok_or("OSC 52 copy not emitted")?
        + 7;
    let end = raw[start..]
        .iter()
        .position(|b| *b == 7)
        .ok_or("OSC 52 terminator missing")?
        + start;
    let mut decoded = Vec::new();
    let mut bits = 0u32;
    let mut count = 0;
    for &b in &raw[start..end] {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return Err("invalid base64".into()),
        };
        bits = (bits << 6) | value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            decoded.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    Ok(String::from_utf8(decoded)?)
}

pub fn copy(t: &mut Terminal) -> Result<String> {
    copy_after(t, "new OSC 52 copy", |t| t.send("\x1b[17~"))
}

pub fn copy_key(t: &mut Terminal, keys: &str) -> Result<String> {
    copy_after(t, "new OSC 52 copy from key", |t| t.send(keys))
}

pub fn mouse_copy(t: &mut Terminal) -> Result<String> {
    copy_after(t, "new OSC 52 copy from mouse", |t| {
        // A modal can cover the main Copy button; click its visible button.
        let screen = t.current_screen();
        let (row, col) = screen
            .lines()
            .enumerate()
            .filter_map(|(row, line)| {
                line.find("[Copy]")
                    .map(|byte| (row, line[..byte].chars().count()))
            })
            .last()
            .or_else(|| {
                let row = screen.lines().count().checked_sub(1)?;
                let footer = screen.lines().last()?;
                let byte = footer.find("F6 copy")?;
                Some((row, footer[..byte].chars().count()))
            })
            .ok_or("Copy button missing")?;
        t.send(&format!(
            "\x1b[<0;{};{}M\x1b[<0;{};{}m",
            col + 1,
            row + 1,
            col + 1,
            row + 1
        ))
    })
}

fn copy_after(
    t: &mut Terminal,
    description: &str,
    trigger: impl FnOnce(&mut Terminal) -> Result,
) -> Result<String> {
    let before = t
        .output_bytes()
        .windows(7)
        .filter(|w| *w == b"\x1b]52;c;")
        .count();
    trigger(t)?;
    // OSC 52 is emitted after the frame terminator and may arrive in a later
    // read. Wait for its complete payload, not another rendered frame.
    let deadline = Instant::now() + PATIENCE;
    loop {
        let bytes = t.output_bytes();
        if bytes.windows(7).filter(|w| *w == b"\x1b]52;c;").count() > before && copied(t).is_ok() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("{description}: no complete OSC 52 payload").into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    copied(t)
}

/// Why a UI may not have answered: what each of its threads waits in, and every process
/// that has its terminal as controlling terminal and so could read the input meant for it.
fn attached_to_terminal(ui: Option<u32>) -> String {
    let stat = |path: &Path| -> Option<(String, String, String)> {
        let stat = std::fs::read_to_string(path.join("stat")).ok()?;
        let (name, rest) = stat.split_once(") ")?;
        let fields: Vec<_> = rest.split(' ').collect();
        Some((
            name.split_once('(')?.1.to_owned(),
            (*fields.first()?).to_owned(),
            (*fields.get(4)?).to_owned(),
        ))
    };
    let Some(ui) = ui else {
        return "UI process unknown".into();
    };
    let root = Path::new("/proc").join(ui.to_string());
    let Some((_, state, terminal)) = stat(&root) else {
        return format!("UI process {ui} is gone");
    };
    let mut report = format!("UI process {ui} state {state}; threads:");
    for thread in std::fs::read_dir(root.join("task"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let (name, state, _) = stat(&thread.path()).unwrap_or_default();
        let call = std::fs::read_to_string(thread.path().join("syscall")).unwrap_or_default();
        let call = call.split(' ').take(2).collect::<Vec<_>>().join(" ");
        report += &format!(" [{name} {state} syscall {}]", call.trim());
    }
    report += "\nprocesses on its terminal:";
    for process in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        if let Some((_, state, on)) = stat(&process.path())
            && on == terminal
        {
            let command = std::fs::read(process.path().join("cmdline")).unwrap_or_default();
            let command = String::from_utf8_lossy(&command).replace('\0', " ");
            report += &format!(
                "\n  {} {state} {command}",
                process.file_name().to_string_lossy()
            );
        }
    }
    report
}

pub struct Terminal {
    master: Box<dyn MasterPty + Send>,
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    parser: Arc<Mutex<vt100::Parser>>,
    output: Arc<Mutex<Vec<u8>>>,
    /// The frames the UI answered synchronisation requests with.
    answers: mpsc::Receiver<Answer>,
    requests: AtomicU64,
    pid: Option<u32>,
    /// Whether a wait leaves the UI's own background inspections running.
    inspections_left: AtomicBool,
    loading_frames: bool,
    /// Whether the UI simulates its work (`--demo`), so that its time passes in steps.
    demo: bool,
    exit: mpsc::Receiver<std::io::Result<portable_pty::ExitStatus>>,
    reader: Option<thread::JoinHandle<()>>,
    exited: bool,
    /// The screen before input that no wait has observed yet.
    before_input: Mutex<Option<String>>,
    /// Whether this terminal has been sent mouse input, so its later frames are not proof
    /// of the keyboard path.
    mouse_used: bool,
    _sandbox: Option<Sandbox>,
}

impl Terminal {
    pub fn open(cols: u16, rows: u16) -> Result<Self> {
        let sandbox = sandbox()?;
        let mut terminal =
            Self::open_at(env!("CARGO_BIN_EXE_ktask-dev"), sandbox.path(), cols, rows)?;
        terminal._sandbox = Some(sandbox);
        Ok(terminal)
    }

    pub fn open_at(binary: &str, sandbox: &Path, cols: u16, rows: u16) -> Result<Self> {
        Self::open_demo_with_env(binary, sandbox, cols, rows, &[])
    }

    pub fn open_demo_with_env(
        binary: &str,
        sandbox: &Path,
        cols: u16,
        rows: u16,
        env: &[(&str, &str)],
    ) -> Result<Self> {
        Self::open_mode(binary, sandbox, sandbox, cols, rows, true, env)
    }

    pub fn open_real(binary: &str, sandbox: &Path, cols: u16, rows: u16) -> Result<Self> {
        Self::open_mode(binary, sandbox, sandbox, cols, rows, false, &[])
    }

    pub fn open_project(
        binary: &str,
        sandbox: &Path,
        project: &Path,
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        Self::open_mode(binary, sandbox, project, cols, rows, false, &[])
    }

    pub fn open_project_with_env(
        binary: &str,
        sandbox: &Path,
        project: &Path,
        cols: u16,
        rows: u16,
        env: &[(&str, &str)],
    ) -> Result<Self> {
        Self::open_mode(binary, sandbox, project, cols, rows, false, env)
    }

    fn open_mode(
        binary: &str,
        sandbox: &Path,
        project: &Path,
        cols: u16,
        rows: u16,
        demo: bool,
        extra_env: &[(&str, &str)],
    ) -> Result<Self> {
        let pair = native_pty_system().openpty(size(cols, rows))?;
        let mut command = CommandBuilder::new(binary);
        if demo {
            command.arg("--demo");
        }
        command.env_clear();
        command.env("TERM", "xterm-256color");
        command.env("HOME", sandbox);
        command.env("XDG_CONFIG_HOME", sandbox.join("config"));
        let state_home = extra_env
            .iter()
            .rev()
            .find(|(key, _)| *key == "XDG_STATE_HOME")
            .map_or_else(|| sandbox.join("state"), |(_, value)| value.into());
        command.env("XDG_STATE_HOME", &state_home);
        command.env("XDG_CACHE_HOME", sandbox.join("cache"));
        command.env("XDG_DATA_HOME", sandbox.join("data"));
        command.env("XDG_RUNTIME_DIR", sandbox.join("runtime"));
        command.env("TMPDIR", sandbox);
        // Git words "not a repository" differently when its search for one crosses a mount
        // point, which depends on where the sandbox lives. Stopping the search above the
        // sandbox gives one wording everywhere and still finds a repository made inside it.
        if let Some(above) = sandbox.parent() {
            command.env("GIT_CEILING_DIRECTORIES", above);
        }
        command.env(
            "PATH",
            format!("{}:/usr/bin:/bin", sandbox.join("bin").display()),
        );
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.env("KTASK_TEST_SYNC", "1");
        command.cwd(project);
        let mut child = pair.slave.spawn_command(command)?;
        let pid = child.process_id();
        let killer = child.clone_killer();
        drop(pair.slave);
        let writer = pair.master.take_writer()?;
        let mut stream = pair.master.try_clone_reader()?;
        let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
        let read_parser = Arc::clone(&parser);
        let output = Arc::new(Mutex::new(Vec::new()));
        let read_output = Arc::clone(&output);
        let (send_answer, answers) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut bytes = [0; 4096];
            let mut pending = Vec::new();
            while let Ok(count) = stream.read(&mut bytes) {
                if count == 0 {
                    break;
                }
                read_output
                    .lock()
                    .unwrap()
                    .extend_from_slice(&bytes[..count]);
                pending.extend_from_slice(&bytes[..count]);
                parse_frames(&mut read_parser.lock().unwrap(), &mut pending, &send_answer);
            }
            read_parser.lock().unwrap().process(&pending);
        });
        let (send_exit, exit) = mpsc::channel();
        thread::spawn(move || {
            let _ = send_exit.send(child.wait());
        });
        Ok(Self {
            master: pair.master,
            writer: Mutex::new(writer),
            killer,
            parser,
            output,
            answers,
            requests: AtomicU64::new(0),
            pid,
            inspections_left: AtomicBool::new(false),
            loading_frames: false,
            demo,
            exit,
            reader: Some(reader),
            exited: false,
            before_input: Mutex::new(None),
            mouse_used: false,
            _sandbox: None,
        })
    }

    /// Sends input. The UI handles it before it answers the next wait.
    pub fn send(&mut self, keys: &str) -> Result {
        if self.before_input.lock().unwrap().is_none() {
            // What the screen shows once everything sent earlier is handled.
            let before = self.exact(0)?;
            *self.before_input.lock().unwrap() = Some(before);
        }
        // An SGR mouse report: a press, release, drag, wheel or motion.
        self.mouse_used |= keys.contains("\x1b[<");
        match keys.strip_suffix('\x1b') {
            // A terminal tells the Escape key from the start of a sequence by the pause
            // after it. The UI asks for the encoding that needs no pause, so send that:
            // whatever follows this input can then never join the key.
            Some(before) => self.write(format!("{before}{ESCAPE_KEY}").as_bytes()),
            None => self.write(keys.as_bytes()),
        }
    }

    /// A wait answers once the UI has finished the inspections it runs in the background.
    /// A test that holds one of them back leaves them running while it does, so that a wait
    /// shows what the UI shows meanwhile.
    pub fn leave_inspections_running(&self, left: bool) {
        self.inspections_left.store(left, Ordering::SeqCst);
    }

    pub fn show_loading_frames(&mut self, show: bool) {
        self.loading_frames = show;
    }

    fn write(&self, bytes: &[u8]) -> Result {
        let mut writer = self.writer.lock().unwrap();
        writer.write_all(bytes)?;
        writer.flush()?;
        Ok(())
    }

    /// The screen once the UI has handled all input sent so far, read what is stored now
    /// and taken `steps` simulated steps: the frame it answers a request with
    /// (`src/sync.rs`). A UI that has exited answers nothing, and its last screen is final.
    fn exact(&self, steps: u32) -> Result<String> {
        let size = self.parser.lock().unwrap().screen().size();
        let size = (size.1, size.0);
        loop {
            let id = self.requests.fetch_add(1, Ordering::SeqCst);
            let inspections = if self.loading_frames {
                "loading"
            } else if self.inspections_left.load(Ordering::SeqCst) {
                "leave"
            } else {
                "wait"
            };
            let request = format!("\x1b[200~\x1fktask-sync {id} {steps} {inspections}\x1b[201~");
            if self.write(request.as_bytes()).is_err() {
                return self.last_screen();
            }
            let answer = loop {
                match self.answers.recv_timeout(PATIENCE) {
                    Ok(answer) if answer.id == id => break answer,
                    Ok(_) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return self.last_screen(),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let screen = self.parser.lock().unwrap().screen().contents();
                        let attached = attached_to_terminal(self.pid);
                        return Err(format!(
                            "the UI did not answer request {id} in {PATIENCE:?}\n{attached}\n{screen}"
                        )
                        .into());
                    }
                }
            };
            // A resize reaches the UI by a signal, apart from its input: ask again until
            // the answer is drawn at this terminal's size.
            if answer.size == size {
                return Ok(answer.screen);
            }
            thread::yield_now();
        }
    }

    /// The screen a UI that has exited left. The reader has then seen all of its output.
    fn last_screen(&self) -> Result<String> {
        Ok(self.parser.lock().unwrap().screen().contents())
    }

    pub fn output_bytes(&self) -> Vec<u8> {
        self.output.lock().unwrap().clone()
    }

    pub fn redraw_count(&self) -> usize {
        self.output_bytes()
            .windows(FRAME_END.len())
            .filter(|window| *window == FRAME_END)
            .count()
    }

    pub fn selected_at(&self, col: usize, row: usize) -> bool {
        self.background_at(col, row, (255, 210, 111))
    }
    pub fn background_at(&self, col: usize, row: usize, (r, g, b): (u8, u8, u8)) -> bool {
        self.parser
            .lock()
            .unwrap()
            .screen()
            .cell(row as u16, col as u16)
            .is_some_and(|cell| cell.bgcolor() == vt100::Color::Rgb(r, g, b))
    }
    pub fn foreground_at(&self, col: usize, row: usize, (r, g, b): (u8, u8, u8)) -> bool {
        self.parser
            .lock()
            .unwrap()
            .screen()
            .cell(row as u16, col as u16)
            .is_some_and(|cell| cell.fgcolor() == vt100::Color::Rgb(r, g, b))
    }
    pub fn bold_at(&self, col: usize, row: usize) -> bool {
        self.parser
            .lock()
            .unwrap()
            .screen()
            .cell(row as u16, col as u16)
            .is_some_and(|cell| cell.bold())
    }

    pub fn mouse_capture(&self) -> bool {
        self.parser.lock().unwrap().screen().mouse_protocol_mode() != vt100::MouseProtocolMode::None
    }

    pub fn click(&mut self, label: &str) -> Result {
        let screen = self.exact(0)?;
        let button = format!("[{label}]");
        let label = if screen.contains(&button) {
            &button
        } else {
            label
        };
        let (row, col) = screen
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                line.find(label)
                    .map(|byte| (row, terminal_width(&line[..byte])))
            })
            .ok_or_else(|| format!("click target {label:?} missing:\n{screen}"))?;
        self.send(&format!(
            "\x1b[<0;{};{}M\x1b[<0;{};{}m",
            col + 1,
            row + 1,
            col + 1,
            row + 1
        ))
    }

    /// Click a main-screen command, opening and scrolling More actions if needed.
    pub fn click_action(&mut self, label: &str) -> Result {
        if label == "F8 More" {
            return self.click(label);
        }
        let button = format!("[{label}]");
        let screen = self.current_screen();
        let action_name = label
            .split_once(' ')
            .filter(|&(key, _)| {
                (key.len() == 1
                    && (key.as_bytes()[0].is_ascii_alphabetic()
                        || matches!(key, "/" | "?" | "+" | "!")))
                    || matches!(key, "Enter" | "Esc" | "End")
            })
            .map(|(_, name)| name);
        if screen.contains(MORE_ACTIONS) {
            return self.click_more_action(screen, action_name.unwrap_or(label));
        }
        if let Some(name) = action_name
            && screen.contains("[F8 More]")
            && !screen.contains(&button)
        {
            self.click("F8 More")?;
            let menu = self.screen("More actions opens", |s| s.contains(MORE_ACTIONS))?;
            return self.click_more_action(menu, name);
        }
        self.click(label)
    }

    fn click_more_action(&mut self, mut screen: String, name: &str) -> Result {
        let corner = location(&screen, MORE_ACTIONS)?;
        // Check the whole menu before dispatching, even if it was already scrolled open.
        while more_position(&screen).is_some_and(|(first, _, _)| first > 1) {
            screen = self.scroll_more_actions(&screen, corner, false)?;
        }
        let mut found = None;
        loop {
            found = unique_more_action(&screen, corner, name, found)?;
            let Some((_, last, total)) = more_position(&screen) else {
                break;
            };
            if last == total {
                break;
            }
            screen = self.scroll_more_actions(&screen, corner, true)?;
            if more_position(&screen).is_some_and(|(first, _, _)| first > last + 1) {
                return Err(format!("scroll skipped entries in More actions:\n{screen}").into());
            }
        }
        let entry =
            found.ok_or_else(|| format!("action {name:?} missing from More actions:\n{screen}"))?;
        while more_position(&screen).is_some_and(|(first, _, _)| first > entry) {
            screen = self.scroll_more_actions(&screen, corner, false)?;
        }
        let first = more_position(&screen).map_or(1, |(first, _, _)| first);
        let (row, _) = more_action_entries(&screen, corner)
            .nth(entry - first)
            .filter(|(_, label)| *label == name)
            .ok_or_else(|| format!("action {name:?} missing from More actions:\n{screen}"))?;
        let col = corner.0 + 2;
        self.send(&format!(
            "\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m",
            row = row + 1
        ))
    }

    fn scroll_more_actions(
        &mut self,
        screen: &str,
        (col, top): (usize, usize),
        down: bool,
    ) -> Result<String> {
        let position = more_position(screen);
        self.wheel(down, (col + 1) as u16, (top + 1) as u16)?;
        self.screen("More actions scrolls", |s| {
            more_position(s).is_some_and(|next| Some(next) != position)
        })
    }

    /// Click the first `label` below the line holding `anchor`, such as one field's choice.
    pub fn click_after(&mut self, anchor: &str, label: &str) -> Result {
        let screen = self.exact(0)?;
        // A field's own label fills its cell; other lines may only mention it.
        let labelled = |line: &str| line.split('│').any(|cell| cell.trim() == anchor);
        let named = screen.lines().any(labelled);
        let (row, col) = screen
            .lines()
            .enumerate()
            .skip_while(|(_, line)| {
                if named {
                    !labelled(line)
                } else {
                    !line.contains(anchor)
                }
            })
            .skip(1)
            .find_map(|(row, line)| {
                line.find(label)
                    .map(|byte| (row, line[..byte].chars().count()))
            })
            .ok_or_else(|| format!("click target {label:?} after {anchor:?} missing:\n{screen}"))?;
        self.send(&format!(
            "\x1b[<0;{};{}M\x1b[<0;{};{}m",
            col + 1,
            row + 1,
            col + 1,
            row + 1
        ))
    }

    pub fn wheel(&mut self, down: bool, col: u16, row: u16) -> Result {
        self.send(&format!(
            "\x1b[<{};{};{}M",
            if down { 65 } else { 64 },
            col + 1,
            row + 1
        ))
    }

    /// The screen once the UI has handled all input sent so far.
    pub fn current_screen(&self) -> String {
        let screen = self
            .exact(0)
            .unwrap_or_else(|error| panic!("current screen: {error}"));
        let (rows, cols) = self.parser.lock().unwrap().screen().size();
        screens::shown(&screen, (cols, rows), false, self.mouse_used);
        screen
    }

    /// Waits until the screen matches and is not [`leaving`] a finished queue. After input, the condition must describe its result:
    /// one that the screen before the input already met cannot tell whether the input has
    /// been handled, so the wait fails at once. Use `still` to check that input changed nothing.
    /// The condition must depend only on the screen text it is given; for state outside the
    /// text (selection colour, redraw count) check it is false before the input, then `still`.
    pub fn screen(&self, description: &str, matches: impl Fn(&str) -> bool) -> Result<String> {
        self.after_input(description, matches, true)
    }

    /// Waits for an explicit transition before sending the next input. A frame
    /// observed this way cannot be recorded as golden evidence.
    pub fn observe(&self, description: &str, matches: impl Fn(&str) -> bool) -> Result {
        self.after_input(description, matches, false).map(drop)
    }

    fn after_input(
        &self,
        description: &str,
        matches: impl Fn(&str) -> bool,
        settled: bool,
    ) -> Result<String> {
        if let Some(before) = self.before_input.lock().unwrap().take()
            && matches(&before)
        {
            return Err(format!(
                "{description}: ambiguous wait, the screen already matched before the input:\n{before}"
            )
            .into());
        }
        self.wait_for(description, matches, settled)
    }

    /// Like `screen`, for a condition the screen met before the input too. It cannot prove
    /// the input was handled, only that the screen still matches.
    pub fn still(&self, description: &str, matches: impl Fn(&str) -> bool) -> Result<String> {
        self.before_input.lock().unwrap().take();
        self.wait_for(description, matches, true)
    }

    /// Waits for an exact frame that matches. Each frame is the UI's answer to a request,
    /// so it shows all input sent so far and everything stored at that moment; no frame is
    /// taken for final because the screen stayed quiet. Between two requests a `--demo` UI
    /// takes one simulated step, and a real one is given time for the processes it watches.
    fn wait_for(
        &self,
        description: &str,
        matches: impl Fn(&str) -> bool,
        settled: bool,
    ) -> Result<String> {
        let deadline = Instant::now() + PATIENCE;
        let mut steps = 0;
        let mut pause = Duration::from_millis(1);
        let mut rechecked = Instant::now();
        loop {
            let screen = self
                .exact(steps)
                .map_err(|error| format!("{description}: {error}"))?;
            if matches(&screen) && !leaving(&screen) {
                // A late reader must see the same screen as an early one.
                let screen = match late().filter(|_| !self.demo) {
                    Some(delay) => {
                        thread::sleep(delay);
                        let later = self.exact(1)?;
                        if !(matches(&later) && !leaving(&later)) {
                            return Err(format!(
                                "{description}: matched, then stopped matching\nFirst:\n{screen}\nLater:\n{later}"
                            )
                            .into());
                        }
                        later
                    }
                    None => screen,
                };
                let (rows, cols) = self.parser.lock().unwrap().screen().size();
                screens::shown(&screen, (cols, rows), settled, self.mouse_used);
                return Ok(screen);
            }
            if Instant::now() >= deadline {
                return Err(format!("{description}: timed out\nLast screen:\n{screen}").into());
            }
            if self.demo {
                // The next request lets one simulated step pass.
                steps = 1;
                continue;
            }
            // What is awaited comes from another process. A recheck of what the store does
            // not hold starts processes of its own, so ask for one only now and then: that
            // sets how soon such a change shows, never whether it does.
            thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(50));
            steps = u32::from(rechecked.elapsed() >= RECHECK);
            if steps > 0 {
                rechecked = Instant::now();
            }
        }
    }

    /// Waits for something outside the screen that the UI brings about as it goes on, such
    /// as a process it starts: the UI takes a step before each probe.
    pub fn until<T>(&self, what: &str, mut probe: impl FnMut() -> Result<Option<T>>) -> Result<T> {
        eventually(what, || {
            self.exact(1)?;
            probe()
        })
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result {
        self.parser
            .lock()
            .unwrap()
            .screen_mut()
            .set_size(rows, cols);
        self.master.resize(size(cols, rows))?;
        // Resizing the parser only crops its old contents. The UI's answer is its redraw at
        // the new size, so no caller can match a stale screen or click during its replacement.
        self.exact(0).map(drop)
    }

    pub fn finish(&mut self) -> Result {
        let status = self.exit.recv_timeout(PATIENCE)??;
        self.exited = true;
        assert!(status.success(), "exit status: {status:?}");
        if let Some(reader) = self.reader.take() {
            reader.join().expect("terminal reader panicked");
        }
        assert!(
            !self.parser.lock().unwrap().screen().alternate_screen(),
            "terminal was not restored"
        );
        assert_eq!(
            self.parser.lock().unwrap().screen().mouse_protocol_mode(),
            vt100::MouseProtocolMode::None,
            "mouse capture was not restored"
        );
        assert!(
            !self.parser.lock().unwrap().screen().bracketed_paste(),
            "paste mode was not restored"
        );
        Ok(())
    }

    /// Ends the UI whether or not it has already ended by itself: a process that exited
    /// before the signal makes the signal fail, and is as gone as one the signal ended.
    pub fn kill(&mut self) -> Result {
        let signalled = self.killer.kill();
        match self.exit.recv_timeout(PATIENCE) {
            Ok(status) => {
                status?;
            }
            Err(still_running) => {
                signalled?;
                return Err(still_running.into());
            }
        }
        self.exited = true;
        if let Some(reader) = self.reader.take() {
            reader.join().expect("terminal reader panicked");
        }
        Ok(())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self.killer.kill();
            let _ = self.exit.recv_timeout(PATIENCE);
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        // Dropping the sandbox checks that the TUI left no processes behind.
        self._sandbox.take();
    }
}

pub fn sandbox() -> std::io::Result<Sandbox> {
    let temporary = std::env::temp_dir();
    // Padded to one length in any environment, so screens wrap and cut its path alike.
    let root = temporary.join(normalise::sandboxes(&temporary.to_string_lossy()));
    // Named after the test, so that a path on screen is the same on every run.
    let scratch = loop {
        match Scratch::named(&root, &screens::sandbox_name()) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            scratch => break scratch?,
        }
    };
    screens::sandbox_opened(scratch.path());
    Ok(Sandbox {
        scratch: Some(scratch),
        lease: Mutex::new(None),
    })
}

/// A test's private directory. A test must stop everything it starts: when the sandbox
/// goes, every process that still refers to it must exit, or the test fails naming them.
pub struct Sandbox {
    scratch: Option<Scratch>,
    /// The observer lease, while the sandbox holds it.
    lease: Mutex<Option<std::fs::File>>,
}

/// A stopped fixture's initial files, restored at the same paths so persisted project
/// identities and Git remotes stay valid. Each branch starts with an independent copy.
pub struct FixtureSnapshot<'a> {
    sandbox: &'a Sandbox,
    copy: tempfile::TempDir,
}

const SNAPSHOTS: &str = ".fixture-snapshots";

fn copy_fixture(entries: &[std::path::PathBuf], to: &Path) -> Result {
    if !entries.is_empty() {
        let status = std::process::Command::new("cp")
            .args(["-a", "--reflink=auto", "--"])
            .args(entries)
            .arg(to)
            .status()?;
        assert!(
            status.success(),
            "copying fixture to {}: {status}",
            to.display()
        );
    }
    Ok(())
}

impl FixtureSnapshot<'_> {
    /// Call after closing all terminals and database handles from the previous branch. The
    /// state that branch left is replaced, so its instance observer is ended with it and not
    /// waited for until it finds nothing left to watch.
    pub fn restore(&self) -> Result {
        let sandbox = self.sandbox;
        eventually("processes of the replaced fixture exit", || {
            let using = processes_using(sandbox.path());
            end_observers(&using);
            Ok(using.is_empty().then_some(()))
        })?;
        let observer_held = sandbox.lease.lock().unwrap().take().is_some();
        for path in sandbox.fixture_entries()? {
            if path.symlink_metadata()?.is_dir() {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
            }
        }
        let entries = std::fs::read_dir(self.copy.path())?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        copy_fixture(&entries, sandbox.path())?;
        if observer_held {
            sandbox.hold_observer()?;
        }
        Ok(())
    }
}

impl Sandbox {
    pub fn path(&self) -> &Path {
        self.scratch.as_ref().expect("open sandbox").path()
    }

    /// Capture a fixture after its processes and database handles have closed.
    pub fn snapshot(&self) -> Result<FixtureSnapshot<'_>> {
        self.wait_for_children()?;
        let parent = self.path().join(SNAPSHOTS);
        std::fs::create_dir_all(&parent)?;
        let copy = tempfile::tempdir_in(parent)?;
        copy_fixture(&self.fixture_entries()?, copy.path())?;
        Ok(FixtureSnapshot {
            sandbox: self,
            copy,
        })
    }

    fn fixture_entries(&self) -> std::io::Result<Vec<std::path::PathBuf>> {
        std::fs::read_dir(self.path())?
            .filter_map(|entry| match entry {
                Ok(entry) if entry.file_name() == ".lease" || entry.file_name() == SNAPSHOTS => {
                    None
                }
                entry => Some(entry.map(|entry| entry.path())),
            })
            .collect()
    }

    fn wait_for_children(&self) -> Result {
        eventually("fixture processes exit before copying state", || {
            Ok(processes_using(self.path()).is_empty().then_some(()))
        })
    }

    /// Holds the lease of the `ktask-dev` instance observer, so that no observer starts in
    /// this sandbox until the test releases it or the sandbox goes. Without it an observer
    /// that settles or relaunches an attempt takes the workspace lease from the test's next
    /// command. Holding again takes the lease on the lock file as it is now, which matters
    /// after a test removed the state directory.
    pub fn hold_observer(&self) -> Result {
        let mut lease = self.lease.lock().unwrap();
        lease.take();
        *lease = Some(hold_observer(&self.path().join("state/ktask-dev"))?);
        Ok(())
    }

    /// Runs `command` with the lease free, as `ktask shutdown` waits for the observer's
    /// lease, and holds it again afterwards when the sandbox held it before.
    pub fn without_observer_hold<T>(&self, command: impl FnOnce() -> T) -> Result<T> {
        // The lock is not held while the command runs: a command that panics must not
        // poison it for the sandbox's drop.
        let held = self.lease.lock().unwrap().take();
        if let Some(lease) = &held {
            lease.unlock()?;
        }
        let output = command();
        if let Some(lease) = &held {
            lease.try_lock()?;
        }
        *self.lease.lock().unwrap() = held;
        Ok(output)
    }

    /// Lets the instance observer start from now on.
    pub fn release_observer(&self) {
        self.lease.lock().unwrap().take();
    }

    pub fn signal_process(
        &self,
        signal: nix::sys::signal::Signal,
        matches: impl Fn(&str) -> bool,
    ) -> Result {
        let selected: Vec<_> = processes_using(self.path())
            .into_iter()
            .filter(|(_, command)| matches(command))
            .collect();
        let [(pid, _)] = selected.as_slice() else {
            return Err(format!("Expected one fixture process, found {}", selected.len()).into());
        };
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(*pid), signal)?;
        Ok(())
    }

    fn release(&mut self) -> Result {
        self.release_observer();
        let Some(scratch) = self.scratch.take() else {
            return Ok(());
        };
        // A queue may intentionally remain waiting for its owner when a test ends.
        // End only this sandbox's persistent instance observer. The leak assertion
        // below still requires every runner, guardian, and worker to exit.
        let stray = eventually("processes left by the test exit", || {
            let stray = processes_using(scratch.path());
            // The last CLI process may still be handing off its detached observer.
            end_observers(&stray);
            Ok(stray.is_empty().then_some(()))
        });
        let result = if stray.is_err() {
            let stray = processes_using(scratch.path());
            for (pid, _) in &stray {
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(*pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            let list: Vec<String> = stray
                .iter()
                .map(|(pid, cmd)| format!("{pid} {cmd}"))
                .collect();
            Err(format!("test left processes running:\n{}", list.join("\n")).into())
        } else {
            Ok(())
        };
        scratch.close()?;
        result
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            if thread::panicking() {
                eprintln!("{error}");
            } else {
                panic!("{error}");
            }
        }
    }
}

/// Tells the instance observers among `processes` to stop.
fn end_observers(processes: &[(i32, String)]) {
    for (pid, command) in processes {
        if command.trim_end().ends_with(" __observer") {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(*pid),
                nix::sys::signal::Signal::SIGTERM,
            );
        }
    }
}

/// Live processes, other than this one, whose command line, working directory or HOME is
/// inside `dir`.
fn processes_using(dir: &Path) -> Vec<(i32, String)> {
    let me = std::process::id() as i32;
    let needle = dir.to_string_lossy().into_owned();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|&pid| pid != me)
        .filter_map(|pid| {
            let proc = Path::new("/proc").join(pid.to_string());
            let cmdline = std::fs::read(proc.join("cmdline")).ok()?;
            let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            let uses = cmdline.contains(&needle)
                || std::fs::read_link(proc.join("cwd")).is_ok_and(|cwd| cwd.starts_with(dir))
                || std::fs::read(proc.join("environ")).is_ok_and(|environ| {
                    environ
                        .split(|&b| b == 0)
                        .find_map(|var| var.strip_prefix(b"HOME="))
                        .is_some_and(|home| {
                            Path::new(&*String::from_utf8_lossy(home)).starts_with(dir)
                        })
                });
            (uses && !exited(pid)).then_some((pid, cmdline))
        })
        .collect()
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}
