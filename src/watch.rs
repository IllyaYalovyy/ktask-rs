//! Notices a command that has stopped working, from what the kernel tells about its processes.
//! No model takes part: healthy work costs nothing to watch.
use nix::fcntl::OFlag;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
};

/// The kernel counts processor time and start times in /proc in hundredths of a second.
const TICKS: f64 = 100.0;
/// Below this share of one processor nothing is being done. A waiting agent uses about 0.3%.
const IDLE: f64 = 0.02;
/// After a longer gap between two looks nobody knows what happened meanwhile: the computer
/// slept, or the runner was busy.
const GAP: f64 = 30.0;

/// Seconds since the computer started, on the clock that start times of processes use.
pub fn uptime() -> f64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|text| text.split(' ').next()?.parse().ok())
        .unwrap_or_default()
}

#[derive(Clone, Debug)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    /// On the clock of `uptime`.
    pub started: f64,
    /// Seconds of processor time, with that of its children that have ended.
    pub worked: f64,
    pub state: char,
}

impl Process {
    fn read(pid: i32) -> Option<Self> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name stands in brackets and can contain anything.
        let fields: Vec<&str> = stat.rsplit_once(") ")?.1.split(' ').collect();
        let seconds =
            |index: usize| -> Option<f64> { Some(fields.get(index)?.parse::<f64>().ok()? / TICKS) };
        Some(Self {
            pid,
            parent: fields.get(1)?.parse().ok()?,
            started: seconds(19)?,
            worked: seconds(11)? + seconds(12)? + seconds(13)? + seconds(14)?,
            state: fields.first()?.chars().next()?,
        })
    }

    fn link(&self, name: &str) -> String {
        std::fs::read_link(format!("/proc/{}/{name}", self.pid))
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// One line for someone who decides whether it is stuck.
    pub fn describe(&self) -> String {
        let read = |name: &str| {
            std::fs::read_to_string(format!("/proc/{}/{name}", self.pid)).unwrap_or_default()
        };
        let command: String = read("cmdline")
            .replace(['\0', '\n'], " ")
            .chars()
            .take(300)
            .collect();
        let state = match self.state {
            'R' => "running".into(),
            'D' => "waits for a disk or a network drive".into(),
            'T' | 't' => "suspended".into(),
            _ => format!("sleeps in {}", read("wchan")),
        };
        format!(
            "- {} (pid {}, parent {}): started {} ago, has used {:.1} s of processor time, {state}: {}",
            read("comm").trim(),
            self.pid,
            self.parent,
            crate::text::duration((uptime() - self.started) as i64),
            self.worked,
            command.trim()
        )
    }

    /// The end of each regular file it writes its output to. Reading them disturbs nobody.
    pub fn output_files(&self) -> BTreeMap<String, String> {
        ["fd/1", "fd/2"]
            .iter()
            .filter_map(|name| {
                let path = format!("/proc/{}/{name}", self.pid);
                // Opening a pipe would wait for the other side.
                let size = std::fs::metadata(&path).ok().filter(|m| m.is_file())?.len();
                let mut file = File::open(&path).ok()?;
                file.seek(SeekFrom::Start(size.saturating_sub(16_384)))
                    .ok()?;
                let mut bytes = Vec::new();
                file.take(16_384).read_to_end(&mut bytes).ok()?;
                let text = String::from_utf8_lossy(&bytes).into_owned();
                Some((self.link(name), text))
            })
            .collect()
    }

    /// Writes into the output of this process, as if it had said so itself.
    pub fn say(&self, text: &str) {
        let Some(name) = ["fd/2", "fd/1"]
            .into_iter()
            .find(|name| !matches!(self.link(name).as_str(), "" | "/dev/null"))
        else {
            return;
        };
        let file = OpenOptions::new()
            .append(true)
            .custom_flags(OFlag::O_NONBLOCK.bits())
            .open(format!("/proc/{}/{name}", self.pid));
        if let Ok(mut file) = file {
            file.write_all(text.as_bytes()).ok();
        }
    }
}

/// Every process below `root`, without `root` itself.
pub fn below(root: i32) -> Vec<Process> {
    let mut rest: Vec<Process> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Process::read(entry.file_name().to_str()?.parse().ok()?))
        .collect();
    let mut known = HashSet::from([root]);
    let mut found = Vec::new();
    loop {
        let (new, others): (Vec<_>, Vec<_>) =
            rest.into_iter().partition(|p| known.contains(&p.parent));
        if new.is_empty() {
            return found;
        }
        known.extend(new.iter().map(|p| p.pid));
        found.extend(new);
        rest = others;
    }
}

