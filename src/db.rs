//! One project's database. Every statement is short, so a writer never holds the others up.
use crate::{agent::Usage, files::Project, workflow::Git};
use anyhow::{Context, Result, bail};
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, params_from_iter,
};
use std::{collections::HashMap, time::Duration};

pub struct Db {
    pub conn: Connection,
}

pub fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub goal: String,
    pub in_scope: String,
    pub out_scope: String,
    pub details: String,
    pub criteria: String,
    pub complexity: String,
    pub workflow: String,
    pub state: String,
    pub source: String,
    pub generation: i64,
    pub source_task: Option<i64>,
    /// The task whose work led to this item being suggested: its source task for a follow-up, the
    /// task that filed it while it was developed otherwise.
    pub filed_by: Option<i64>,
    /// The Lead's step whose answer made the suggestion, if the Lead made it.
    pub suggested_in: Option<i64>,
    pub fault: bool,
    pub edge_case: bool,
    pub why: String,
    pub who: String,
    pub if_skipped: String,
    pub advice: String,
    pub run: i64,
    pub round: i64,
    pub cursor: Option<String>,
    pub guidance: String,
    pub design: String,
    pub sentence: String,
    pub summary: String,
    /// Known limits of the delivered result, one per line.
    pub limits: String,
    pub demo: String,
    pub stop_after: bool,
    pub manual: bool,
    pub verdict: String,
    /// For a suggestion in Incoming: whether the owner's decision on it stands, and whether the
    /// Lead has learned from it. See the schema.
    pub owner_decision: Option<String>,
    pub delivered_commit: Option<String>,
    pub created: i64,
    pub started: Option<i64>,
    pub closed: Option<i64>,
    pub needs: Vec<i64>,
}

impl Task {
    fn from(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            title: row.get("title")?,
            goal: row.get("goal")?,
            in_scope: row.get("in_scope")?,
            out_scope: row.get("out_scope")?,
            details: row.get("details")?,
            criteria: row.get("criteria")?,
            complexity: row.get("complexity")?,
            workflow: row.get("workflow")?,
            state: row.get("state")?,
            source: row.get("source")?,
            generation: row.get("generation")?,
            source_task: row.get("source_task")?,
            filed_by: row.get("filed_by")?,
            suggested_in: row.get("suggested_in")?,
            fault: row.get("fault")?,
            edge_case: row.get("edge_case")?,
            why: row.get("why")?,
            who: row.get("who")?,
            if_skipped: row.get("if_skipped")?,
            advice: row.get("advice")?,
            run: row.get("run")?,
            round: row.get("round")?,
            cursor: row.get("cursor")?,
            guidance: row.get("guidance")?,
            design: row.get("design")?,
            sentence: row.get("sentence")?,
            summary: row.get("summary")?,
            limits: row.get("limits")?,
            demo: row.get("demo")?,
            stop_after: row.get("stop_after")?,
            manual: row.get("manual")?,
            verdict: row.get("verdict")?,
            owner_decision: row.get("owner_decision")?,
            delivered_commit: row.get("delivered_commit")?,
            created: row.get("created")?,
            started: row.get("started")?,
            closed: row.get("closed")?,
            needs: row
                .get::<_, Option<String>>("needs")?
                .iter()
                .flat_map(|ids| ids.split(','))
                .filter_map(|id| id.parse().ok())
                .collect(),
        })
    }

    pub fn open(&self) -> bool {
        matches!(
            self.state.as_str(),
            "ready" | "active" | "blocked" | "failed"
        )
    }

    /// Delivered, marked done or cancelled: nobody works on it any more.
    pub fn closed(&self) -> bool {
        matches!(self.state.as_str(), "done" | "canceled")
    }
}

/// A cleanup that failed: what went wrong, how many times since a runner was last started, and
/// whether the newest cleanup of the same command failed too.
pub struct CleanupFailure {
    pub sentence: String,
    pub times: u32,
    pub still: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepRow {
    pub id: i64,
    pub task: Option<i64>,
    pub run: i64,
    pub round: i64,
    pub step: String,
    pub by_reply: bool,
    pub kind: String,
    /// For a git step: what it did, as `Git::name` says.
    pub git: Option<String>,
    pub model: String,
    pub session: Option<String>,
    pub prompt: Option<String>,
    pub state: String,
    pub sentence: String,
    pub result: Option<String>,
    /// The files it was given, for a check, a review or the Lead's decision.
    pub tree: Option<String>,
    /// For the Lead's decision: the numbers of the review steps it was shown, as a list.
    pub shown: Option<String>,
    pub dir: String,
    pub started: i64,
    pub finished: Option<i64>,
    /// While it is open: the last moment its process was seen working on it.
    pub alive: Option<i64>,
    pub input: Option<i64>,
    pub cached: Option<i64>,
    pub output: Option<i64>,
}

/// What a task took: repairs, the developer's model, and how often the Lead had to step in
/// because the work was stuck.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Effort {
    pub repairs: i64,
    pub model: String,
    pub escalations: i64,
}

/// How long a task was in progress: the time during which at least one step of its own work was
/// under way and did not wait for a provider's limit. Steps side by side count once; replies of
/// the Lead in Discussion are not the task's work.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Worked {
    pub seconds: i64,
    /// Some of it may be a wait that an earlier version did not record, or it may miss the end
    /// of a step whose process was lost.
    pub approximate: bool,
}

/// How much of the time the stretches cover together.
fn covered(mut stretches: Vec<(i64, i64)>) -> i64 {
    stretches.sort_unstable();
    let (mut total, mut reached) = (0, i64::MIN);
    for (from, to) in stretches {
        total += (to - from.max(reached)).max(0);
        reached = reached.max(to);
    }
    total
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Topic {
    pub id: i64,
    pub task: Option<i64>,
    pub title: String,
    pub created: i64,
    pub total: i64,
    pub unread: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub id: i64,
    pub topic: i64,
    pub author: String,
    pub body: String,
    pub created: i64,
    pub edited: bool,
    /// The Lead has read it, or it needs no answer.
    pub answered: bool,
}

/// What agents read of a topic instead of its messages up to `upto`, the id of the last one it
/// covers; 0 without a summary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub topic: i64,
    pub title: String,
    /// The owner's requests, in their own words.
    pub asked: String,
    /// What else was said, in short.
    pub summary: String,
    pub upto: i64,
    /// Why the newest try left no summary; gone once one is kept.
    pub missed: Option<Missed>,
}

/// Why the operator's try at a summary left none.
#[derive(Clone, Debug, PartialEq)]
pub enum Missed {
    /// It gave this line as the owner's words, which it is not.
    Refused(String),
    /// Its turn failed, for this reason.
    Failed(String),
}

/// What a step starts with; the rest is recorded when it ends.
#[derive(Default)]
pub struct NewStep<'a> {
    /// A reply of the Lead in the discussion opens it, not the runner.
    pub by_reply: bool,
    pub task: Option<&'a Task>,
    pub step: &'a str,
    pub kind: &'a str,
    pub git: Option<Git>,
    pub model: Option<&'a crate::files::Model>,
    pub workflow_hash: Option<&'a str>,
    pub prompt: Option<(&'a str, &'a str)>,
    pub command: Option<&'a str>,
    pub tree: Option<&'a str>,
}

