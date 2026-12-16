//! The metrics that compare workflows, prompts and models. A value without data is N/A.
use crate::db::Db;
use anyhow::{Result, bail};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub name: String,
    pub delivered: i64,
    pub first_pass: i64,
    pub rejected: i64,
    pub repairs: i64,
    pub cost: f64,
    /// Agent turns whose provider reported no cost; the cost above leaves them out.
    pub unpriced: i64,
    pub check_seconds: i64,
    pub agent_seconds: i64,
    pub elapsed_seconds: i64,
    pub questions: i64,
}

pub const GROUPS: [&str; 6] = ["all", "workflow", "prompts", "model", "complexity", "week"];

impl Group {
    fn per(&self, total: f64) -> Option<f64> {
        (self.delivered > 0).then(|| total / self.delivered as f64)
    }

    /// The name and value of each metric, as shown to the owner.
    pub fn metrics(&self) -> Vec<(&'static str, String)> {
        let number = |v: Option<f64>, f: fn(f64) -> String| v.map_or("N/A".into(), f);
        let time = |v: f64| crate::text::duration(v as i64);
        let percent = |v: f64| format!("{:.0}%", v * 100.0);
        let mut cost = number(self.per(self.cost), |v| format!("${v:.2}"));
        if self.unpriced > 0 {
            cost.push_str(&format!(" + {} turns without a price", self.unpriced));
        }
        vec![
            ("Delivered", self.delivered.to_string()),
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
            ("Cost per task", cost),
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
        ]
    }
}

/// Counts only tasks that were really delivered: marked as done by hand does not count.
pub fn groups(db: &Db, by: &str) -> Result<Vec<Group>> {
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
               AND prompt IN ('developer-implement','review','lead-design','lead-decide')
               ORDER BY prompt)), '')"
        }
        "model" => {
            "coalesce((SELECT model || ' ' || coalesce(effort, '') FROM steps WHERE task = t.id
               AND kind = 'developer' ORDER BY id LIMIT 1), '')"
        }
        "complexity" => "t.complexity",
        "week" => "strftime('%Y week %W', t.closed, 'unixepoch', 'localtime')",
        _ => bail!("Group by one of: {}.", GROUPS.join(", ")),
    };
    let spent = |kinds: &str| {
        format!(
            "coalesce(sum((SELECT sum(finished - started) FROM steps
               WHERE task = t.id AND kind {kinds} AND finished IS NOT NULL)), 0)"
        )
    };
    let query = format!(
        "SELECT {key} AS name, count(*),
           sum(t.run = 1 AND NOT EXISTS (SELECT 1 FROM steps WHERE task = t.id AND round > 0)),
           sum(t.verdict = 'rejected'),
           sum((SELECT coalesce(sum(m), 0) FROM
             (SELECT max(round) AS m FROM steps WHERE task = t.id GROUP BY run))),
           sum((SELECT coalesce(sum(cost), 0) FROM steps WHERE task = t.id)),
           sum((SELECT count(*) FROM steps WHERE task = t.id AND provider IS NOT NULL AND cost IS NULL)),
           {}, {},
           coalesce(sum(t.closed - t.started), 0),
           sum((SELECT count(*) FROM events WHERE task = t.id AND text LIKE '%is blocked.%'))
         FROM tasks t WHERE t.state = 'done' AND NOT t.manual
         GROUP BY name ORDER BY max(t.closed) DESC",
        spent("= 'check'"),
        spent("IN ('lead','developer','reviewer')"),
    );
    let mut statement = db.conn.prepare(&query)?;
    let rows = statement.query_map([], |r| {
        Ok(Group {
            name: r.get(0)?,
            delivered: r.get(1)?,
            first_pass: r.get(2)?,
            rejected: r.get(3)?,
            repairs: r.get(4)?,
            cost: r.get(5)?,
            unpriced: r.get(6)?,
            check_seconds: r.get(7)?,
            agent_seconds: r.get(8)?,
            elapsed_seconds: r.get(9)?,
            questions: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