/// When a process started, on the clock of `uptime`.
pub fn started(pid: i32) -> Option<f64> {
    Process::read(pid).map(|p| p.started)
}

/// Whether the process that started then still runs. One that only waits to be forgotten by its
/// parent has ended.
pub fn lives(pid: i32, started: f64) -> bool {
    Process::read(pid).is_some_and(|p| p.state != 'Z' && (p.started - started).abs() < 0.5 / TICKS)
}

/// How long a command has done almost nothing.
#[derive(Debug)]
pub struct Watch {
    after: f64,
    wait: f64,
    looked: f64,
    since: f64,
    worked: f64,
}

impl Watch {
    /// `after` is the number of quiet seconds that makes a command worth a question.
    pub fn new(after: f64) -> Self {
        Self {
            after,
            wait: after,
            looked: f64::NEG_INFINITY,
            since: 0.0,
            worked: 0.0,
        }
    }

    /// Whether it is time to look again. Looking reads all of /proc, so it is not done always.
    pub fn due(&self, now: f64) -> bool {
        self.after > 0.0 && now - self.looked >= (self.after / 10.0).clamp(0.1, 5.0)
    }

    /// Takes the processor time used so far. True once too little was used for too long.
    pub fn quiet(&mut self, now: f64, worked: f64) -> bool {
        let gap = now - self.looked > GAP;
        self.looked = now;
        let busy = !self.still(worked);
        if busy {
            self.wait = self.after;
        }
        if gap || busy {
            self.since = now;
            self.worked = worked;
        }
        now - self.since >= self.wait
    }

    /// Whether almost nothing was done since the quiet began.
    pub fn still(&self, worked: f64) -> bool {
        // Less than before means that a process has ended, so something happened.
        (0.0..=self.wait * IDLE).contains(&(worked - self.worked))
    }

    /// Seconds it must be quiet before the next question.
    pub fn patience(&self) -> f64 {
        self.wait
    }

    /// The command has a reason to be quiet: ask again, but not as soon.
    pub fn wait_longer(&mut self) {
        self.wait *= 2.0;
        self.looked = f64::NEG_INFINITY;
    }

    /// Another command runs now.
    pub fn restart(&mut self) {
        *self = Self::new(self.after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looks every five seconds at a command that works `share` of the time; tells when it asked.
    fn asked(
        watch: &mut Watch,
        from: f64,
        seconds: f64,
        worked: &mut f64,
        share: f64,
    ) -> Option<f64> {
        let mut now = from;
        while now < from + seconds {
            if watch.quiet(now, *worked) {
                return Some(now - from);
            }
            now += 5.0;
            *worked += 5.0 * share;
        }
        None
    }

    #[test]
    fn only_a_command_that_stopped_working_raises_a_question() {
        let mut watch = Watch::new(300.0);
        let mut worked = 0.0;
        assert_eq!(asked(&mut watch, 1000.0, 3600.0, &mut worked, 0.05), None);
        let quiet = asked(&mut watch, 4600.0, 3600.0, &mut worked, 0.003).unwrap();
        assert!((180.0..=420.0).contains(&quiet), "{quiet}");
    }

    #[test]
    fn a_good_reason_to_wait_doubles_the_patience_until_work_goes_on() {
        let mut watch = Watch::new(300.0);
        let mut worked = 0.0;
        assert_eq!(
            asked(&mut watch, 0.0, 3600.0, &mut worked, 0.0),
            Some(300.0)
        );
        watch.wait_longer();
        assert_eq!(
            asked(&mut watch, 305.0, 3600.0, &mut worked, 0.0),
            Some(600.0)
        );
        watch.wait_longer();
        assert_eq!(asked(&mut watch, 910.0, 60.0, &mut worked, 1.0), None);
        assert_eq!(watch.patience(), 300.0);
    }

    #[test]
    fn time_nobody_looked_does_not_count_as_quiet() {
        let mut watch = Watch::new(300.0);
        assert!(!watch.quiet(0.0, 0.0));
        assert!(!watch.quiet(5000.0, 0.0), "the computer slept");
        assert!(watch.due(5005.0) && !watch.due(5001.0));
        assert!(!Watch::new(0.0).due(5005.0), "0 turns it off");
    }
}