/// Earlier versions did not record who opened a step, but what they did record tells. A reply's
/// own turn has its prompt and, unlike a step of a workflow, no workflow. An operator that a
/// reply asked is one with no open step of the runner to have asked it. Nor did they record that
/// a runner died, which is worked out from the steps later, see `recover_stop`.
const WHO_OPENED: &str = "
    INSERT OR REPLACE INTO meta VALUES ('stop_unrecorded', '1');
    UPDATE steps SET by_reply=1
     WHERE kind='lead' AND prompt='lead-reply' AND workflow_hash IS NULL;
    UPDATE steps SET by_reply=1
     WHERE prompt='operator-look' AND state IN ('running','waiting') AND NOT EXISTS (
       SELECT 1 FROM steps asker WHERE asker.state IN ('running','waiting')
         AND asker.kind<>'operator' AND NOT asker.by_reply AND asker.task IS steps.task);";

/// What a step says that was found open with nobody working on it.
const ABANDONED: &str = "ktask-mk4 ended during this step.";

/// Whether a runner of an earlier version died. It left a step of its own open, or one that a
/// reply or a later runner closed where the work still stands. A pause recorded after that step
/// says that the work went on and the owner paused it. ?1 is `ABANDONED`.
const RUNNER_DIED: &str = "
    SELECT 1 FROM steps s LEFT JOIN tasks t ON t.id = s.task
     WHERE NOT s.by_reply
       AND (s.state IN ('running','waiting')
              AND (s.task IS NULL OR t.state='active' AND s.run=t.run)
         OR s.sentence=?1 AND t.state='active' AND s.run=t.run AND s.round=t.round
              AND s.step=t.cursor)
       AND NOT EXISTS (SELECT 1 FROM steps later
             WHERE later.task IS s.task AND later.id>s.id AND NOT later.by_reply
               AND later.sentence='Interrupted by the owner.')";

/// Earlier versions did not record how long a step waited. It may have waited if its task
/// reached a limit while it was open, or if it needed the Lead while a reply in Discussion had
/// the Lead: a turn of the Lead, or a developer that asked for one. A reply whose process was
/// lost ended no later than the next turn of the Lead that passed.
const MAY_HAVE_WAITED: &str = "
    UPDATE steps SET waits_unrecorded=1
     WHERE task IS NOT NULL AND NOT by_reply AND coalesce(finished > started, 1) AND (
       EXISTS (SELECT 1 FROM events e WHERE e.task = steps.task
         AND e.text LIKE 'The % limit is reached%'
         AND e.at >= steps.started AND (steps.finished IS NULL OR e.at <= steps.finished))
       OR EXISTS (SELECT 1 FROM steps turn, steps reply
         WHERE turn.kind='lead' AND turn.prompt IS NOT NULL AND NOT turn.by_reply
           AND turn.task = steps.task AND (turn.id = steps.id OR steps.kind='developer'
             AND turn.id > steps.id
             AND (steps.finished IS NULL OR turn.started < steps.finished))
           AND reply.kind='lead' AND reply.by_reply AND reply.started <= turn.started
           AND (steps.finished IS NULL OR reply.started < steps.finished)
           AND steps.started < CASE WHEN reply.state IN ('running','waiting','interrupted')
             THEN coalesce((SELECT min(later.finished) FROM steps later WHERE later.kind='lead'
                    AND later.prompt IS NOT NULL AND later.state='passed'
                    AND later.id > reply.id), 9223372036854775807)
             ELSE reply.finished END));";

/// Whether the look of the operator in `s` can have been asked by the task's own run. Versions up
/// to 0.8.0 did not record that a look was for a reply in Discussion, so one is left out only if
/// the history shows that no step of the run can have asked. None could once the task was closed,
/// as that ends its last run. Until then a step could if it had begun and was not over. One whose
/// process was lost has no end of its own, and was over at the latest when a step began that the
/// runner does not take beside it or within it.
const RUNNER_COULD_HAVE_ASKED: &str = "
    NOT EXISTS (SELECT 1 FROM tasks t
     WHERE t.id = s.task AND t.closed < coalesce(s.finished, s.started))
    AND EXISTS (SELECT 1 FROM steps asker
     WHERE asker.task = s.task AND asker.id < s.id AND NOT asker.by_reply
       AND asker.kind <> 'operator' AND asker.started <= s.started
       AND CASE WHEN asker.finished IS NULL
                  OR asker.state = 'interrupted' AND asker.finished = asker.started
           THEN NOT EXISTS (SELECT 1 FROM steps later
                  WHERE later.id > asker.id AND later.id < s.id AND NOT later.by_reply
                    AND (later.kind IN ('developer','check','git')
                      OR later.kind = 'reviewer' AND later.step <> asker.step))
           ELSE asker.finished >= s.finished END)";

/// What was suggested in Incoming, and what the owner decided on it, as the events tell: a
/// rejection that the Lead's grooming did not give, or an approval that is the newest decision.
const OWNER_DECIDED: &str = "
    UPDATE tasks SET owner_decision = CASE
        WHEN state = 'canceled' AND sentence NOT LIKE 'The Lead rejected it:%' THEN 'new'
        WHEN state NOT IN ('incoming', 'canceled')
          AND (SELECT e.text FROM events e WHERE e.task = tasks.id
                 AND (e.text LIKE '#' || tasks.id || ' is ready. Approved by the owner.'
                   OR e.text LIKE '#' || tasks.id || ' is ready. The Lead chose it:%'
                   OR e.text LIKE '#' || tasks.id || ' is incoming.%')
                 ORDER BY e.id DESC LIMIT 1) = '#' || tasks.id || ' is ready. Approved by the owner.'
          THEN 'new'
        ELSE '' END
    WHERE source = 'lead' AND EXISTS (SELECT 1 FROM events e WHERE e.task = tasks.id
        AND e.text LIKE '#' || tasks.id || ' is in Incoming%');";

/// Where the task that filed a suggestion is told: a follow-up has it as its source task, and
/// what a developer or a failing check filed has it in the event that says the item is in
/// Incoming, as "#N cannot pass its check until it is …" or "part of #N can be tried only in …".
const FILED_BY: &str = "
    UPDATE tasks SET filed_by = coalesce(source_task,
        (SELECT NULLIF(CAST(substr(before, length(rtrim(before, '0123456789')) + 1) AS INTEGER), 0)
         FROM (SELECT substr(e.text, 1, instr(e.text, m.marker) - 1) AS before
               FROM events e,
                 (SELECT ' cannot pass its check until it is ' AS marker
                  UNION ALL SELECT ' can be tried only in a special environment.') m
               WHERE e.task = tasks.id AND e.text LIKE '#' || tasks.id || ' is in Incoming: %'
                 AND instr(e.text, m.marker) > 0
               LIMIT 1)))
    WHERE owner_decision IS NOT NULL;";

/// Which step of the Lead made a suggestion with a source task. Earlier versions filed it as soon
/// as the turn had ended, so it is the newest one that had answered by then with follow-ups or
/// with room for a replacement.
const SUGGESTED_IN: &str = "
    UPDATE tasks SET suggested_in = (SELECT s.id FROM steps s
        WHERE s.task = tasks.source_task AND s.finished <= tasks.created
          AND CASE WHEN s.kind = 'lead' THEN coalesce(json_type(s.result, '$.follow_ups'),
                json_type(s.result, '$.replacement')) END IS NOT NULL
        ORDER BY s.id DESC LIMIT 1)
    WHERE owner_decision IS NOT NULL;";

