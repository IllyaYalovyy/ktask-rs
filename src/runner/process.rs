//! A small worker guardian: stdin is a lifeline, not a terminal. Losing the supervisor
//! stops the entire child process group before releasing its workspace/scratch leases.
use super::evidence::{ArtifactTarget, archive_artifacts};
use crate::{
    instance::Instance,
    resource::{Breach, Limit},
    runner::callback::{Capability, Server},
    scratch::Scratch,
    storage::{Error, Result},
};
use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{self, BufRead, Read, Write},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Invocation {
    pub executable: PathBuf,
    pub args: Vec<String>,
    /// Provider settings for this turn only, such as a read-only permission policy.
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default)]
    pub unset_env: Vec<String>,
    #[serde(default)]
    pub scratch_limits: Option<(u64, u64)>,
    /// A turn with staged input counts its outer scratch and its worker scratch together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scratch_scope: Option<PathBuf>,
    /// How long the command may run after the guardian successfully spawns it.
    /// Guardian setup and post-exit cleanup are outside this budget.
    #[serde(default)]
    pub time_limit_ms: Option<u64>,
    /// Dependency probes wait for the supervisor's startup acknowledgment.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) probe_start: bool,
    /// A clock a test of the Development instance steps: the file holds the milliseconds
    /// that have passed, and the time limit counts only those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stepped_clock: Option<PathBuf>,
    pub cwd: PathBuf,
    pub prompt: String,
    pub schema: Option<serde_json::Value>,
    pub scratch_root: PathBuf,
    /// Artifact admission is owned by the guardian before it deletes scratch.
    #[serde(default)]
    pub artifact_target: Option<ArtifactTarget>,
    pub worker_lock: PathBuf,
    pub callback: Option<Capability>,
    /// Set for read-only turns: the provider runs inside it.
    #[serde(default)]
    pub sandbox: Option<super::sandbox::Sandbox>,
}

impl Invocation {
    /// A plain command under the guardian: no prompt, schema, artifacts, callback or sandbox.
    pub fn new(
        executable: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        scratch_root: PathBuf,
        worker_lock: PathBuf,
    ) -> Self {
        Self {
            executable,
            args,
            env: Vec::new(),
            unset_env: Vec::new(),
            scratch_limits: None,
            scratch_scope: None,
            time_limit_ms: None,
            probe_start: false,
            stepped_clock: None,
            cwd,
            prompt: String::new(),
            schema: None,
            scratch_root,
            artifact_target: None,
            worker_lock,
            callback: None,
            sandbox: None,
        }
    }
}

/// Use the isolated guardian so descendants cannot retain pipes or outlive cancellation.
/// `supervisor` is the supervisor's recorded executable, which runs the guardian. With a
/// `fixture_clock` (see [`fixture_clock`]) the turn times out when that file exists, and
/// never before.
pub fn capture_readonly(
    supervisor: &std::path::Path,
    spec: &Invocation,
    cancelled: &AtomicBool,
    timeout: Duration,
    fixture_clock: Option<PathBuf>,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    capture(supervisor, spec, timeout, fixture_clock, || {
        Ok(!cancelled.load(Ordering::Relaxed))
    })
}

pub(super) fn capture_readonly_while(
    supervisor: &std::path::Path,
    spec: &Invocation,
    timeout: Duration,
    continue_turn: impl FnMut() -> Result<bool>,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    capture(supervisor, spec, timeout, None, continue_turn)
}

fn capture(
    supervisor: &std::path::Path,
    spec: &Invocation,
    timeout: Duration,
    fixture_clock: Option<PathBuf>,
    mut continue_turn: impl FnMut() -> Result<bool>,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut worker = Worker::spawn(supervisor, spec)?;
    let clock = match fixture_clock {
        Some(ready) => CheckClock::Fixture(ready),
        None => CheckClock::Monotonic(Instant::now()),
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    loop {
        let cancelled = !continue_turn()?;
        if cancelled || clock.elapsed() >= timeout {
            worker.join()?;
            let reason = if cancelled {
                "Read-only turn cancelled".into()
            } else {
                format!("Read-only turn timed out after {timeout:?}")
            };
            return Err(Error::Conflict(reason));
        }
        match worker.receive(Duration::from_millis(25))? {
            Received::Idle => {}
            Received::Output { stream, bytes } => {
                let output = if stream == "stdout" {
                    &mut stdout
                } else {
                    &mut stderr
                };
                if output.len() + bytes.len() > 8 * 1024 * 1024 {
                    worker.join()?;
                    return Err(Error::Conflict("Read-only response exceeds limit".into()));
                }
                output.extend(bytes);
            }
            Received::Exited(code) => return Ok((code, stdout, stderr)),
            Received::Note(_) => {}
            Received::Failed(error) => return Err(worker.failure(error)),
            Received::Disconnected => {
                return Err(Error::Conflict("Read-only worker disconnected".into()));
            }
        }
    }
}

/// A local prerequisite probe under the same guardian and descendant cleanup as workers.
#[cfg(test)]
pub(crate) fn fixture_supervisor() -> Result<PathBuf> {
    std::env::current_exe()?
        .ancestors()
        .skip(1)
        .map(|directory| directory.join("ktask-dev"))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| Error::Conflict("The built ktask-dev fixture is missing".into()))
}

const PROBE_START_ACK: u8 = 1;
const PROBE_START_TIMEOUT: Duration = Duration::from_secs(10);

