//! One sentence about a project's health, from its last deliveries: is it time for a bug hunt or
//! for a refactoring? The limits are first guesses, kept together here.
use crate::db::Db;
use anyhow::Result;

/// The last deliveries, compared with as many before them.
pub const WINDOW: usize = 10;
/// Faults in that many results call for a bug hunt, or fewer if it is twice as many as before.
const MANY_FAULTS: i64 = 5;
const SOME_FAULTS: i64 = 3;
/// That many known faults without a fix call for one too.
const MANY_WAITING: i64 = 5;
/// Going back to the developer that often per task calls for a refactoring, or half as often if
/// that is one and a half times as often as before.
const MANY_RETURNS: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advice {
    BugHunt,
    Refactoring,
}

impl Advice {
    /// The prepared task that answers it.
    pub fn prepared(self) -> &'static str {
        match self {
            Self::BugHunt => "bug-hunt",
            Self::Refactoring => "architecture",
        }
    }
}

pub struct Health {
    pub sentence: String,
    pub advice: Option<Advice>,
}

/// What some delivered tasks cost afterwards.
#[derive(Clone, Copy)]
struct Period {
    tasks: usize,
    /// Faults that ordinary use reaches, found in their results, and results the owner rejected.
    /// Rare cases are left out: a bug hunt does not take them up.
    faults: i64,
    /// How often the work went back to the developer, for a repair or a failed check.
    returns: i64,
}

impl Period {
    fn of(db: &Db, tasks: &[i64]) -> Result<Self> {
        let ids: Vec<String> = tasks.iter().map(i64::to_string).collect();
        let ids = ids.join(",");
        let count = |query: String| db.conn.query_row(&query, [], |r| r.get::<_, i64>(0));
        let found = count(format!(
            "SELECT count(*) FROM tasks WHERE fault AND NOT edge_case AND source_task IN ({ids})"
        ))?;
        let rejected = count(format!(
            "SELECT count(*) FROM tasks WHERE verdict='rejected' AND id IN ({ids})"
        ))?;
        let returns = count(format!(
            "SELECT coalesce(sum(m), 0) FROM
               (SELECT max(round) AS m FROM steps WHERE task IN ({ids}) GROUP BY task, run)"
        ))?;
        Ok(Self {
            tasks: tasks.len(),
            faults: found + rejected,
            returns,
        })
    }

    fn returns_each(&self) -> f64 {
        self.returns as f64 / self.tasks.max(1) as f64
    }
}

fn faults(count: i64) -> String {
    match count {
        1 => "1 fault".into(),
        n => format!("{n} faults"),
    }
}

fn judge(now: Period, before: Option<Period>, waiting: i64) -> Health {
    if now.tasks < WINDOW {
        return Health {
            sentence: format!(
                "Too early to say: {} of {WINDOW} tasks are delivered.",
                now.tasks
            ),
            advice: None,
        };
    }
    let each = now.returns_each();
    let more_faults =
        before.is_some_and(|b| now.faults >= SOME_FAULTS && now.faults >= 2 * b.faults);
    let more_returns =
        before.is_some_and(|b| each >= MANY_RETURNS / 2.0 && each >= 1.5 * b.returns_each());
    if now.faults >= MANY_FAULTS || more_faults || waiting >= MANY_WAITING {
        let mut sentence = format!(
            "Time for a bug hunt: the last {WINDOW} tasks left {} in their results",
            faults(now.faults)
        );
        if let Some(before) = before {
            sentence += &format!(", the {WINDOW} before left {}", before.faults);
        }
        sentence += &format!(
            ", and {} without a fix.",
            match waiting {
                1 => "1 known fault is".into(),
                n => format!("{n} known faults are"),
            }
        );
        return Health {
            sentence,
            advice: Some(Advice::BugHunt),
        };
    }
    if each >= MANY_RETURNS || more_returns {
        let mut sentence = format!(
            "Time for a refactoring: each of the last {WINDOW} tasks went back to the developer {each:.1} times"
        );
        if let Some(before) = before {
            sentence += &format!(", {:.1} times before", before.returns_each());
        }
        return Health {
            sentence: sentence + ".",
            advice: Some(Advice::Refactoring),
        };
    }
    let mut sentence = format!(
        "Healthy: the last {WINDOW} tasks left {} in their results and went back to the developer {each:.1} times each",
        faults(now.faults)
    );
    if let Some(before) = before {
        sentence += &format!(
            " ({} and {:.1} for the {WINDOW} before)",
            before.faults,
            before.returns_each()
        );
    }
    Health {
        sentence: sentence + ".",
        advice: None,
    }
}

