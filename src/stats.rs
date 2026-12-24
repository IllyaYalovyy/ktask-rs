//! The metrics that compare workflows, prompts and models. A value without data is N/A.
use crate::db::Db;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// What one coverage measurement found.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct Coverage {
    /// Lines that can run, and those that tests reached.
    pub lines: i64,
    pub covered: i64,
}

impl Coverage {
    /// The totals of an lcov report, the format that coverage tools of most languages write.
    pub fn of_lcov(report: &str) -> Option<Self> {
        let sum = |key: &str| -> i64 {
            report
                .lines()
                .filter_map(|line| line.strip_prefix(key)?.trim().parse::<i64>().ok())
                .sum()
        };
        let (lines, covered) = (sum("LF:"), sum("LH:"));
        (lines > 0).then_some(Self { lines, covered })
    }

    fn percent(&self) -> String {
        format!("{:.1}%", 100.0 * self.covered as f64 / self.lines as f64)
    }

    pub fn sentence(&self) -> String {
        format!(
            "Tests reach {} of the lines: {} of {}.",
            self.percent(),
            crate::text::amount(self.covered),
            crate::text::amount(self.lines)
        )
    }
}

/// The state of the whole project at the end of a period.
#[derive(Clone, Debug, PartialEq)]
pub struct Period {
    name: String,
    /// Tasks that are neither done nor cancelled, Incoming included.
    pub backlog: i64,
    /// How many more than a week before.
    pub growth: i64,
    /// The latest measurement by then.
    pub coverage: Option<Coverage>,
    /// Why the newest measurement failed, so that `coverage` is an old one. Only the current
    /// week has it.
    pub coverage_failed: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub name: String,
    pub delivered: i64,
    pub first_pass: i64,
    pub rejected: i64,
    pub repairs: i64,
    /// Tokens that models read anew, read again from a cache, and wrote.
    pub input: i64,
    pub cached: i64,
    pub output: i64,
    pub check_seconds: i64,
    pub agent_seconds: i64,
    pub elapsed_seconds: i64,
    pub questions: i64,
    /// Findings the Lead labelled, and those it called duplicates.
    pub findings: i64,
    pub duplicates: i64,
    /// Complete runs of the full check that passed, and the time they took together.
    pub full_checks: i64,
    pub full_check_seconds: i64,
    /// Suggestions that these tasks filed into Incoming; of them, the ones the owner took up or
    /// rejected, and the ones the Lead rejected itself.
    pub suggested: i64,
    pub taken_up: i64,
    pub owner_rejected: i64,
    pub lead_rejected: i64,
    /// Whether the group stands for the report that made the suggestions, which decides nothing
    /// else about its tasks: only the suggestions are compared then.
    pub by_report: bool,
    /// Only where the group is a period: all tasks, or one week.
    pub period: Option<Period>,
}

pub const GROUPS: [&str; 7] = [
    "all",
    "workflow",
    "prompts",
    "model",
    "report",
    "complexity",
    "week",
];

impl Group {
    fn per(&self, total: f64) -> Option<f64> {
        (self.delivered > 0).then(|| total / self.delivered as f64)
    }