/// Bound the producer in the guardian and collect its receipt after cleanup.
pub fn capture_probe(
    supervisor: &std::path::Path,
    spec: &Invocation,
    timeout: Duration,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    const LIMIT: usize = 4096;
    let mut spec = spec.clone();
    spec.probe_start = true;
    spec.time_limit_ms = Some(timeout.as_millis().try_into().unwrap_or(u64::MAX));
    // A test of the Development instance may step a probe's time itself; no other
    // instance honours the clock.
    if spec.stepped_clock.is_none() {
        spec.stepped_clock = std::env::var_os("KTASK_TEST_PROBE_CLOCK").map(PathBuf::from);
    }
    let mut worker = Worker::spawn(supervisor, &spec)?;
    worker.confirm_probe_start(PROBE_START_TIMEOUT)?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    loop {
        match worker.receive(Duration::from_millis(20))? {
            Received::Idle => {}
            Received::Output { stream, bytes } => {
                let output = if stream == "stdout" {
                    &mut stdout
                } else {
                    &mut stderr
                };
                if output.len().saturating_add(bytes.len()) > LIMIT {
                    worker.join()?;
                    return Err(Error::Conflict(
                        "Dependency probe output exceeds 4 KiB".into(),
                    ));
                }
                output.extend(bytes);
            }
            Received::Exited(_) if worker.timed_out() => {
                return Err(Error::Conflict(format!(
                    "Dependency probe timed out after {} seconds",
                    timeout.as_secs()
                )));
            }
            Received::Exited(code) => return Ok((code, stdout, stderr)),
            Received::Note(_) => {}
            Received::Failed(error) => return Err(worker.failure(error)),
            Received::Disconnected => {
                return Err(Error::Conflict(
                    "Dependency probe guardian disconnected".into(),
                ));
            }
        }
    }
}
#[derive(Serialize, Deserialize)]
pub enum Message {
    ProbeReady,
    Output {
        stream: String,
        bytes: Vec<u8>,
    },
    /// Housekeeping after the command exited that the owner should see.
    Note(String),
    Exit {
        code: i32,
        /// The guardian stopped the command at its time limit.
        #[serde(default)]
        timed_out: bool,
        /// The most `(bytes, entries)` of managed scratch the guardian measured.
        #[serde(default)]
        scratch_peak: (u64, u64),
    },
    Error(String),
    /// A storage limit stopped the worker; the scratch summary was taken before cleanup.
    Breach(Breach),
}

/// A guardian may finish cleanup while its supervisor is not draining stdout.
/// This status survives a full pipe or a partial final protocol frame.
pub enum WorkerResult {
    Delivered,
    ResourceUndelivered(ResourceKind),
}

#[derive(Clone, Copy)]
pub enum ResourceKind {
    Scratch,
    Delivery,
}
impl ResourceKind {
    fn from_reason(reason: &str) -> Self {
        if reason.contains("managed scratch exceeded") {
            Self::Scratch
        } else {
            Self::Delivery
        }
    }

    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Scratch => 75,
            Self::Delivery => 77,
        }
    }

    fn from_exit_code(code: Option<i32>) -> Option<Self> {
        match code {
            Some(75) => Some(Self::Scratch),
            Some(77) => Some(Self::Delivery),
            _ => None,
        }
    }

    fn incomplete_reason(self) -> &'static str {
        match self {
            Self::Scratch => {
                "Resource limit: managed scratch exceeded; worker stopped and its scratch deleted, and captured evidence retained, but guardian output delivery was incomplete. Raise the scratch limit, then resume for fresh verification"
            }
            Self::Delivery => {
                "Resource limit: guardian output delivery incomplete; worker stopped and captured evidence retained. Restore delivery capacity, then resume for fresh verification"
            }
        }
    }
}
/// An owner's exclusive lock. Dropping it unlocks explicitly: a child forked by another
/// thread shares the lock until it execs, and closing our descriptor alone would leave
/// the lock held for that moment.
pub struct Lease(File);