pub fn of(db: &Db) -> Result<Health> {
    let mut statement = db.conn.prepare(
        "SELECT id FROM tasks WHERE state='done' AND NOT manual ORDER BY closed DESC, id DESC LIMIT ?1",
    )?;
    let delivered: Vec<i64> = statement
        .query_map([2 * WINDOW as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let (now, before) = delivered.split_at(delivered.len().min(WINDOW));
    let before = match before.len() {
        WINDOW => Some(Period::of(db, before)?),
        _ => None,
    };
    let waiting = db.conn.query_row(
        "SELECT count(*) FROM tasks WHERE fault AND NOT edge_case
           AND state IN ('incoming','ready','active','blocked','failed')",
        [],
        |r| r.get(0),
    )?;
    Ok(judge(Period::of(db, now)?, before, waiting))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn period(faults: i64, returns: i64) -> Period {
        Period {
            tasks: WINDOW,
            faults,
            returns,
        }
    }

    #[test]
    fn nothing_is_said_before_there_is_enough_to_go_by() {
        let few = Period {
            tasks: 7,
            faults: 7,
            returns: 30,
        };
        let health = judge(few, None, 9);
        assert_eq!(health.advice, None);
        assert_eq!(
            health.sentence,
            "Too early to say: 7 of 10 tasks are delivered."
        );
    }

    #[test]
    fn faults_call_for_a_bug_hunt_and_returns_for_a_refactoring() {
        let health = judge(period(1, 8), Some(period(2, 9)), 1);
        assert_eq!(health.advice, None);
        assert_eq!(
            health.sentence,
            "Healthy: the last 10 tasks left 1 fault in their results and went back to the developer 0.8 times each (2 and 0.9 for the 10 before)."
        );
        // Many faults, or clearly more than before, or many that wait.
        assert_eq!(judge(period(5, 0), None, 0).advice, Some(Advice::BugHunt));
        assert_eq!(judge(period(4, 0), Some(period(4, 0)), 0).advice, None);
        let health = judge(period(4, 0), Some(period(2, 0)), 1);
        assert_eq!(health.advice, Some(Advice::BugHunt));
        assert_eq!(
            health.sentence,
            "Time for a bug hunt: the last 10 tasks left 4 faults in their results, the 10 before left 2, and 1 known fault is without a fix."
        );
        assert_eq!(judge(period(0, 0), None, 5).advice, Some(Advice::BugHunt));
        // Many returns to the developer, or clearly more than before.
        assert_eq!(judge(period(0, 19), None, 0).advice, None);
        assert_eq!(
            judge(period(0, 20), None, 0).advice,
            Some(Advice::Refactoring)
        );
        assert_eq!(judge(period(0, 14), Some(period(0, 10)), 0).advice, None);
        let health = judge(period(0, 15), Some(period(0, 10)), 0);
        assert_eq!(health.advice, Some(Advice::Refactoring));
        assert_eq!(
            health.sentence,
            "Time for a refactoring: each of the last 10 tasks went back to the developer 1.5 times, 1.0 times before."
        );
        // Faults come first: they reach users.
        assert_eq!(judge(period(6, 30), None, 0).advice, Some(Advice::BugHunt));
    }
}
