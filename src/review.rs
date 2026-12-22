//! What a reviewer reports and what the Lead makes of it. A developer only ever hears of the
//! findings that the Lead labels as blockers.
use crate::{db::Task, turn::Crew};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct Review {
    pub blockers: Vec<Problem>,
    pub follow_ups: Vec<Suggestion>,
}

impl crate::turn::Answer for Review {}

#[derive(Deserialize, Serialize)]
pub struct Problem {
    pub title: String,
    pub location: String,
    pub in_scope: bool,
    /// What someone does to reach it.
    pub trigger: String,
    /// What goes wrong then. `None` when an older version recorded the finding without asking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// How it affects them: who, how often and what it costs.
    #[serde(default)]
    pub impact: String,
    pub evidence: String,
    pub required: String,
    /// Which review reported it, when several looked at the work.
    #[serde(skip)]
    pub from: String,
}

#[derive(Deserialize)]
pub struct Suggestion {
    pub title: String,
    pub location: String,
    /// What someone does, and what goes wrong. `None` when an older version did not ask.
    #[serde(default)]
    pub trigger: Option<String>,
    #[serde(default)]
    pub failure: Option<String>,
    pub impact: String,
    #[serde(skip)]
    pub from: String,
}

/// What a review is called after its prompt: `review-code` is the code review.
pub fn name(prompt: &str) -> String {
    match prompt.strip_prefix("review-") {
        Some(focus) if focus != "repair" => format!("{focus} review"),
        _ => "review".into(),
    }
}

pub enum Finding {
    Problem(Problem),
    Suggestion(Suggestion),
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Label {
    Blocker,
    FollowUp,
    Dismissed,
    Duplicate,
}

impl Label {
    pub fn name(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::FollowUp => "follow-up",
            Self::Dismissed => "dismissed",
            Self::Duplicate => "duplicate",
        }
    }
}

/// The Lead's word on each finding, by its number in the list it was shown.
#[derive(Deserialize, Serialize)]
pub struct Decision {
    pub sentence: String,
    pub findings: Vec<Verdict>,
    /// What the reviewer missed, such as something the owner said meanwhile.
    pub missing: Vec<Problem>,
}

#[derive(Deserialize, Serialize)]
pub struct Verdict {
    pub number: usize,
    pub label: Label,
    pub reason: String,
}

impl Finding {
    pub fn title(&self) -> &str {
        match self {
            Self::Problem(problem) => &problem.title,
            Self::Suggestion(suggestion) => &suggestion.title,
        }
    }

    pub fn location(&self) -> &str {
        match self {
            Self::Problem(problem) => &problem.location,
            Self::Suggestion(suggestion) => &suggestion.location,
        }
    }

    /// Whether it says what someone does, what goes wrong and how it affects them. A finding
    /// that leaves one of them blank cannot show a user impact, so nobody acts on it.
    pub fn explained(&self) -> bool {
        match self {
            Self::Problem(problem) => problem.explained(),
            Self::Suggestion(s) => {
                said(&[s.trigger.as_deref(), s.failure.as_deref(), Some(&s.impact)])
            }
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Problem(problem) => problem.describe(),
            Self::Suggestion(s) => format!(
                "- Where: {}\n{}",
                s.location,
                effect(s.trigger.as_deref(), s.failure.as_deref(), &s.impact)
            ),
        }
    }
}

/// Every field that was asked for has words in it.
fn said(fields: &[Option<&str>]) -> bool {
    fields.iter().flatten().all(|text| !text.trim().is_empty())
}

/// What someone does, what goes wrong and how it affects them, leaving out what an older
/// version did not ask for.
fn effect(trigger: Option<&str>, failure: Option<&str>, impact: &str) -> String {
    let lines = [
        trigger.map(|t| format!("- What someone does: {t}")),
        failure.map(|f| format!("- What goes wrong: {f}")),
        Some(format!("- How it affects them: {impact}")),
    ];
    lines.into_iter().flatten().collect::<Vec<_>>().join("\n")
}

impl Problem {
    pub fn explained(&self) -> bool {
        said(&[
            Some(&self.trigger),
            self.failure.as_deref(),
            Some(&self.impact),
        ])
    }