/// Earlier versions did not record what a git step did: they took the one named `deliver` for the
/// delivery and every other for a merge, and so do these rows.
const WHAT_GIT_DID: &str = "
    UPDATE steps SET git = CASE WHEN step = 'deliver' THEN 'deliver' ELSE 'integrate' END
     WHERE kind = 'git';";

/// Older notes hold what the Lead added only behind the owner's words, under a header.
const LEADS_PART: &str = "UPDATE notes
    SET lead = substr(body, instr(body, char(10, 10) || '[lead]' || char(10)) + 2)
    WHERE instr(body, char(10, 10) || '[lead]' || char(10))";

/// Databases made before a column existed get it here. A new database gets it from the schema.
fn add_new_columns(conn: &Connection) -> Result<()> {
    // With what fills the column for the rows that are there.
    const COLUMNS: [(&str, &str, &str, &str); 22] = [
        ("tasks", "fault", "INTEGER NOT NULL DEFAULT 0", ""),
        ("tasks", "edge_case", "INTEGER NOT NULL DEFAULT 0", ""),
        // The newest step there was when the owner last changed the files while a review was
        // paused; zero if never.
        ("tasks", "files_changed", "INTEGER NOT NULL DEFAULT 0", ""),
        // Older tasks filed every rare case in Incoming instead.
        ("tasks", "limits", "TEXT NOT NULL DEFAULT ''", ""),
        // What the owner decided before is new to the Lead.
        ("tasks", "owner_decision", "TEXT", OWNER_DECIDED),
        // Which task's work led to a suggestion.
        (
            "tasks",
            "filed_by",
            "INTEGER REFERENCES tasks(id)",
            FILED_BY,
        ),
        (
            "tasks",
            "suggested_in",
            "INTEGER REFERENCES steps(id)",
            SUGGESTED_IN,
        ),
        // Older discussions are summarized once they grow again.
        ("topics", "asked", "TEXT NOT NULL DEFAULT ''", ""),
        ("topics", "summary", "TEXT NOT NULL DEFAULT ''", ""),
        ("topics", "summarized", "INTEGER NOT NULL DEFAULT 0", ""),
        // Earlier refusals did not record which line they were about.
        ("topics", "refused", "TEXT NOT NULL DEFAULT ''", ""),
        ("topics", "failed", "TEXT NOT NULL DEFAULT ''", ""),
        ("notes", "lead", "TEXT NOT NULL DEFAULT ''", LEADS_PART),
        // Older notes did not record which messages they came from.
        (
            "messages",
            "note",
            "INTEGER REFERENCES notes(id) ON DELETE SET NULL",
            "",
        ),
        // Older findings keep only their title, label and reason.
        ("findings", "details", "TEXT NOT NULL DEFAULT ''", ""),
        ("steps", "until", "INTEGER", ""),
        // Stays empty for older checks: whether they changed files was not recorded.
        ("steps", "verified_tree", "TEXT", ""),
        // Which reviews the Lead was shown, as step numbers. Empty for older decisions: all of
        // the round.
        ("steps", "shown", "TEXT", ""),
        // Older steps that a process left open lost what they had worked.
        ("steps", "alive", "INTEGER", ""),
        (
            "steps",
            "by_reply",
            "INTEGER NOT NULL DEFAULT 0",
            WHO_OPENED,
        ),
        // Every earlier version took a git step named `deliver` for the delivery.
        ("steps", "git", "TEXT", WHAT_GIT_DID),
        (
            "steps",
            "waits_unrecorded",
            "INTEGER NOT NULL DEFAULT 0",
            MAY_HAVE_WAITED,
        ),
    ];
    for (table, column, kind, fill) in COLUMNS {
        let known = |name: &str| {
            conn.query_row(
                "SELECT count(*) FROM pragma_table_info(?1) WHERE ?2 IN ('', name)",
                [table, name],
                |r| r.get::<_, i64>(0),
            )
        };
        if known("")? > 0 && known(column)? == 0 {
            // Two processes can open an old database at once: the second one waits, and finds
            // the column there and filled.
            let change = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            if known(column)? == 0 {
                conn.execute_batch(&format!(
                    "ALTER TABLE {table} ADD COLUMN {column} {kind}; {fill}"
                ))?;
            }
            change.commit()?;
        }
    }
    Ok(())
}

/// The steps that wait for a limit while their process lives: ?1 the reply's, ?2 the runner's.
const ASKS_AGAIN: &str = "state='waiting' AND until IS NOT NULL
                          AND CASE WHEN by_reply THEN ?1 ELSE ?2 END";

const TASKS: &str = "SELECT t.*, (SELECT group_concat(needs) FROM needs WHERE task = t.id) AS needs
                     FROM tasks t";

/// Older databases list who can take a step or write a message, and the states of a step. SQLite
/// can only drop such a rule by copying the table.
fn drop_old_rules(conn: &Connection) -> Result<()> {
    const RULES: [(&str, &str); 3] = [
        (
            "steps",
            " CHECK (kind IN ('lead','developer','reviewer','check','git'))",
        ),
        (
            "steps",
            " CHECK (state IN ('running','passed','failed','interrupted','error'))",
        ),
        (
            "messages",
            " CHECK (author IN ('owner','lead','developer'))",
        ),
    ];
    for (table, rule) in RULES {
        let old = || {
            conn.query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name=?1 AND instr(sql, ?2)",
                [table, rule],
                |r| r.get::<_, String>(0),
            )
            .optional()
        };
        if old()?.is_none() {
            continue;
        }
        let change = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        // Another process may have done it while this one waited.
        if let Some(sql) = old()? {
            let copy = sql.replace(rule, "").replacen(table, "copied", 1);
            conn.execute_batch(&format!(
                "{copy}; INSERT INTO copied SELECT * FROM {table}; DROP TABLE {table};
                 ALTER TABLE copied RENAME TO {table};"
            ))?;
        }
        change.commit()?;
    }
    Ok(())
}

impl Db {
    pub fn open(project: &Project) -> Result<Self> {
        let conn = Connection::open(project.dir.join("project.db"))?;
        conn.busy_timeout(Duration::from_secs(20))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        drop_old_rules(&conn)?;
        add_new_columns(&conn)?;
        conn.execute_batch(include_str!("schema.sql"))?;
        Ok(Self { conn })
    }