impl std::ops::Deref for Lease {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

impl std::ops::DerefMut for Lease {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.0
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) const WORKSPACE_BUSY: &str = "Workspace is already owned by a runner/worker";

/// Takes ownership: an exclusive lock held for the owner's lifetime. Status checks
/// ([`inspect`]) hold a shared lock for an instant, so contention from them is retried;
/// only an exclusive holder is another owner.
pub fn lock(path: &std::path::Path) -> Result<Lease> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Lease(file)),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        match file.try_lock_shared() {
            Ok(()) => file.unlock()?,
            Err(TryLockError::WouldBlock) => {
                return Err(Error::Conflict(WORKSPACE_BUSY.into()));
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        if Instant::now() >= deadline {
            return Err(Error::Conflict(format!(
                "A ktask status check held {} for 10s; retry",
                path.display()
            )));
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// Read-only ownership check: None while an owner holds the lock, else `read`'s result.
/// The shared lock never blocks another check, and keeps owners out while `read` runs.
pub fn inspect<T>(file: &File, read: impl FnOnce(&File) -> io::Result<T>) -> io::Result<Option<T>> {
    match file.try_lock_shared() {
        Ok(()) => {
            let result = read(file);
            file.unlock()?;
            result.map(Some)
        }
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}
pub fn stopped() -> io::Result<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&flag))?;
    }
    Ok(flag)
}
struct Group(Child);
impl Group {
    fn stop(&mut self) -> io::Result<()> {
        // Also kill background descendants after the direct child has exited.
        let _ = killpg(Pid::from_raw(self.0.id() as i32), Signal::SIGKILL);
        self.0.wait()?;
        reap_descendants()?;
        Ok(())
    }
}
fn reap_descendants() -> io::Result<()> {
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    // Subreaper adoption also catches a child that starts its own process group/session.
    // /proc reports OUR live children; never kill a stored/reused PID from a database.
    let children = format!("/proc/self/task/{}/children", std::process::id());
    loop {
        for pid in std::fs::read_to_string(&children)?
            .split_whitespace()
            .filter_map(|s| s.parse::<i32>().ok())
        {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
        match waitpid(Pid::from_raw(-1), Some(WaitPidFlag::WNOHANG)) {
            Err(nix::errno::Errno::ECHILD) => return Ok(()),
            Err(nix::errno::Errno::EINTR) => {}
            Err(error) => return Err(io::Error::other(error)),
            Ok(WaitStatus::StillAlive) => thread::sleep(Duration::from_millis(10)),
            Ok(_) => {}
        }
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
fn send(message: &Message) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, message)?;
    writeln!(stdout)?;
    stdout.flush()
}
fn reader(
    stream: &'static str,
    mut input: impl Read + Send + 'static,
    tx: mpsc::SyncSender<Message>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut bytes = [0; 4096];
        loop {
            match input.read(&mut bytes) {
                Ok(0) => break,
                Ok(n) => {
                    if tx
                        .send(Message::Output {
                            stream: stream.into(),
                            bytes: bytes[..n].to_vec(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Message::Error(e.to_string()));
                    break;
                }
            }
        }
    })
}
/// The scratch limits in force: those the supervisor passed, else the fallback.
fn scratch_limits(passed: Option<(u64, u64)>) -> (u64, u64) {
    passed.unwrap_or_else(crate::resource::fallback_scratch)
}

/// What filled a breached scratch directory. The worker is stopped; nothing is deleted yet.
fn scratch_breach(path: &std::path::Path, passed: Option<(u64, u64)>) -> Breach {
    let (byte_limit, entry_limit) = scratch_limits(passed);
    let summary = crate::resource::summarize(path);
    let (limit, configured, measured) = if summary.bytes > byte_limit {
        (Limit::ScratchBytes, byte_limit, summary.bytes)
    } else {
        (Limit::ScratchEntries, entry_limit, summary.entries)
    };
    Breach {
        limit,
        configured,
        measured,
        cause: summary.cause(),
        summary: summary.render(),
        reason: format!(
            "Resource limit: managed scratch exceeded {byte_limit} bytes or {entry_limit} entries; the guardian stopped the worker and deleted its scratch, and work and captured evidence are retained. Raise the scratch limit, then resume"
        ),
    }
}

enum CheckClock {
    Monotonic(Instant),
    /// Integration fixtures advance time only after the check has written its output: the
    /// command says in this file how long it has run, in milliseconds, or with an empty
    /// file that it has run longer than any limit.
    Fixture(PathBuf),
    /// A fixture steps time itself: the file holds the milliseconds that have passed, and
    /// the command is timed from what it held when the command started.
    Stepped {
        now: PathBuf,
        started_ms: u64,
    },
}

/// Whether a test of the Development instance decides when the time of a check is up, by
/// creating a file, so that no check of its fixtures is timed by the host's clock.
pub(super) fn fixture_clock(instance: Instance) -> bool {
    instance == Instance::Development
        && std::env::var("KTASK_TEST_CHECK_CLOCK").is_ok_and(|value| value == "1")
}

impl CheckClock {
    /// `KTASK_TEST_CHECK_CLOCK` is `1` for a clock the check itself advances, or the path of
    /// a clock the test steps.
    fn start(
        instance: Instance,
        scratch: &std::path::Path,
        probe: bool,
        stepped: Option<&std::path::Path>,
    ) -> Self {
        let fixture = (!probe && instance == Instance::Development)
            .then(|| std::env::var_os("KTASK_TEST_CHECK_CLOCK"))
            .flatten()
            .or_else(|| {
                stepped
                    .filter(|_| instance == Instance::Development)
                    .map(|now| now.as_os_str().to_owned())
            });
        match fixture {
            Some(advanced) if advanced == "1" => Self::Fixture(scratch.join("check-clock-ready")),
            Some(now) => {
                let now = PathBuf::from(now);
                Self::Stepped {
                    started_ms: stepped_ms(&now),
                    now,
                }
            }
            None => Self::Monotonic(Instant::now()),
        }
    }

    fn elapsed(&self) -> Duration {
        match self {
            Self::Monotonic(started) => started.elapsed(),
            Self::Fixture(ready) => match std::fs::read_to_string(ready) {
                Ok(ran) => ran
                    .trim()
                    .parse()
                    .map_or(Duration::MAX, Duration::from_millis),
                Err(_) => Duration::ZERO,
            },
            Self::Stepped { now, started_ms } => {
                Duration::from_millis(stepped_ms(now).saturating_sub(*started_ms))
            }
        }
    }
}

/// The milliseconds a stepped fixture clock holds; none have passed until it is written.
fn stepped_ms(now: &std::path::Path) -> u64 {
    std::fs::read_to_string(now)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

fn await_probe_start(spec: &Invocation, stdin: &io::Stdin) -> io::Result<()> {
    if !spec.probe_start {
        return Ok(());
    }
    // The supervisor may reap a stalled guardian until it sends the ack.
    send(&Message::ProbeReady)?;
    let mut ack = [0];
    stdin.lock().read_exact(&mut ack)?;
    if ack != [PROBE_START_ACK] {
        return Err(io::Error::other(
            "Invalid dependency probe startup acknowledgment",
        ));
    }
    Ok(())
}

pub fn worker(instance: Instance) -> Result<WorkerResult> {
    nix::sys::prctl::set_child_subreaper(true).map_err(io::Error::other)?;
    // An integration fixture that holds the store locked says how long to wait for it.
    if instance == Instance::Development
        && let Some(wait) = std::env::var("KTASK_TEST_BUSY_TIMEOUT_MS")
            .ok()
            .and_then(|wait| wait.parse().ok())
    {
        crate::storage::set_fixture_busy_timeout(Duration::from_millis(wait));
    }
    let stop = stopped()?;
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = String::new();
    input.by_ref().take(32 * 1024 * 1024).read_line(&mut line)?;
    let spec: Invocation = serde_json::from_str(&line).map_err(io::Error::other)?;
    drop(input);
    let mut lease = lock(&spec.worker_lock)?;
    if lease.metadata()?.len() != 0 {
        let mut marker = Vec::new();
        lease.read_to_end(&mut marker)?;
        stop_orphaned_workers(&marker)?;
        lease.set_len(0)?;
        io::Seek::rewind(&mut *lease)?;
    }
    let scratch = Scratch::new(&spec.scratch_root)?;
    let scratch_scope = spec.scratch_scope.as_deref().unwrap_or(scratch.path());
    // If this guardian dies without cleanup, the next lease holder finds and stops its
    // workers by this scratch directory, which every worker inherits as TMPDIR.
    writeln!(&mut *lease, "guardian {}", std::process::id())?;
    lease.write_all(b"scratch ")?;
    lease.write_all(scratch.path().as_os_str().as_encoded_bytes())?;
    lease.write_all(b"\n")?;
    lease.sync_all()?;
    await_probe_start(&spec, &stdin)?;
    let artifact_dir = scratch.path().join("artifacts");
    if spec.artifact_target.is_some() {
        std::fs::create_dir(&artifact_dir)?;
    }
    let callback = spec
        .callback
        .map(|capability| Server::start(scratch.path(), capability))
        .transpose()?;
    let mut command = match &spec.sandbox {
        Some(sandbox) => sandbox.command(&spec.executable, scratch.path()),
        None => Command::new(&spec.executable),
    };
    command
        .args(&spec.args)
        .envs(spec.env.iter().map(|(key, value)| (key, value)))
        .current_dir(&spec.cwd)
        .env("TMPDIR", scratch.path())
        .env("KTASK_WORKER_CALLBACK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for key in &spec.unset_env {
        command.env_remove(key);
    }
    if spec.artifact_target.is_some() {
        command.env("KTASK_ARTIFACT_DIR", &artifact_dir);
    } else {
        command.env_remove("KTASK_ARTIFACT_DIR");
    }
    if let Some(callback) = &callback {
        command.env("KTASK_CALLBACK_DIR", callback.path());
    } else {
        command.env_remove("KTASK_CALLBACK_DIR");
    }
    if let Some(schema) = &spec.schema {
        let path = scratch.path().join("response-schema.json");
        std::fs::write(&path, serde_json::to_vec(schema).map_err(io::Error::other)?)?;
        command.arg("--output-schema").arg(path);
    }
    let mut child = Group(command.spawn()?);
    let timer = spec.time_limit_ms.map(|limit| {
        (
            CheckClock::start(
                instance,
                scratch.path(),
                spec.probe_start,
                spec.stepped_clock.as_deref(),
            ),
            Duration::from_millis(limit),
        )
    });
    let mut timed_out = false;
    let mut child_input = child.0.stdin.take().expect("piped stdin");
    let writer = thread::spawn(move || {
        let _ = child_input.write_all(spec.prompt.as_bytes());
    });
    let (tx, rx) = mpsc::sync_channel(32);
    // Keep the process monitor independent of a supervisor stalled on its pipe.
    // This queue bounds pending delivery instead of spooling it to disk.
    let (outbound, pending) = mpsc::sync_channel(32);
    let (delivery_done, delivered) = mpsc::channel();
    thread::spawn(move || {
        let result = pending.into_iter().try_for_each(|message| send(&message));
        let _ = delivery_done.send(result);
    });
    let stdout = reader(
        "stdout",
        child.0.stdout.take().expect("piped stdout"),
        tx.clone(),
    );
    let stderr = reader("stderr", child.0.stderr.take().expect("piped stderr"), tx);
    let parent_gone = Arc::clone(&stop);
    thread::spawn(move || {
        let mut byte = [0];
        // Supervisor never writes again. EOF or any control byte requests cancellation.
        let _ = io::stdin().read(&mut byte);
        parent_gone.store(true, Ordering::Relaxed);
    });
    let mut code = None;
    let mut disconnected = false;
    let mut quota = None;
    let mut peak = (0, 0);
    let mut last_scan = Instant::now();
    let mut pending_message = None;
    let mut blocked_since = None;
    while !disconnected || code.is_none() || pending_message.is_some() {
        if quota.is_none() && last_scan.elapsed() >= Duration::from_millis(250) {
            last_scan = Instant::now();
            quota = capacity(scratch_scope, spec.scratch_limits, &mut peak)?;
            if quota.is_some() {
                child.stop()?;
                code.get_or_insert(130);
            }
        }
        if stop.load(Ordering::Relaxed) {
            child.stop()?;
            code.get_or_insert(130);
        }
        if code.is_none()
            && let Some(status) = child.0.try_wait()?
        {
            code = Some(status.code().unwrap_or(130));
            child.stop()?;
        }
        // After the exit check: a command that has already ended was in time.
        if code.is_none()
            && timer
                .as_ref()
                .is_some_and(|(clock, limit)| clock.elapsed() >= *limit)
        {
            timed_out = true;
            child.stop()?;
            code = Some(130);
        }
        if let Some(message) = pending_message.take()
            && quota.is_none()
        {
            match outbound.try_send(message) {
                Ok(()) => blocked_since = None,
                Err(mpsc::TrySendError::Full(message)) => {
                    pending_message = Some(message);
                    if blocked_since.get_or_insert_with(Instant::now).elapsed()
                        >= Duration::from_secs(2)
                    {
                        quota = Some(Quota::Reason("Resource limit: guardian output delivery stalled; captured evidence retained. Resume after restoring delivery capacity".into()));
                        pending_message = None;
                        child.stop()?;
                        code.get_or_insert(130);
                    }
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        }
        if disconnected || pending_message.is_some() {
            thread::sleep(Duration::from_millis(25));
            continue;
        }
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(message) => {
                if quota.is_none() {
                    pending_message = Some(message);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => disconnected = true,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    // Pipes may close before the child finishes. The loop above keeps sampling
    // scratch until the process group has stopped, even without more output.
    child.stop()?;
    writer
        .join()
        .map_err(|_| io::Error::other("stdin writer panicked"))?;
    stdout
        .join()
        .map_err(|_| io::Error::other("stdout reader panicked"))?;
    stderr
        .join()
        .map_err(|_| io::Error::other("stderr reader panicked"))?;
    if quota.is_none() {
        quota = capacity(scratch_scope, spec.scratch_limits, &mut peak)?;
    }
    // The scratch is summarized while it is whole: a breach is diagnosed from this.
    let final_error = quota.map(|quota| match quota {
        Quota::Scratch => Final::Breach(scratch_breach(scratch_scope, spec.scratch_limits)),
        Quota::Reason(reason) => Final::Text(reason),
    });
    // The producer has stopped: archiving its evidence completes or degrades with a note.
    let note = spec
        .artifact_target
        .as_ref()
        .and_then(|target| archive_artifacts(&artifact_dir, target));
    if let Some(note) = note {
        let _ = enqueue_final(&outbound, Message::Note(note));
    }
    drop(callback);
    scratch.close()?;
    lease.set_len(0)?;
    lease.sync_all()?;
    if let Some(error) = final_error {
        let resource = error.kind();
        return Ok(finish_delivery(
            outbound,
            delivered,
            error.message(),
            resource,
        ));
    }
    Ok(finish_delivery(
        outbound,
        delivered,
        Message::Exit {
            code: code.unwrap_or(130),
            timed_out,
            scratch_peak: peak,
        },
        ResourceKind::Delivery,
    ))
}

/// The capacity limit a worker has exceeded, if any. `peak` keeps the most scratch seen.
fn capacity(
    scratch: &std::path::Path,
    limits: Option<(u64, u64)>,
    peak: &mut (u64, u64),
) -> io::Result<Option<Quota>> {
    let (byte_limit, entry_limit) = scratch_limits(limits);
    let (bytes, entries) = crate::resource::scratch_usage(scratch, byte_limit, entry_limit)?;
    *peak = (peak.0.max(bytes), peak.1.max(entries));
    Ok((bytes > byte_limit || entries > entry_limit).then_some(Quota::Scratch))
}

/// Why the guardian stopped a worker for capacity.
enum Quota {
    Scratch,
    Reason(String),
}

/// The guardian's last message when the work did not simply exit.
enum Final {
    Text(String),
    Breach(Breach),
}

impl Final {
    fn kind(&self) -> ResourceKind {
        match self {
            Self::Text(reason) => ResourceKind::from_reason(reason),
            Self::Breach(_) => ResourceKind::Scratch,
        }
    }

    fn message(self) -> Message {
        match self {
            Self::Text(reason) => Message::Error(reason),
            Self::Breach(breach) => Message::Breach(breach),
        }
    }
}

fn finish_delivery(
    outbound: mpsc::SyncSender<Message>,
    delivered: mpsc::Receiver<io::Result<()>>,
    final_message: Message,
    resource: ResourceKind,
) -> WorkerResult {
    if enqueue_final(&outbound, final_message).is_err() {
        return WorkerResult::ResourceUndelivered(resource);
    }
    drop(outbound);
    if wait_for_delivery(delivered).is_ok() {
        WorkerResult::Delivered
    } else {
        WorkerResult::ResourceUndelivered(resource)
    }
}

fn wait_for_delivery(delivered: mpsc::Receiver<io::Result<()>>) -> io::Result<()> {
    delivered
        .recv_timeout(Duration::from_secs(2))
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => {
                io::Error::new(io::ErrorKind::TimedOut, "guardian delivery stalled")
            }
            mpsc::RecvTimeoutError::Disconnected => {
                io::Error::new(io::ErrorKind::BrokenPipe, "guardian delivery disconnected")
            }
        })?
}

fn enqueue_final(outbound: &mpsc::SyncSender<Message>, message: Message) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut message = message;
    loop {
        match outbound.try_send(message) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "guardian delivery disconnected",
                ));
            }
            Err(mpsc::TrySendError::Full(pending)) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "guardian delivery stalled",
                    ));
                }
                message = pending;
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