    /// The name and value of each metric, as shown to the owner.
    pub fn metrics(&self) -> Vec<(&'static str, String)> {
        let number = |v: Option<f64>, f: fn(f64) -> String| v.map_or("N/A".into(), f);
        let time = |v: f64| crate::text::duration(v as i64);
        let percent = |v: f64| format!("{:.0}%", v * 100.0);
        let tokens = |v: i64| number(self.per(v as f64), |v| crate::text::amount(v as i64));
        let share = |part: i64, of: i64| (of > 0).then(|| part as f64 / of as f64);
        let delivered = ("Delivered", self.delivered.to_string());
        let suggestions = [
            (
                "Suggestions per task",
                number(self.per(self.suggested as f64), |v| format!("{v:.1}")),
            ),
            (
                "Suggestions you reject",
                number(
                    share(self.owner_rejected, self.owner_rejected + self.taken_up),
                    percent,
                ),
            ),
            (
                "Lead's own rejections",
                number(share(self.lead_rejected, self.suggested), percent),
            ),
        ];
        if self.by_report {
            return std::iter::once(delivered).chain(suggestions).collect();
        }
        let mut metrics = vec![
            delivered,
            (
                "Without repairs",
                number(self.per(self.first_pass as f64), percent),
            ),
            (
                "Rejected by you",
                number(self.per(self.rejected as f64), percent),
            ),
            (
                "Repairs per task",
                number(self.per(self.repairs as f64), |v| format!("{v:.1}")),
            ),
            ("New tokens per task", tokens(self.input)),
            ("Reread tokens per task", tokens(self.cached)),
            ("Written tokens per task", tokens(self.output)),
            (
                "Agent time per task",
                number(self.per(self.agent_seconds as f64), time),
            ),
            (
                "Check time per task",
                number(self.per(self.check_seconds as f64), time),
            ),
            (
                "Start to delivery",
                number(self.per(self.elapsed_seconds as f64), time),
            ),
            (
                "Questions per task",
                number(self.per(self.questions as f64), |v| format!("{v:.1}")),
            ),
        ];
        metrics.extend(suggestions);
        metrics.extend([
            (
                "Duplicate findings",
                number(share(self.duplicates, self.findings), percent),
            ),
            (
                "Full check, one run",
                number(share(self.full_check_seconds, self.full_checks), time),
            ),
        ]);
        if let Some(period) = &self.period {
            let coverage = period.coverage.map_or("N/A".into(), |c| c.percent());
            metrics.extend([
                ("Backlog", period.backlog.to_string()),
                ("Backlog growth, week", format!("{:+}", period.growth)),
            ]);
            match &period.coverage_failed {
                Some(why) => metrics.extend([
                    (
                        "Line coverage",
                        format!("{coverage}, the newest measurement failed"),
                    ),
                    ("Why it failed", crate::text::ended(why)),
                ]),
                None => metrics.push(("Line coverage", coverage)),
            }
        }
        metrics
    }
}