    /// Changes when another connection wrote something.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .pragma_query_value(None, "data_version", |r| r.get(0))?)
    }

    // Tasks

    pub fn task(&self, id: i64) -> Result<Task> {
        self.conn
            .query_row(&format!("{TASKS} WHERE t.id = ?1"), [id], Task::from)
            .optional()?
            .with_context(|| format!("There is no task #{id}."))
    }

    fn tasks(&self, filter: &str) -> Result<Vec<Task>> {
        let mut statement = self.conn.prepare(&format!("{TASKS} {filter}"))?;
        let rows = statement.query_map([], Task::from)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// How many tasks were really delivered: marked as done by hand does not count.
    pub fn deliveries(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM tasks WHERE state='done' AND NOT manual",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn queue(&self) -> Result<Vec<Task>> {
        self.tasks("WHERE state IN ('ready','active','blocked','failed') ORDER BY position, id")
    }

    pub fn incoming(&self) -> Result<Vec<Task>> {
        self.tasks("WHERE state = 'incoming' ORDER BY position, id")
    }

    /// What each task took, for the list of finished tasks.
    pub fn efforts(&self) -> Result<HashMap<i64, Effort>> {
        let mut statement = self.conn.prepare(
            "SELECT task,
               (SELECT coalesce(sum(m), 0) FROM
                 (SELECT max(round) AS m FROM steps WHERE task = s.task GROUP BY run)),
               coalesce((SELECT model || coalesce(' ' || effort, '') FROM steps d
                 WHERE d.task = s.task AND d.kind = 'developer' ORDER BY d.id LIMIT 1), ''),
               sum(kind = 'lead' AND prompt IN
                 ('lead-help', 'lead-answer', 'lead-final', 'operator-ask-lead'))
             FROM steps s WHERE task IS NOT NULL GROUP BY task",
        )?;
        let rows = statement.query_map([], |r| {
            let effort = Effort {
                repairs: r.get(1)?,
                model: r.get(2)?,
                escalations: r.get(3)?,
            };
            Ok((r.get(0)?, effort))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The working time of `task`, or of every task; one without any work has none. `running`
    /// says whether the runner lives: a step that a dead one left is known to have lasted up to
    /// the last moment the runner was seen working on it, or the last wait recorded for it.
    /// Unless it was waiting then, how much longer it worked is not known: the time is
    /// approximate.
    pub fn worked(&self, task: Option<i64>, running: bool) -> Result<HashMap<i64, Worked>> {
        // Not one filter for both: only a plain equality lets SQLite go to the task's own steps.
        let of = match task {
            Some(_) => "s.task = ?1",
            None => "s.task IS NOT NULL",
        };
        let own = format!(
            "NOT s.by_reply AND {of}
             AND (s.prompt IS NOT 'operator-look' OR {RUNNER_COULD_HAVE_ASKED})"
        );
        let mut waits: HashMap<i64, Vec<(i64, Option<i64>)>> = HashMap::new();
        let mut statement = self.conn.prepare(&format!(
            "SELECT w.step, w.since, w.until FROM waits w JOIN steps s ON s.id = w.step
             WHERE {own} ORDER BY w.since"
        ))?;
        let mut rows = statement.query(params_from_iter(task))?;
        while let Some(row) = rows.next()? {
            let wait = (row.get(1)?, row.get(2)?);
            waits.entry(row.get(0)?).or_default().push(wait);
        }
        let mut tasks: HashMap<i64, (Vec<(i64, i64)>, bool)> = HashMap::new();
        let mut statement = self.conn.prepare(&format!(
            "SELECT s.task, s.id, s.started, s.finished, s.alive, s.waits_unrecorded,
               s.sentence = ?2 OR s.finished IS NULL AND NOT ?3
             FROM steps s WHERE {own}"
        ))?;
        let mut rows = statement.query(params![task, ABANDONED, running])?;
        let now = now();
        while let Some(row) = rows.next()? {
            let (stretches, approximate) = tasks.entry(row.get(0)?).or_default();
            let mut from: i64 = row.get(2)?;
            let end = match row.get::<_, Option<i64>>(3)? {
                Some(finished) => finished,
                None if running => now,
                None => row.get::<_, Option<i64>>(4)?.unwrap_or(from).max(from),
            };
            let waits = waits.remove(&row.get(1)?).unwrap_or_default();
            let lost: bool = row.get(6)?;
            let waited_to_the_end = waits.last().is_some_and(|(_, until)| until.is_none());
            *approximate |= row.get::<_, bool>(5)? || lost && !waited_to_the_end;
            let recorded = waits.iter().map(|(since, until)| until.unwrap_or(*since));
            let end = recorded.fold(end, i64::max);
            for (since, until) in waits {
                stretches.push((from, since.min(end)));
                from = from.max(until.unwrap_or(end));
            }
            stretches.push((from, end));
        }
        let worked = |(id, (stretches, approximate))| {
            let seconds = covered(stretches);
            (
                id,
                Worked {
                    seconds,
                    approximate,
                },
            )
        };
        Ok(tasks.into_iter().map(worked).collect())
    }

    pub fn recent_history(&self) -> Result<Vec<Task>> {
        self.tasks("WHERE state IN ('done','canceled') ORDER BY closed DESC, id DESC LIMIT 15")
    }

    pub fn history(&self) -> Result<Vec<Task>> {
        self.tasks("WHERE state IN ('done','canceled') ORDER BY closed DESC, id DESC")
    }

    pub fn add(&self, task: &Task) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO tasks (title, goal, in_scope, out_scope, details, criteria, complexity,
               workflow, state, position, source, generation, source_task, why, who, if_skipped,
               advice, created, fault, edge_case, filed_by, suggested_in, owner_decision)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,
               (SELECT coalesce(max(position), 0) + 1 FROM tasks),
               ?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,coalesce(?20, ?12),?21,
               -- What an agent or the program puts into Incoming is a suggestion.
               CASE WHEN ?10 = 'lead' AND ?9 = 'incoming' THEN '' END)",
            params![
                task.title,
                task.goal,
                task.in_scope,
                task.out_scope,
                task.details,
                task.criteria,
                task.complexity,
                task.workflow,
                task.state,
                task.source,
                task.generation,
                task.source_task,
                task.why,
                task.who,
                task.if_skipped,
                task.advice,
                now(),
                task.fault,
                task.edge_case,
                task.filed_by,
                task.suggested_in
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        self.set_needs(id, &task.needs)?;
        Ok(id)
    }

    /// Stores the owner's changes to what the task asks for.
    pub fn update(&self, task: &Task) -> Result<()> {
        if task.closed() {
            bail!("Task #{} is closed and cannot be edited.", task.id);
        }
        let before = self.task(task.id)?.needs;
        self.set_needs(task.id, &task.needs)?;
        if let Err(error) = self.order_is_valid() {
            self.set_needs(task.id, &before)?;
            return Err(error);
        }
        self.conn.execute(
            "UPDATE tasks SET title=?2, goal=?3, in_scope=?4, out_scope=?5, details=?6,
               criteria=?7, complexity=?8, workflow=?9 WHERE id=?1",
            params![
                task.id,
                task.title,
                task.goal,
                task.in_scope,
                task.out_scope,
                task.details,
                task.criteria,
                task.complexity,
                task.workflow
            ],
        )?;
        Ok(())
    }

    fn set_needs(&self, id: i64, needs: &[i64]) -> Result<()> {
        self.conn
            .execute("DELETE FROM needs WHERE task = ?1", [id])?;
        for other in needs {
            self.task(*other)?;
            self.conn.execute(
                "INSERT INTO needs (task, needs) VALUES (?1, ?2)",
                [id, *other],
            )?;
        }
        Ok(())
    }

    /// No open task stands before one it needs. That also rules out circles.
    fn order_is_valid(&self) -> Result<()> {
        let wrong: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT a.id, b.id FROM needs n JOIN tasks a ON a.id = n.task
                 JOIN tasks b ON b.id = n.needs
                 WHERE a.state NOT IN ('done','canceled','incoming') 
                   AND b.state NOT IN ('done','canceled')
                   AND (b.position >= a.position OR a.id = b.id) LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((task, needs)) = wrong {
            bail!("Task #{task} needs #{needs}, so #{needs} has to come first in the queue.");
        }
        Ok(())
    }

    /// Moves a task directly after another one, or to the front.
    pub fn move_after(&self, id: i64, after: Option<i64>) -> Result<()> {
        let old: f64 = self.position(id)?;
        let low = match after {
            Some(after) => self.position(after)?,
            None => self.conn.query_row(
                "SELECT coalesce(min(position), 0) - 2 FROM tasks",
                [],
                |r| r.get(0),
            )?,
        };
        let high: f64 = self.conn.query_row(
            "SELECT coalesce(min(position), ?1 + 2) FROM tasks WHERE position > ?1 AND id <> ?2",
            params![low, id],
            |r| r.get(0),
        )?;
        self.set(id, "position", (low + high) / 2.0)?;
        if let Err(error) = self.order_is_valid() {
            self.set(id, "position", old)?;
            return Err(error);
        }
        Ok(())
    }

    fn position(&self, id: i64) -> Result<f64> {
        Ok(self
            .conn
            .query_row("SELECT position FROM tasks WHERE id=?1", [id], |r| r.get(0))?)
    }

    /// Sets one column of a task. `column` is always a literal of the program.
    pub fn set(&self, id: i64, column: &'static str, value: impl rusqlite::ToSql) -> Result<()> {
        self.conn.execute(
            &format!("UPDATE tasks SET {column} = ?2 WHERE id = ?1"),
            params![id, value],
        )?;
        Ok(())
    }

    /// Changes the state if the life cycle allows it, with one sentence that says why.
    pub fn transition(&self, id: i64, to: &str, sentence: &str) -> Result<()> {
        self.change(id, to, sentence, false)
    }

    /// A change the owner makes to where a task stands. Taking up or rejecting a suggestion is
    /// a decision the Lead learns from.
    pub fn owner_decides(&self, id: i64, to: &str, sentence: &str) -> Result<()> {
        self.change(id, to, sentence, true)
    }

    fn change(&self, id: i64, to: &str, sentence: &str, owner: bool) -> Result<()> {
        let task = self.task(id)?;
        may_become(&task, to)?;
        let from = task.state;
        let closed = matches!(to, "done" | "canceled").then(now);
        // In the same write as the state: a decision on a suggestion is the owner's only while
        // nobody else has taken it out of Incoming, closed it or returned it there since.
        self.conn.execute(
            "UPDATE tasks SET state=?2, sentence=?3, closed=?4, owner_decision = CASE
               WHEN owner_decision IS NULL THEN NULL
               WHEN ?5 AND (?2 = 'canceled' OR ?6 = 'incoming' AND ?2 = 'ready') THEN 'new'
               WHEN ?2 IN ('canceled', 'incoming') OR ?6 = 'incoming' THEN ''
               ELSE owner_decision END
             WHERE id=?1",
            params![id, to, sentence, closed, owner, from],
        )?;
        if from == "incoming" && to == "ready" {
            // Approved work joins the end of the queue, or goes before what already waits for it.
            self.conn.execute(
                "UPDATE tasks SET position=coalesce(
                   (SELECT (w.position + coalesce((SELECT max(p.position) FROM tasks p
                              WHERE p.position < w.position), w.position - 1)) / 2
                    FROM needs n JOIN tasks w ON w.id = n.task
                    WHERE n.needs = ?1 AND w.state NOT IN ('done','canceled','incoming')
                    ORDER BY w.position LIMIT 1),
                   (SELECT max(position)+1 FROM tasks)) WHERE id=?1",
                [id],
            )?;
        }
        self.event(Some(id), &format!("#{id} is {to}. {sentence}"))
    }

    /// The suggestions that the owner took up or rejected since the Lead last learned.
    pub fn undigested_decisions(&self) -> Result<Vec<Task>> {
        self.tasks("WHERE owner_decision = 'new' ORDER BY id")
    }

    /// The Lead has learned from these decisions; one the owner changed meanwhile stays new.
    pub fn digested(&self, decided: &[Task]) -> Result<()> {
        for task in decided {
            self.conn.execute(
                "UPDATE tasks SET owner_decision = 'learned'
                 WHERE id = ?1 AND owner_decision = 'new' AND state = ?2",
                params![task.id, task.state],
            )?;
        }
        Ok(())
    }

    /// The next task that can run: the active one, else the first ready one whose needs are met.
    pub fn next(&self) -> Result<Option<Task>> {
        Ok(self
            .tasks(
                "WHERE state = 'active' OR (state = 'ready' AND NOT EXISTS (
                   SELECT 1 FROM needs n JOIN tasks o ON o.id = n.needs
                   WHERE n.task = t.id AND o.state NOT IN ('done','canceled')))
                 ORDER BY state = 'active' DESC, position, id LIMIT 1",
            )?
            .pop())
    }

    /// The tasks that this one needs and that are not finished.
    pub fn unmet(&self, task: &Task) -> Result<Vec<Task>> {
        let mut unmet = Vec::new();
        for need in &task.needs {
            let need = self.task(*need)?;
            if !need.closed() {
                unmet.push(need);
            }
        }
        Ok(unmet)
    }

    // Steps

    /// Whether the project's cleanup command is running.
    pub fn cleaning_up(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM steps WHERE step='cleanup' AND state='running')",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn start_step(&self, new: &NewStep) -> Result<i64> {
        let task = new.task;
        self.conn.execute(
            "INSERT INTO steps (task, run, round, step, kind, provider, model, effort, workflow,
               workflow_hash, prompt, prompt_hash, command, tree, state, started, by_reply, git)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,'running',?15,?16,?17)",
            params![
                task.map(|t| t.id),
                task.map_or(0, |t| t.run),
                task.map_or(0, |t| t.round),
                new.step,
                new.kind,
                new.model.map(|m| &m.provider),
                new.model.map(|m| &m.model),
                new.model.and_then(|m| m.effort.as_ref()),
                task.map(|t| &t.workflow),
                new.workflow_hash,
                new.prompt.map(|p| p.0),
                new.prompt.map(|p| p.1),
                new.command,
                new.tree,
                now(),
                new.by_reply,
                new.git.map(Git::name)
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn end_step(
        &self,
        id: i64,
        state: &str,
        sentence: &str,
        result: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET state=?2, sentence=?3, result=?4, finished=?5 WHERE id=?1",
            params![id, state, sentence, result, now()],
        )?;
        Ok(())
    }

    /// Ends a check that ran and passed, together with the tree it vouches for, if any.
    pub fn pass_check(&self, id: i64, sentence: &str, verified: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET state='passed', sentence=?2, verified_tree=?3, finished=?4
             WHERE id=?1",
            params![id, sentence, verified, now()],
        )?;
        Ok(())
    }

    /// Records that nothing happens in these steps from now on, until `start_clock`: that is no
    /// working time.
    pub fn stop_clock(&self, steps: &[i64]) -> Result<()> {
        for step in steps {
            self.conn.execute(
                "INSERT INTO waits (step, since) VALUES (?1, ?2)",
                [*step, now()],
            )?;
        }
        Ok(())
    }

    pub fn start_clock(&self, steps: &[i64]) -> Result<()> {
        for step in steps {
            self.conn.execute(
                "UPDATE waits SET until=?2 WHERE step=?1 AND until IS NULL",
                [*step, now()],
            )?;
        }
        Ok(())
    }

    /// Marks steps as waiting: nothing happens in them until `until`, or until the owner asks.
    pub fn hold_steps(&self, steps: &[i64], sentence: &str, until: Option<i64>) -> Result<()> {
        for step in steps {
            self.conn.execute(
                "UPDATE steps SET state='waiting', sentence=?2, until=?3 WHERE id=?1",
                params![step, sentence, until],
            )?;
        }
        Ok(())
    }

    /// Marks waiting steps as running again.
    pub fn resume_steps(&self, steps: &[i64]) -> Result<()> {
        for step in steps {
            self.conn.execute(
                "UPDATE steps SET state='running', sentence='', until=NULL
                 WHERE id=?1 AND state='waiting'",
                [step],
            )?;
        }
        Ok(())
    }

    /// When a waiting step asks its provider again.
    pub fn waits_until(&self, step: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT coalesce(until, 0) FROM steps WHERE id=?1",
            [step],
            |r| r.get(0),
        )?)
    }

    /// Whether a step waits for a limit and its process is there to ask again.
    pub fn limited(&self, replying: bool, running: bool) -> Result<bool> {
        Ok(self.conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM steps WHERE {ASKS_AGAIN})"),
            [replying, running],
            |r| r.get(0),
        )?)
    }

    /// Makes every such step ask its provider at once. Returns whether there was one.
    pub fn check_limits(&self, replying: bool, running: bool) -> Result<bool> {
        let asked = self.conn.execute(
            &format!("UPDATE steps SET until=0 WHERE {ASKS_AGAIN}"),
            [replying, running],
        )?;
        Ok(asked > 0)
    }

    /// Remembers the newest step at the moment a runner starts: what failed before it was there
    /// for the owner to read.
    pub fn note_runner_start(&self) -> Result<()> {
        let newest: i64 =
            self.conn
                .query_row("SELECT COALESCE(max(id), 0) FROM steps", [], |r| r.get(0))?;
        self.set_meta("runner_started_after", &newest.to_string())
    }

    /// How `command` failed when it cleaned up the project's folder: the last time, if it failed
    /// then, and otherwise the newest failure since a runner was last started, if there was one.
    pub fn cleanup_failed(&self, command: &str) -> Result<Option<CleanupFailure>> {
        let cleanups = "task IS NULL AND step='cleanup' AND command=?1";
        let newest: Option<(i64, String, String)> = self
            .conn
            .query_row(
                &format!(
                    "SELECT id, state, sentence FROM steps
                      WHERE {cleanups} AND state IN ('passed','failed')
                      ORDER BY id DESC LIMIT 1"
                ),
                [command],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((worked, state, sentence)) = newest else {
            return Ok(None);
        };
        if state == "failed" {
            return Ok(Some(CleanupFailure {
                sentence,
                times: 1,
                still: true,
            }));
        }
        // Only failures before the success just read, so it is one that came after them.
        let mark: i64 = self.meta("runner_started_after")?.parse().unwrap_or(0);
        let (times, sentence): (u32, Option<String>) = self.conn.query_row(
            &format!(
                "SELECT count(*), (SELECT sentence FROM steps WHERE {cleanups} AND state='failed'
                                     AND id BETWEEN ?2 AND ?3
                                     ORDER BY id DESC LIMIT 1)
                   FROM steps WHERE {cleanups} AND state='failed' AND id BETWEEN ?2 AND ?3"
            ),
            params![command, mark + 1, worked],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(sentence.map(|sentence| CleanupFailure {
            sentence,
            times,
            still: false,
        }))
    }

    /// Why the newest finished measurement of `command` failed, if it did: the coverage figure
    /// is then not a fresh one. It ends when the command works again or is changed.
    pub fn coverage_failed(&self, command: &str) -> Result<Option<String>> {
        let newest: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT state, sentence FROM steps
                  WHERE task IS NULL AND step='coverage' AND command=?1
                    AND state IN ('passed','failed')
                  ORDER BY id DESC LIMIT 1",
                [command],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(newest.and_then(|(state, sentence)| (state == "failed").then_some(sentence)))
    }

    /// Why the runner does nothing, if all it has begun waits. The Lead's replies to the owner
    /// are not the runner's: work can go on beside them.
    pub fn runner_waits(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT sentence FROM steps WHERE state='waiting' AND NOT by_reply
                   AND NOT EXISTS (SELECT 1 FROM steps WHERE state='running' AND NOT by_reply)
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Whether the runner is at a step, waiting or not.
    pub fn runner_busy(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM steps
               WHERE state IN ('running', 'waiting') AND NOT by_reply)",
            [],
            |r| r.get(0),
        )?)
    }

    /// Why the reply to the owner waits, if it does. Only asked while one is at work.
    pub fn reply_waits(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT sentence FROM steps WHERE state='waiting' AND by_reply
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Once after an upgrade, and only while no runner works: records `reason` as why the queue
    /// stopped if the steps show that a runner of the earlier version died. A reason that is
    /// recorded already stays.
    pub fn recover_stop(&self, reason: &str) -> Result<()> {
        if self.meta("stop_unrecorded")?.is_empty() {
            return Ok(());
        }
        self.conn.execute(
            &format!(
                "UPDATE meta SET value=?2 WHERE key='halted' AND value=''
                   AND EXISTS ({RUNNER_DIED})"
            ),
            [ABANDONED, reason],
        )?;
        self.set_meta("stop_unrecorded", "")
    }

    /// Ends what a process left open that is gone: the runner, or the one that replies. Each step
    /// keeps the time up to the last moment its process was seen working on it.
    pub fn end_abandoned(&self, replies: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET state='interrupted', sentence=?2,
               finished=max(started, coalesce(alive, started)), until=NULL
             WHERE state IN ('running','waiting') AND by_reply = ?1",
            params![replies, ABANDONED],
        )?;
        Ok(())
    }

    /// Ends the step if nothing has ended it yet.
    pub fn end_open_step(&self, id: i64, state: &str, sentence: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET state=?2, sentence=?3, finished=?4, until=NULL
             WHERE id=?1 AND state IN ('running','waiting')",
            params![id, state, sentence, now()],
        )?;
        Ok(())
    }

    /// Records that the runner is still working on the steps it has open.
    pub fn runner_alive(&self) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET alive=?1 WHERE state IN ('running','waiting') AND NOT by_reply",
            [now()],
        )?;
        Ok(())
    }

    pub fn step_session(&self, id: i64, session: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET session=?2 WHERE id=?1",
            params![id, session],
        )?;
        Ok(())
    }

    /// Adds what one provider turn used; a step can take several turns.
    pub fn step_usage(&self, id: i64, usage: &Usage) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET input=coalesce(input,0)+?2, cached=coalesce(cached,0)+?3,
               output=coalesce(output,0)+?4 WHERE id=?1",
            params![id, usage.input, usage.cached, usage.output],
        )?;
        Ok(())
    }

    pub fn steps(&self, task: i64) -> Result<Vec<StepRow>> {
        self.query_steps("WHERE task = ?1 ORDER BY id DESC", [task])
    }

    pub fn query_steps(&self, filter: &str, values: impl rusqlite::Params) -> Result<Vec<StepRow>> {
        let mut statement = self
            .conn
            .prepare(&format!("SELECT * FROM steps {filter}"))?;
        let rows = statement.query_map(values, |row| {
            let model: Option<String> = row.get("model")?;
            let effort: Option<String> = row.get("effort")?;
            Ok(StepRow {
                id: row.get("id")?,
                task: row.get("task")?,
                run: row.get("run")?,
                round: row.get("round")?,
                step: row.get("step")?,
                by_reply: row.get("by_reply")?,
                kind: row.get("kind")?,
                git: row.get("git")?,
                model: [model, effort]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" "),
                session: row.get("session")?,
                prompt: row.get("prompt")?,
                state: row.get("state")?,
                sentence: row.get("sentence")?,
                result: row.get("result")?,
                tree: row.get("tree")?,
                shown: row.get("shown")?,
                dir: row.get("dir")?,
                started: row.get("started")?,
                finished: row.get("finished")?,
                alive: row.get("alive")?,
                input: row.get("input")?,
                cached: row.get("cached")?,
                output: row.get("output")?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The newest result of a kind of step in the task's current attempt.
    pub fn last_result(&self, task: &Task, filter: &str) -> Result<Option<StepRow>> {
        Ok(self
            .query_steps(
                &format!("WHERE task=?1 AND run=?2 AND {filter} ORDER BY id DESC LIMIT 1"),
                [task.id, task.run],
            )?
            .pop())
    }

    // Discussion

    /// The topic for a task, or the project's own topic, created when first needed.
    pub fn topic_for(&self, task: Option<i64>) -> Result<i64> {
        let found = self
            .conn
            .query_row(
                "SELECT id FROM topics WHERE task IS ?1 ORDER BY id LIMIT 1",
                [task],
                |r| r.get(0),
            )
            .optional()?;
        match (found, task) {
            (Some(id), _) => Ok(id),
            (None, Some(id)) => self.new_topic(task, &self.task(id)?.title),
            (None, None) => self.new_topic(None, "Project"),
        }
    }

    pub fn new_topic(&self, task: Option<i64>, title: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO topics (task, title, created) VALUES (?1, ?2, ?3)",
            params![task, title, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn topics(&self) -> Result<Vec<Topic>> {
        let mut statement = self.conn.prepare(
            "SELECT t.id, t.task, t.title, count(m.id),
               coalesce(sum(m.author <> 'owner' AND NOT m.seen), 0), t.created
             FROM topics t LEFT JOIN messages m ON m.topic = t.id
             GROUP BY t.id ORDER BY t.id DESC",
        )?;
        let rows = statement.query_map([], |r| {
            Ok(Topic {
                id: r.get(0)?,
                task: r.get(1)?,
                title: r.get(2)?,
                total: r.get(3)?,
                unread: r.get(4)?,
                created: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Posts a message. The Lead's and the developer's own words need no answer from the Lead.
    pub fn post(&self, topic: i64, author: &str, body: &str) -> Result<i64> {
        if body.trim().is_empty() {
            bail!("The message is empty.");
        }
        self.conn.execute(
            "INSERT INTO messages (topic, author, body, created, seen, answered)
             VALUES (?1, ?2, ?3, ?4, ?2 = 'owner', ?2 <> 'owner')",
            params![topic, author, body.trim(), now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn messages(&self, filter: &str, value: i64) -> Result<Vec<Message>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT m.id, m.topic, m.author, m.body, m.created, m.edited IS NOT NULL,
               m.answered
             FROM messages m JOIN topics t ON t.id = m.topic WHERE {filter} ORDER BY m.id"
        ))?;
        let rows = statement.query_map([value], |r| {
            Ok(Message {
                id: r.get(0)?,
                topic: r.get(1)?,
                author: r.get(2)?,
                body: r.get(3)?,
                created: r.get(4)?,
                edited: r.get(5)?,
                answered: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The topics that `filter` picks, a condition on `t`, with what their summaries say.
    pub fn summaries(&self, filter: &str, value: i64) -> Result<Vec<Summary>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT t.id, t.title, t.asked, t.summary, t.summarized, t.refused, t.failed
             FROM topics t WHERE {filter} ORDER BY t.id"
        ))?;
        let rows = statement.query_map([value], |r| {
            let (refused, failed): (String, String) = (r.get(5)?, r.get(6)?);
            let missed = match (refused.is_empty(), failed.is_empty()) {
                (false, _) => Some(Missed::Refused(refused)),
                (_, false) => Some(Missed::Failed(failed)),
                _ => None,
            };
            Ok(Summary {
                topic: r.get(0)?,
                title: r.get(1)?,
                asked: r.get(2)?,
                summary: r.get(3)?,
                upto: r.get(4)?,
                missed,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps a new summary of a topic, made from its summary up to `from` and the messages after
    /// it that were `read` at `at`. In the same statement it makes sure that the summary is still
    /// up to `from` and that those messages are still all there and unchanged; if not, nothing is
    /// kept and the result is false, as the new summary would not say what they say.
    pub fn keep_summary(
        &self,
        topic: i64,
        from: i64,
        read: &[Message],
        at: i64,
        asked: &str,
        summary: &str,
    ) -> Result<bool> {
        let Some(last) = read.last() else {
            return Ok(false);
        };
        let kept = self.conn.execute(
            "UPDATE topics SET asked=?4, summary=?5, summarized=?3, refused='', failed=''
             WHERE id=?1 AND summarized=?2
               AND (SELECT count(*) FROM messages WHERE topic=?1 AND id>?2 AND id<=?3) = ?6
               AND NOT EXISTS (SELECT 1 FROM messages
                     WHERE topic=?1 AND id>?2 AND id<=?3 AND edited>=?7)",
            params![
                topic,
                from,
                last.id,
                asked.trim(),
                summary.trim(),
                read.len() as i64,
                at
            ],
        )?;
        Ok(kept == 1)
    }

    /// Remembers why the operator's newest try at a topic's summary left none, for the owner.
    pub fn miss_summary(&self, topic: i64, missed: &Missed) -> Result<()> {
        let (refused, failed) = match missed {
            Missed::Refused(line) => (line.as_str(), ""),
            Missed::Failed(reason) => ("", reason.as_str()),
        };
        self.conn.execute(
            "UPDATE topics SET refused=?2, failed=?3 WHERE id=?1",
            params![topic, refused, failed],
        )?;
        Ok(())
    }

    /// Whether the owner wrote something that the Lead has not answered.
    pub fn unanswered(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE NOT answered)",
            [],
            |r| r.get(0),
        )?)
    }

    /// A blocked task about which the owner wrote something that the Lead has not answered.
    pub fn blocked_unanswered(&self) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT k.id FROM messages m JOIN topics t ON t.id = m.topic
                 JOIN tasks k ON k.id = t.task
                 WHERE NOT m.answered AND k.state = 'blocked' ORDER BY m.id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Gives a message new words, which the Lead has to read.
    pub fn edit_message(&self, id: i64, body: &str) -> Result<()> {
        let change = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        self.forget_what_came_of(id)?;
        self.conn.execute(
            "UPDATE messages SET body=?2, edited=?3, answered=0 WHERE id=?1",
            params![id, body, now()],
        )?;
        Ok(change.commit()?)
    }

    pub fn delete_message(&self, id: i64) -> Result<()> {
        let change = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        self.forget_what_came_of(id)?;
        self.conn
            .execute("DELETE FROM messages WHERE id=?1", [id])?;
        Ok(change.commit()?)
    }

    pub fn delete_topic(&self, id: i64) -> Result<()> {
        let change = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        self.conn.execute(
            "DELETE FROM notes WHERE id IN (SELECT note FROM messages WHERE topic=?1)",
            [id],
        )?;
        self.conn.execute("DELETE FROM topics WHERE id=?1", [id])?;
        Ok(change.commit()?)
    }

    /// A summary that covers a message no longer says what the topic says once the message is
    /// changed or gone. Agents read the messages again, until the operator summarizes anew. What
    /// the Lead told the developer because of the message no longer holds either.
    fn forget_what_came_of(&self, message: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM notes WHERE id = (SELECT note FROM messages WHERE id=?1)",
            [message],
        )?;
        self.conn.execute(
            "UPDATE topics SET asked='', summary='', summarized=0
             WHERE summarized >= ?1 AND id = (SELECT topic FROM messages WHERE id=?1)",
            [message],
        )?;
        Ok(())
    }

    /// The owner can discard the record without changing any of the original messages.
    pub fn forget_summary(&self, topic: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE topics SET asked='', summary='', summarized=0 WHERE id=?1",
            [topic],
        )?;
        Ok(())
    }

    // Small things

    pub fn event(&self, task: Option<i64>, text: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO events (at, task, text) VALUES (?1, ?2, ?3)",
            params![now(), task, text.trim()],
        )?;
        Ok(())
    }

    pub fn meta(&self, key: &str) -> Result<String> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
            .optional()?
            .unwrap_or_default())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn remember_version(&self, hash: &str, name: &str, content: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO versions VALUES (?1, ?2, ?3, ?4)",
            params![hash, name, content, now()],
        )?;
        Ok(())
    }
}

/// Refuses a change of state that the life cycle does not allow.
pub fn may_become(task: &Task, to: &str) -> Result<()> {
    let allowed = matches!(
        (task.state.as_str(), to),
        ("incoming", "ready" | "canceled" | "done")
            | (
                "ready",
                "incoming" | "active" | "blocked" | "canceled" | "done"
            )
            | ("active", "ready" | "blocked" | "failed" | "done")
            | (
                "blocked" | "failed",
                "ready" | "incoming" | "canceled" | "done"
            )
    );
    if !allowed {
        bail!(
            "Task #{} is {}; it cannot become {to}.",
            task.id,
            task.state
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_from_before_a_column_gets_it_and_a_new_one_is_left_alone() {
        let conn = Connection::open_in_memory().unwrap();
        add_new_columns(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE tasks (id INTEGER PRIMARY KEY, source TEXT, state TEXT, sentence TEXT,
               source_task INTEGER, created INTEGER);
             CREATE TABLE steps (id INTEGER PRIMARY KEY, task INTEGER, kind TEXT, result TEXT,
               finished INTEGER, until, verified_tree, shown, alive, by_reply, git,
               waits_unrecorded);
             CREATE TABLE events (id INTEGER PRIMARY KEY, task INTEGER, text TEXT);
             INSERT INTO tasks (id, source, state, sentence, source_task) VALUES (4, 'owner', 'canceled', 'No.', NULL),
               (5, 'lead', 'canceled', 'Not important', NULL),
               (6, 'lead', 'canceled', 'The Lead rejected it: Too small.', NULL),
               (7, 'lead', 'done', 'Delivered.', 4), (8, 'lead', 'incoming', '', NULL),
               (9, 'lead', 'done', 'Delivered.', NULL),
               (10, 'lead', 'canceled', 'The Lead rejected it: Too small.', NULL),
               (11, 'lead', 'canceled', 'Skip this week.', NULL),
               (12, 'lead', 'incoming', '', NULL), (13, 'lead', 'incoming', '', NULL);
             INSERT INTO tasks VALUES (14, 'lead', 'incoming', '', 4, 20),
               (15, 'lead', 'incoming', '', 4, 40);
             INSERT INTO steps (id, task, kind, result, finished) VALUES
               (1, 4, 'lead', '{\"action\":\"stop\",\"replacement\":{\"title\":\"I\"}}', 20),
               (2, 4, 'developer', 'Not JSON', 30),
               (3, 4, 'lead', '{\"follow_ups\":[{\"title\":\"J\"}]}', 40),
               (4, 4, 'lead', '{\"answer\":\"Yes.\"}', 40);
             INSERT INTO events (task, text) VALUES
               (14, '#14 is in Incoming: I'), (15, '#15 is in Incoming: J'),
               (5, '#5 is in Incoming: A'), (6, '#6 is in Incoming: B'),
               (7, '#7 is in Incoming: C'), (8, '#8 is in Incoming: D'),
               (9, '#9 is in Incoming: E'), (10, '#10 is in Incoming: F'),
               (7, '#7 is ready. Approved by the owner.'),
               (9, '#9 is ready. Approved by the owner.'),
               (10, '#10 is ready. Approved by the owner.'),
               (9, '#9 is incoming. Returned by the owner.'),
               (10, '#10 is incoming. Returned by the owner.'),
               (9, '#9 is ready. The Lead chose it: Worth it.'),
               (11, '#11 is queued, as scheduled: review.'),
               (12, '#12 is in Incoming: G. #6 cannot pass its check until it is solved.'),
               (13, '#13 is in Incoming: H. Until it is done, part of #5 can be tried only in a special environment.');",
        )
        .unwrap();
        for _ in 0..2 {
            add_new_columns(&conn).unwrap();
        }
        let fault: bool = conn
            .query_row("SELECT fault FROM tasks WHERE id=4", [], |r| r.get(0))
            .unwrap();
        assert!(!fault);
        // The Lead learns from what the owner decided on suggestions before: not from its own
        // grooming, from an approval someone else overruled, or from skipping scheduled work.
        let decided: String = conn
            .query_row(
                "SELECT group_concat(id || ':' || coalesce(owner_decision, 'none'), ' ')
                 FROM tasks",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            decided,
            "4:none 5:new 6: 7:new 8: 9: 10: 11:none 12: 13: 14: 15:"
        );
        // Which task led to a suggestion: its source task, or the one named where it was filed.
        let filed: String = conn
            .query_row(
                "SELECT group_concat(id || ':' || coalesce(filed_by, 'none'), ' ')
                 FROM tasks",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            filed,
            "4:none 5:none 6:none 7:4 8:none 9:none 10:none 11:none 12:6 13:5 14:4 15:4"
        );
        // Which answer of the Lead made it: the last call that stopped the task, or its report.
        let made: String = conn
            .query_row(
                "SELECT group_concat(id || ':' || suggested_in, ' ') FROM tasks",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(made, "14:1 15:3");
    }

    #[test]
    fn an_old_database_keeps_its_rows_and_accepts_new_roles_and_states() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE steps (id INTEGER PRIMARY KEY AUTOINCREMENT,
               kind TEXT NOT NULL CHECK (kind IN ('lead','developer','reviewer','check','git')),
               state TEXT NOT NULL CHECK (state IN ('running','passed','failed','interrupted','error')));
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT,
               author TEXT NOT NULL CHECK (author IN ('owner','lead','developer')));
             INSERT INTO steps VALUES (7, 'lead', 'passed'); INSERT INTO messages VALUES (3, 'owner');",
        )
        .unwrap();
        for _ in 0..2 {
            drop_old_rules(&conn).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO steps (kind, state) VALUES ('operator', 'waiting');
             INSERT INTO messages (author) VALUES ('operator');",
        )
        .unwrap();
        let rows: String = conn
            .query_row(
                "SELECT (SELECT group_concat(id || kind || state) FROM steps)
                   || (SELECT group_concat(id || author) FROM messages)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, "7leadpassed,8operatorwaiting3owner,4operator");
    }
}