    fn describe(&self) -> String {
        format!(
            "- Where: {}\n{}\n- Evidence: {}\n- Must be true afterwards: {}",
            self.location,
            effect(Some(&self.trigger), self.failure.as_deref(), &self.impact),
            self.evidence,
            self.required
        )
    }
}

/// The findings as the Lead gets them.
pub fn numbered(findings: &[Finding]) -> String {
    let lines: Vec<String> = findings
        .iter()
        .enumerate()
        .map(|(index, finding)| {
            let (kind, from) = match finding {
                Finding::Problem(problem) if problem.in_scope => {
                    ("reported as a blocker", &problem.from)
                }
                Finding::Problem(problem) => {
                    ("reported as a blocker outside the task", &problem.from)
                }
                Finding::Suggestion(suggestion) => ("suggested for later", &suggestion.from),
            };
            let by = match from.as_str() {
                "" | "review" => String::new(),
                from => format!(" by the {from}"),
            };
            let (number, title) = (index + 1, finding.title());
            format!(
                "#### {number}. {title} ({kind}{by})\n{}",
                finding.describe()
            )
        })
        .collect();
    crate::text::or_none(lines.join("\n\n"))
}

impl Decision {
    /// Every finding with its label and the reason. One the Lead passed over keeps the weight
    /// that the reviewer gave it.
    pub fn labelled<'a>(&'a self, findings: &'a [Finding]) -> Vec<(&'a Finding, Label, &'a str)> {
        findings
            .iter()
            .enumerate()
            .map(|(index, finding)| {
                let verdict = self.findings.iter().find(|v| v.number == index + 1);
                match (verdict, finding) {
                    (Some(verdict), _) => (finding, verdict.label, verdict.reason.as_str()),
                    (None, Finding::Problem(_)) => (finding, Label::Blocker, ""),
                    (None, Finding::Suggestion(_)) => (finding, Label::FollowUp, ""),
                }
            })
            .collect()
    }

    /// What the developer has to repair, in full. Empty if nothing blocks.
    pub fn blocking(&self, findings: &[Finding]) -> String {
        let named = self
            .labelled(findings)
            .into_iter()
            .filter(|(_, label, _)| *label == Label::Blocker)
            .map(|(finding, _, reason)| {
                let why = if reason.is_empty() {
                    String::new()
                } else {
                    format!("\n- Why it blocks: {reason}")
                };
                format!("### {}\n{}{why}", finding.title(), finding.describe())
            });
        let missing = self
            .explained_missing()
            .map(|problem| format!("### {}\n{}", problem.title, problem.describe()));
        named.chain(missing).collect::<Vec<_>>().join("\n\n")
    }

    /// What the Lead found missing, when it says what someone does, what goes wrong and how it
    /// affects them.
    pub fn explained_missing(&self) -> impl Iterator<Item = &Problem> {
        self.missing.iter().filter(|problem| problem.explained())
    }
}

impl Crew {
    /// What the reviewers reported in one round of a task, problems first, and apart from them
    /// those that do not explain how they affect anyone. With `shown`, only those reviews, as the
    /// Lead was shown them; without, every review of the round, as decisions of version 0.21.1
    /// were.
    pub fn findings(
        &self,
        task: &Task,
        round: i64,
        shown: Option<&[i64]>,
    ) -> Result<(Vec<Finding>, Vec<Finding>)> {
        let mut steps = self.db.query_steps(
            "WHERE task=?1 AND run=?2 AND round=?3 AND kind='reviewer' AND state='passed'
             ORDER BY prompt, id",
            [task.id, task.run, round],
        )?;
        if let Some(shown) = shown {
            steps.retain(|step| shown.contains(&step.id));
        }
        let (mut problems, mut suggestions) = (Vec::new(), Vec::new());
        for step in steps {
            let review: Review = serde_json::from_str(&step.result.unwrap_or_default())?;
            let from = name(&step.prompt.unwrap_or_default());
            for mut problem in review.blockers {
                problem.from = from.clone();
                problems.push(Finding::Problem(problem));
            }
            for mut suggestion in review.follow_ups {
                suggestion.from = from.clone();
                suggestions.push(Finding::Suggestion(suggestion));
            }
        }
        problems.extend(suggestions);
        Ok(problems.into_iter().partition(Finding::explained))
    }