/// Every week since the first task, the newest first: the backlog at its end (now, for this
/// week), its growth, and the coverage measured by then.
fn weeks(db: &Db) -> Result<Vec<Period>> {
    let open_at = |at: &str| {
        format!(
            "(SELECT count(*) FROM tasks WHERE created < {at} AND (closed IS NULL OR closed >= {at}))"
        )
    };
    let query = format!(
        "WITH RECURSIVE week(day) AS (
           SELECT date(min(created), 'unixepoch', 'localtime', {MONDAY}) FROM tasks
           UNION ALL
           SELECT date(day, '+7 days') FROM week
             WHERE date(day, '+7 days') <= date(?1, 'unixepoch', 'localtime')),
         span AS (SELECT day, CAST(strftime('%s', day, 'utc') AS INTEGER) AS s,
             CAST(strftime('%s', day, '+7 days', 'utc') AS INTEGER) AS e
           FROM week WHERE day IS NOT NULL)
         SELECT 'Week of ' || day, {}, {},
           (SELECT result FROM steps WHERE task IS NULL AND step = 'coverage'
              AND state = 'passed' AND started < e ORDER BY id DESC LIMIT 1)
         FROM span ORDER BY day DESC",
        open_at("e"),
        open_at("s"),
    );
    let mut statement = db.conn.prepare(&query)?;
    let rows = statement.query_map([crate::db::now()], |r| {
        let (end, start): (i64, i64) = (r.get(1)?, r.get(2)?);
        let coverage: Option<String> = r.get(3)?;
        Ok(Period {
            name: r.get(0)?,
            backlog: end,
            growth: end - start,
            coverage: coverage.and_then(|c| serde_json::from_str(&c).ok()),
            coverage_failed: None,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The Monday of a day's week, as SQLite date modifiers.
const MONDAY: &str = "'weekday 0', '-6 days'";

/// The step with the report on task `t`. It is told by its answer, as a workflow can give it a
/// prompt of any name.
const REPORT: &str = "(SELECT id FROM steps WHERE task = t.id AND state = 'passed'
    AND CASE WHEN kind = 'lead' THEN json_type(result, '$.follow_ups') END IS NOT NULL
    ORDER BY id DESC LIMIT 1)";

/// A complete run of the project's full check that passed.
const FULL_CHECK: &str = "kind = 'check' AND state = 'passed' AND dir <> '' AND command = ?1";

/// What the owner reads when a comparison has no rows.
pub fn no_groups(by: &str) -> &'static str {
    match by {
        "report" => {
            "No delivered task has a report of the Lead yet. This compares the suggestions in \
             those reports, so it needs a workflow with a report step, such as end-to-end."
        }
        _ => "Nothing is delivered yet.",
    }
}

/// Counts only tasks that were really delivered: marked as done by hand does not count.
/// `full_check` is the project's full check, whose run time is a metric.
pub fn groups(
    db: &Db,
    by: &str,
    full_check: Option<&str>,
    coverage_failed: Option<&str>,
) -> Result<Vec<Group>> {
    let key = match by {
        "all" => "'All tasks'",
        // The version matters: a changed workflow is another workflow.
        "workflow" => {
            "t.workflow || ' ' || coalesce((SELECT substr(workflow_hash, 1, 6) FROM steps
               WHERE task = t.id AND workflow_hash IS NOT NULL ORDER BY id DESC LIMIT 1), '')"
        }
        "prompts" => {
            "coalesce((SELECT group_concat(v, ' ') FROM (SELECT DISTINCT prompt || ':' ||
               substr(prompt_hash, 1, 6) AS v FROM steps WHERE task = t.id
               AND (prompt IN ('developer-implement','lead-design','lead-decide')
                 OR prompt LIKE 'review-%')
               ORDER BY prompt)), '')"
        }
        "model" => {
            "coalesce((SELECT model || ' ' || coalesce(effort, '') FROM steps WHERE task = t.id
               AND kind = 'developer' ORDER BY id LIMIT 1), '')"
        }
        "report" => &format!(
            "(SELECT prompt || ':' || substr(prompt_hash, 1, 6) || ' ' || model || ' ' ||
               coalesce(effort, '') FROM steps WHERE id = {REPORT})"
        ),
        "complexity" => "t.complexity",
        "week" => &format!("'Week of ' || date(t.closed, 'unixepoch', 'localtime', {MONDAY})"),
        _ => bail!("Group by one of: {}.", GROUPS.join(", ")),
    };
    let findings =
        |which: &str| format!("sum((SELECT count(*) FROM findings WHERE task = t.id{which}))");
    // What the tasks of a group filed into Incoming. The owner's decision stands only while
    // `owner_decision` says so; the Lead's own rejection is told by its sentence.
    // A report's row counts only what that very report made.
    let by_report = by == "report";
    let made = if by_report {
        format!(" AND s.suggested_in = {REPORT}")
    } else {
        String::new()
    };
    let suggestions = |which: &str| {
        format!(
            "sum((SELECT count(*) FROM tasks s WHERE s.filed_by = t.id
               AND s.owner_decision IS NOT NULL{made}{which}))"
        )
    };
    let query = format!(
        "WITH runs AS (
           SELECT task, max(round) AS rounds, sum(input) AS input, sum(cached) AS cached,
             sum(output) AS output,
             sum(CASE WHEN kind = 'check' THEN finished - started END) AS checks,
             sum(CASE WHEN kind IN ('lead','developer','reviewer')
                   THEN finished - started END) AS agents,
             -- Complete runs only: one that passed before on the same files took no time.
             count(CASE WHEN {FULL_CHECK} THEN 1 END) AS full_checks,
             sum(CASE WHEN {FULL_CHECK} THEN finished - started END) AS full_seconds
           FROM steps WHERE task IS NOT NULL GROUP BY task, run),
         -- All that the steps tell, read once: they hold whole answers of models, so reading them
         -- again for each figure takes long.
         work AS MATERIALIZED (
           SELECT task, sum(rounds) AS rounds, sum(input) AS input, sum(cached) AS cached,
             sum(output) AS output, sum(checks) AS checks, sum(agents) AS agents,
             sum(full_checks) AS full_checks, sum(full_seconds) AS full_seconds
           FROM runs GROUP BY task)
         SELECT {key} AS name, count(*),
           sum(t.run = 1 AND coalesce(w.rounds, 0) = 0),
           sum(t.verdict = 'rejected'),
           coalesce(sum(w.rounds), 0),
           coalesce(sum(w.input), 0), coalesce(sum(w.cached), 0), coalesce(sum(w.output), 0),
           coalesce(sum(w.checks), 0), coalesce(sum(w.agents), 0),
           coalesce(sum(t.closed - t.started), 0),
           sum((SELECT count(*) FROM events WHERE task = t.id AND text LIKE '%is blocked.%')),
           {}, {}, coalesce(sum(w.full_checks), 0), coalesce(sum(w.full_seconds), 0),
           {}, {}, {}, {}
         FROM tasks t LEFT JOIN work w ON w.task = t.id
         WHERE t.state = 'done' AND NOT t.manual
         -- A task without a report belongs to none.
         GROUP BY name HAVING name IS NOT NULL ORDER BY max(t.closed) DESC, max(t.id) DESC",
        findings(""),
        findings(" AND label = 'duplicate'"),
        suggestions(""),
        suggestions(" AND s.state <> 'canceled' AND s.owner_decision <> ''"),
        suggestions(" AND s.state = 'canceled' AND s.owner_decision <> ''"),
        suggestions(
            " AND s.state = 'canceled' AND s.owner_decision = ''
               AND s.sentence LIKE 'The Lead rejected it:%'"
        ),
    );
    let mut statement = db.conn.prepare(&query)?;
    let rows = statement.query_map([full_check.unwrap_or_default()], |r| {
        Ok(Group {
            name: r.get(0)?,
            delivered: r.get(1)?,
            first_pass: r.get(2)?,
            rejected: r.get(3)?,
            repairs: r.get(4)?,
            input: r.get(5)?,
            cached: r.get(6)?,
            output: r.get(7)?,
            check_seconds: r.get(8)?,
            agent_seconds: r.get(9)?,
            elapsed_seconds: r.get(10)?,
            questions: r.get(11)?,
            findings: r.get(12)?,
            duplicates: r.get(13)?,
            full_checks: r.get(14)?,
            full_check_seconds: r.get(15)?,
            suggested: r.get(16)?,
            taken_up: r.get(17)?,
            owner_rejected: r.get(18)?,
            lead_rejected: r.get(19)?,
            by_report,
            period: None,
        })
    })?;
    let mut groups: Vec<Group> = rows.collect::<rusqlite::Result<_>>()?;
    match by {
        // The project as it is now, and how this week changed it.
        "all" => {
            if let (Some(all), Some(mut now)) = (groups.first_mut(), weeks(db)?.into_iter().next())
            {
                now.coverage_failed = coverage_failed.map(str::to_owned);
                all.period = Some(now);
            }
        }
        // Every week counts, also one in which nothing was delivered.
        "week" => {
            let delivered = std::mem::take(&mut groups);
            for (index, mut week) in weeks(db)?.into_iter().enumerate() {
                if index == 0 {
                    week.coverage_failed = coverage_failed.map(str::to_owned);
                }
                let group = delivered.iter().find(|g| g.name == week.name).cloned();
                groups.push(Group {
                    name: week.name.clone(),
                    period: Some(week),
                    ..group.unwrap_or_default()
                });
            }
        }
        _ => {}
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_lcov_report_is_summed_over_its_files() {
        let report = "SF:src/a.rs\nDA:1,1\nLF:10\nLH:9\nend_of_record\nSF:src/b.rs\nLF:30\nLH:21\nend_of_record\n";
        let coverage = Coverage::of_lcov(report).unwrap();
        assert_eq!(
            coverage,
            Coverage {
                lines: 40,
                covered: 30
            }
        );
        assert_eq!(
            coverage.sentence(),
            "Tests reach 75.0% of the lines: 30 of 40."
        );
        assert_eq!(Coverage::of_lcov("no report"), None);
    }
}