pub struct Worker {
    child: Child,
    messages: mpsc::Receiver<Message>,
    /// A message read ahead while collecting a batch of output.
    pending: Option<Message>,
    reader: Option<thread::JoinHandle<()>>,
    /// The limit breach the guardian reported, for [`Self::failure`].
    breach: Option<Breach>,
    timed_out: bool,
    scratch_peak: (u64, u64),
}

/// One step of a guardian's message stream, as [`Worker::receive`] reports it.
pub enum Received {
    /// Nothing arrived within the wait.
    Idle,
    Output {
        stream: String,
        bytes: Vec<u8>,
    },
    /// Housekeeping after the exit that the owner should see.
    Note(String),
    /// The worker exited with this code; the guardian has been joined.
    Exited(i32),
    /// The guardian reported a protocol or I/O error; it has not been joined yet.
    Failed(String),
    /// The guardian closed its stream without an exit; it has been joined.
    Disconnected,
}
impl Worker {
    pub fn spawn(executable: &std::path::Path, spec: &Invocation) -> Result<Self> {
        let spawned = Command::new(executable)
            .arg("__worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = spawned?;
        let mut input = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        // The reader keeps draining the pipe while the supervisor waits on a busy shared
        // database, which under many concurrent projects can block a commit for seconds. The
        // bound (1,024 chunks, each at most one 4 KiB read plus framing) keeps memory finite; a supervisor that truly
        // stops consuming still fills it and the guardian's two-second stall rule applies.
        let (tx, messages) = mpsc::sync_channel(1024);
        let reader = thread::spawn(move || {
            for line in io::BufReader::new(stdout).lines() {
                let message = line
                    .map_err(|e| e.to_string())
                    .and_then(|line| serde_json::from_str(&line).map_err(|e| e.to_string()));
                if tx.send(message.unwrap_or_else(Message::Error)).is_err() {
                    break;
                }
            }
        });
        let mut worker = Self {
            child,
            messages,
            pending: None,
            reader: Some(reader),
            breach: None,
            timed_out: false,
            scratch_peak: (0, 0),
        };
        // Retain stdin in Child as the lifeline; Drop closes it before wait.
        let sent = serde_json::to_writer(&mut input, spec)
            .map_err(io::Error::other)
            .and_then(|_| writeln!(input))
            .and_then(|_| input.flush());
        worker.child.stdin = Some(input);
        sent?;
        Ok(worker)
    }
    pub fn stop(&mut self) {
        self.child.stdin.take();
    }

    fn confirm_probe_start(&mut self, timeout: Duration) -> Result<()> {
        let reason = match self.messages.recv_timeout(timeout) {
            Ok(Message::ProbeReady) => {
                let input = self.child.stdin.as_mut().expect("probe lifeline");
                input.write_all(&[PROBE_START_ACK])?;
                return Ok(input.flush()?);
            }
            Ok(Message::Error(error)) => return Err(self.failure(error)),
            Err(mpsc::RecvTimeoutError::Timeout) => format!(
                "Dependency probe guardian did not start after {} seconds",
                timeout.as_secs()
            ),
            _ => "Dependency probe guardian disconnected before starting".into(),
        };
        // No subprocess is allowed before the ack. The probe's scratch owner
        // can safely clean up anything the guardian created during setup.
        self.child.kill()?;
        Err(Error::Conflict(reason))
    }

    /// The worker message pump: waits up to `wait` for the next guardian message. Final
    /// messages join the guardian first, so its cleanup has finished when they return.
    pub fn receive(&mut self, wait: Duration) -> Result<Received> {
        let message = match self.pending.take() {
            Some(message) => Ok(message),
            None => self.messages.recv_timeout(wait),
        };
        Ok(match message {
            Ok(Message::ProbeReady) => {
                Received::Failed("Unexpected dependency probe startup notification".into())
            }
            Ok(Message::Output { stream, bytes }) => Received::Output { stream, bytes },
            Ok(Message::Note(note)) => Received::Note(note),
            Ok(Message::Exit {
                code,
                timed_out,
                scratch_peak,
            }) => {
                self.timed_out = timed_out;
                self.scratch_peak = scratch_peak;
                self.join()?;
                Received::Exited(code)
            }
            Ok(Message::Error(message)) => Received::Failed(message),
            Ok(Message::Breach(breach)) => {
                let reason = breach.reason.clone();
                self.breach = Some(breach);
                Received::Failed(reason)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Received::Idle,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.join()?;
                Received::Disconnected
            }
        })
    }

    /// Whether the command the guardian reported as [`Received::Exited`] was stopped at its
    /// [`Invocation::time_limit_ms`].
    pub fn timed_out(&self) -> bool {
        self.timed_out
    }

    /// The most `(bytes, entries)` of managed scratch the exited worker used.
    pub fn scratch_peak(&self) -> (u64, u64) {
        self.scratch_peak
    }

    /// Output already queued behind the last message, without waiting. Any other message
    /// is kept for the next [`Self::receive`].
    pub fn queued_output(&mut self) -> Option<(String, Vec<u8>)> {
        if self.pending.is_some() {
            return None;
        }
        match self.messages.try_recv() {
            Ok(Message::Output { stream, bytes }) => Some((stream, bytes)),
            Ok(other) => {
                self.pending = Some(other);
                None
            }
            Err(_) => None,
        }
    }

    /// The error for a guardian that reported `message`: a partial final frame is a protocol
    /// error, but the guardian's exit status still carries a resource pause after cleanup.
    pub fn failure(&mut self, message: String) -> Error {
        let breach = self.breach.take();
        match self.join() {
            Err(error) if super::resource_limit(&error).is_some() => error,
            _ => breach.map_or(Error::Conflict(message), |breach| {
                Error::Breach(Box::new(breach))
            }),
        }
    }
    pub fn join(&mut self) -> Result<()> {
        self.stop();
        let status = loop {
            while self.messages.try_recv().is_ok() {}
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            thread::sleep(Duration::from_millis(10));
        };
        if let Some(reader) = self.reader.take() {
            while !reader.is_finished() {
                while self.messages.try_recv().is_ok() {}
                thread::sleep(Duration::from_millis(5));
            }
            reader
                .join()
                .map_err(|_| io::Error::other("worker reader panicked"))?;
        }
        require_exit(status)
    }
}
fn require_exit(status: std::process::ExitStatus) -> Result<()> {
    if let Some(resource) = ResourceKind::from_exit_code(status.code()) {
        Err(Error::Conflict(resource.incomplete_reason().into()))
    } else if status.success() {
        Ok(())
    } else {
        Err(Error::Conflict(
            "Worker guardian failed; work preserved, inspect runner log before retry".into(),
        ))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

/// Stop the workers of a guardian that died without cleaning up. They are found by the
/// scratch directory its marker names (every worker's TMPDIR), never by a stored PID.
/// The caller holds the worker lock, so no live guardian owns them.
pub fn stop_orphaned_workers(marker: &[u8]) -> Result<usize> {
    use std::os::unix::ffi::OsStrExt;
    let Some(scratch) = marker
        .split(|&b| b == b'\n')
        .find_map(|line| line.strip_prefix(b"scratch "))
        .filter(|path| !path.is_empty())
    else {
        return Ok(0);
    };
    let wanted = [b"TMPDIR=".as_slice(), scratch].concat();
    let mut stopped = 0;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut found = 0;
        for entry in std::fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<i32>().ok())
            else {
                continue;
            };
            let Ok(environ) = std::fs::read(entry.path().join("environ")) else {
                continue;
            };
            if environ
                .split(|&b| b == 0)
                .any(|var| var == wanted.as_slice())
                && pid != std::process::id() as i32
            {
                found += 1;
                let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
            }
        }
        if found == 0 {
            let _ = std::fs::remove_dir_all(std::ffi::OsStr::from_bytes(scratch));
            return Ok(stopped);
        }
        stopped = stopped.max(found);
        if Instant::now() >= deadline {
            return Err(Error::Conflict(format!(
                "{found} worker processes of a crashed run did not stop; stop them, then try again"
            )));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixture_check_clock_reads_the_time_its_command_reports() -> Result<()> {
        let fixture = Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let ready = fixture.path().join("check-clock-ready");
        let clock = CheckClock::Fixture(ready.clone());
        assert_eq!(clock.elapsed(), Duration::ZERO);
        std::fs::write(&ready, "1300\n")?;
        assert_eq!(clock.elapsed(), Duration::from_millis(1300));
        std::fs::write(&ready, "")?;
        assert_eq!(clock.elapsed(), Duration::MAX);
        Ok(())
    }

    fn probe_fixture(command: &str) -> Result<(Scratch, Invocation)> {
        let fixture = Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let spec = Invocation::new(
            "/bin/sh".into(),
            vec!["-c".into(), command.into()],
            fixture.path().to_owned(),
            fixture.path().join("guardian"),
            fixture.path().join("worker.lock"),
        );
        Ok((fixture, spec))
    }

    fn await_probe_fixture<T>(mut observe: impl FnMut() -> Option<T>) -> T {
        // The gates are files and processes that the fixture reaches; only a hung host ends this.
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            if let Some(value) = observe() {
                return value;
            }
            assert!(
                Instant::now() < deadline,
                "probe fixture did not reach its gate"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_stepped_clock_counts_only_the_steps_after_its_start() -> Result<()> {
        let fixture = Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))?;
        let now = fixture.path().join("clock-ms");
        assert_eq!(stepped_ms(&now), 0, "no time has passed before a step");
        std::fs::write(&now, "3100")?;
        let clock = CheckClock::Stepped {
            started_ms: stepped_ms(&now),
            now: now.clone(),
        };
        assert_eq!(clock.elapsed(), Duration::ZERO);
        std::fs::write(&now, "3350\n")?;
        assert_eq!(clock.elapsed(), Duration::from_millis(250));
        Ok(())
    }

    #[test]
    fn read_only_turn_distinguishes_timeout_from_cancellation() -> Result<()> {
        // The turn never ends by itself: only the limit, or the cancellation, ends it.
        let (_fixture, spec) = probe_fixture("exec sleep infinity")?;
        let supervisor = fixture_supervisor()?;
        let timeout = capture_readonly_while(&supervisor, &spec, Duration::ZERO, || Ok(true))
            .expect_err("a slow turn must time out");
        assert!(
            matches!(timeout, Error::Conflict(reason) if reason == "Read-only turn timed out after 0ns")
        );

        let cancellation =
            capture_readonly_while(&supervisor, &spec, Duration::from_secs(3600), || Ok(false))
                .expect_err("an interrupted turn must be cancelled");
        assert!(
            matches!(cancellation, Error::Conflict(reason) if reason == "Read-only turn cancelled")
        );
        Ok(())
    }

    #[test]
    fn read_only_turn_on_a_fixture_clock_times_out_when_the_fixture_says() -> Result<()> {
        let (fixture, spec) = probe_fixture(": > started; exec sleep infinity")?;
        let ready = fixture.path().join("clock-ready");
        let timeout = capture(
            &fixture_supervisor()?,
            &spec,
            Duration::from_secs(8),
            Some(ready.clone()),
            || {
                // No time has passed until the fixture says so, however long its command
                // took to start; then all of it has.
                if fixture.path().join("started").is_file() {
                    std::fs::write(&ready, "")?;
                }
                Ok(true)
            },
        )
        .expect_err("the fixture's time is up");
        assert!(
            matches!(timeout, Error::Conflict(reason) if reason == "Read-only turn timed out after 8s")
        );
        Ok(())
    }

    #[test]
    fn dependency_probe_keeps_exit_receipt_after_slow_cleanup() -> Result<()> {
        let (fixture, spec) = probe_fixture(
            "echo $$ > producer; while [ ! -f release ]; do sleep .01; done; \
             printf 'probe output'; printf 'probe diagnostic' >&2; exit 17",
        )?;
        let supervisor = fixture_supervisor()?;
        // The limit passes only when the test steps its clock.
        let timeout = Duration::from_secs(3);
        let clock = fixture.path().join("clock-ms");
        let spec = Invocation {
            stepped_clock: Some(clock.clone()),
            ..spec
        };
        let (code, stdout, stderr) = thread::scope(|scope| {
            let probe = scope.spawn(|| capture_probe(&supervisor, &spec, timeout));
            let producer: u32 = await_probe_fixture(|| {
                std::fs::read_to_string(fixture.path().join("producer"))
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            });
            let sweep = File::open(spec.scratch_root.join(".sweep.lock"))?;
            sweep.lock()?;
            std::fs::write(fixture.path().join("release"), "")?;
            let proc = PathBuf::from(format!("/proc/{producer}"));
            await_probe_fixture(|| (!proc.exists()).then_some(()));
            // The producer is reaped. Only the guardian's scratch cleanup is held.
            assert!(!probe.is_finished());
            // The cleanup outlasts the limit, which the command met by exiting.
            std::fs::write(&clock, "1000000")?;
            sweep.unlock()?;
            probe.join().expect("probe capture")
        })?;
        assert_eq!(code, 17);
        assert_eq!(stdout, b"probe output");
        assert_eq!(stderr, b"probe diagnostic");
        Ok(())
    }

    #[test]
    fn dependency_probe_timeout_reaps_descendants_and_cleans_scratch() -> Result<()> {
        let (fixture, spec) = probe_fixture(
            "sleep infinity & echo $! > descendant; printf '%s' \"$TMPDIR\" > scratch.tmp; \
             mv scratch.tmp scratch; wait",
        )?;
        let clock = fixture.path().join("clock-ms");
        let spec = Invocation {
            stepped_clock: Some(clock.clone()),
            ..spec
        };
        let supervisor = fixture_supervisor()?;
        let error = thread::scope(|scope| {
            let probe = scope.spawn(|| capture_probe(&supervisor, &spec, Duration::from_secs(1)));
            // The producer has written what the test reads; now its second passes.
            await_probe_fixture(|| fixture.path().join("scratch").exists().then_some(()));
            std::fs::write(&clock, "1000")?;
            probe.join().expect("probe capture")
        })
        .expect_err("a slow producer must time out");
        assert_eq!(
            error.to_string(),
            "command conflict: Dependency probe timed out after 1 seconds"
        );
        let descendant: u32 = std::fs::read_to_string(fixture.path().join("descendant"))?
            .trim()
            .parse()
            .expect("sleep PID");
        assert!(!PathBuf::from(format!("/proc/{descendant}")).exists());
        let scratch = PathBuf::from(std::fs::read_to_string(fixture.path().join("scratch"))?);
        assert!(!scratch.exists());
        assert_eq!(lock(&spec.worker_lock)?.metadata()?.len(), 0);
        Ok(())
    }

    #[test]
    fn dependency_probe_startup_timeout_cancels_before_launch() -> Result<()> {
        let (fixture, mut spec) = probe_fixture("touch producer-started")?;
        spec.probe_start = true;
        let mut worker = Worker::spawn(&fixture_supervisor()?, &spec)?;
        // Withhold the startup frame from the confirmation path. The guardian
        // has reached readiness and must still be waiting for acknowledgment.
        assert!(matches!(worker.messages.recv(), Ok(Message::ProbeReady)));
        let error = worker
            .confirm_probe_start(Duration::ZERO)
            .expect_err("the missing startup frame must time out");
        assert!(
            error
                .to_string()
                .contains("Dependency probe guardian did not start")
        );
        assert!(!worker.child.wait()?.success());
        assert!(!fixture.path().join("producer-started").exists());
        Ok(())
    }

    #[test]
    fn final_enqueue_and_delivery_failures_keep_resource_outcome() {
        let (full, _receiver) = mpsc::sync_channel(1);
        full.send(Message::Output {
            stream: "stdout".into(),
            bytes: vec![0],
        })
        .unwrap();
        let (_finished, delivered) = mpsc::channel();
        assert!(matches!(
            finish_delivery(
                full,
                delivered,
                Message::Error("scratch".into()),
                ResourceKind::Scratch
            ),
            WorkerResult::ResourceUndelivered(ResourceKind::Scratch)
        ));

        let (queued, _receiver) = mpsc::sync_channel(1);
        let (_finished, delivered) = mpsc::channel();
        assert!(matches!(
            finish_delivery(
                queued,
                delivered,
                Message::Error("delivery".into()),
                ResourceKind::Delivery
            ),
            WorkerResult::ResourceUndelivered(ResourceKind::Delivery)
        ));
    }

    #[test]
    fn status_checks_never_block_owners_or_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ktask-runner.lock");
        let check = File::create(&path).unwrap();
        let other_check = File::open(&path).unwrap();
        // A check in progress neither blocks another check nor fails an arriving owner.
        check.try_lock_shared().unwrap();
        assert_eq!(inspect(&other_check, |_| Ok(())).unwrap(), Some(()));
        let (arriving, arrived) = mpsc::channel();
        let owner = thread::spawn({
            let path = path.clone();
            move || {
                arriving.send(()).unwrap();
                lock(&path)
            }
        });
        arrived.recv().unwrap();
        // Whether the owner has met the check yet does not change its result.
        check.unlock().unwrap();
        let owner = owner
            .join()
            .unwrap()
            .expect("owner waits out a status check");
        // A live owner is reported to checks and refused to a second owner.
        assert_eq!(inspect(&check, |_| Ok(())).unwrap(), None);
        assert!(matches!(lock(&path), Err(Error::Conflict(_))));
        drop(owner);
        assert_eq!(inspect(&check, |_| Ok(())).unwrap(), Some(()));
    }
}