    /// The problems the developer was last sent back with, unless they are settled. Numbers
    /// mean what the Lead was shown.
    pub fn open_problems(&self, task: &Task) -> Result<String> {
        let decision = self
            .db
            .last_result(task, "kind='lead' AND result ->> '$.missing' IS NOT NULL")?;
        let Some(step) = decision.filter(|step| step.state == "failed") else {
            return Ok(String::new());
        };
        let decision: Decision = serde_json::from_str(&step.result.unwrap_or_default())?;
        let shown: Option<Vec<i64>> = step.shown.and_then(|list| serde_json::from_str(&list).ok());
        Ok(decision.blocking(&self.findings(task, step.round, shown.as_deref())?.0))
    }

    /// Keeps the Lead's word on every finding of this round, also when it decides once more.
    pub fn keep_findings(&self, task: &Task, decision: &Decision, all: &[Finding]) -> Result<()> {
        self.db.conn.execute(
            "DELETE FROM findings WHERE task=?1 AND run=?2 AND round=?3",
            [task.id, task.run, task.round],
        )?;
        let keep = |title: &str, label: Label, reason: &str, location: &str, details: String| {
            self.db.conn.execute(
                "INSERT INTO findings (task, run, round, title, label, reason, details)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                (
                    task.id,
                    task.run,
                    task.round,
                    title,
                    label.name(),
                    format!("{reason} ({location})").trim(),
                    details,
                ),
            )
        };
        for (finding, label, reason) in decision.labelled(all) {
            let details = finding.describe();
            keep(finding.title(), label, reason, finding.location(), details)?;
        }
        for problem in decision.explained_missing() {
            let reason = &problem.impact;
            let details = problem.describe();
            keep(
                &problem.title,
                Label::Blocker,
                reason,
                &problem.location,
                details,
            )?;
        }
        Ok(())
    }

    /// The findings of this attempt with one of these labels, each with what the reviewer said
    /// about it.
    pub fn labelled(&self, task: &Task, labels: &[Label]) -> Result<String> {
        let mut statement = self.db.conn.prepare(
            "SELECT title, label, reason, details FROM findings WHERE task=?1 AND run=?2
             ORDER BY id",
        )?;
        let rows = statement
            .query_map([task.id, task.run], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let lines: Vec<String> = rows
            .iter()
            .filter(|(_, label, ..)| labels.iter().any(|wanted| wanted.name() == label))
            .map(|(title, label, reason, details)| {
                let indented = details.lines().map(|line| format!("\n  {line}"));
                format!(
                    "- {title} ({label}): {reason}{}",
                    indented.collect::<String>()
                )
            })
            .collect();
        Ok(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_lead_calls_a_blocker_reaches_the_developer() {
        let review: Review = serde_json::from_str(
            r#"{"blockers":[
                {"title":"Crash","location":"a","in_scope":true,"trigger":"Start it","impact":"Everyone","evidence":"e","required":"It starts"},
                {"title":"Race","location":"b","in_scope":true,"trigger":"t","impact":"Nobody","evidence":"e","required":"r"},
                {"title":"Passed over","location":"c","in_scope":true,"trigger":"t","impact":"i","evidence":"e","required":"r"}],
               "follow_ups":[{"title":"Later","location":"d","impact":"Nicer"}]}"#,
        )
        .unwrap();
        let problems = review.blockers.into_iter().map(Finding::Problem);
        let later = review.follow_ups.into_iter().map(Finding::Suggestion);
        let findings: Vec<Finding> = problems.chain(later).collect();
        let decision: Decision = serde_json::from_str(
            r#"{"sentence":"s","missing":[],"findings":[
                {"number":1,"label":"blocker","reason":"Every user sees it."},
                {"number":2,"label":"dismissed","reason":"Needs perfect timing."}]}"#,
        )
        .unwrap();
        let text = decision.blocking(&findings);
        assert!(text.contains(
            "### Crash\n- Where: a\n- What someone does: Start it\n- How it affects them: Everyone"
        ));
        assert!(text.contains("- Why it blocks: Every user sees it."));
        assert!(!text.contains("Race") && !text.contains("Later"), "{text}");
        assert!(text.contains("### Passed over"), "{text}");
        assert!(numbered(&findings).contains("#### 4. Later (suggested for later)"));
    }
}
