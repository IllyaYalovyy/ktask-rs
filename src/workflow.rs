//! A workflow is a list of steps read from YAML: what each step does and where its result leads.
use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub name: String,
    pub repair_limit: i64,
    /// The step that follows when every repair is used, or `stop`.
    pub exhausted: String,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: String,
    pub agent: Option<Agent>,
    pub prompt: Option<String>,
    pub output: Option<Output>,
    pub check: Option<Check>,
    pub git: Option<Git>,
    pub pass: Option<String>,
    pub fail: Option<String>,
    /// For `git: deliver`, when the base branch moved meanwhile.
    pub moved: Option<String>,
    #[serde(default)]
    pub repair: bool,
    /// The complexities this step is for. Other tasks go on as if it had passed.
    #[serde(default)]
    pub only: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Lead,
    Developer,
    Reviewer,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Output {
    Work,
    Review,
    Design,
    Decision,
    Final,
    /// What the Lead tells the owner and keeps in mind once a task is delivered.
    Report,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    Focused,
    Full,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Git {
    Integrate,
    Deliver,
}

pub enum Action<'a> {
    Agent(Agent, &'a str, Output),
    Check(Check),
    Git(Git),
}

/// Where a result leads besides another step.
pub const DONE: &str = "done";
pub const STOP: &str = "stop";

impl Step {
    pub fn applies(&self, complexity: &str) -> bool {
        self.only.is_empty() || self.only.iter().any(|c| c == complexity)
    }

    pub fn judges(&self) -> bool {
        match self.output {
            Some(Output::Decision) => true,
            Some(Output::Review) => self.fail.is_some(),
            _ => false,
        }
    }

    pub fn action(&self) -> Result<Action<'_>> {
        match (self.agent, &self.prompt, self.output, self.check, self.git) {
            (Some(agent), Some(prompt), Some(output), None, None) => {
                let role = match output {
                    Output::Work => Agent::Developer,
                    Output::Review => Agent::Reviewer,
                    Output::Design | Output::Decision | Output::Final | Output::Report => {
                        Agent::Lead
                    }
                };
                if role != agent {
                    bail!("Step {}: this output cannot come from this agent.", self.id);
                }
                Ok(Action::Agent(agent, prompt, output))
            }
            (None, None, None, Some(check), None) => Ok(Action::Check(check)),
            (None, None, None, None, Some(git)) => Ok(Action::Git(git)),
            _ => bail!(
                "Step {}: give either agent with prompt and output, or check, or git.",
                self.id
            ),
        }
    }
}

impl Workflow {
    pub fn parse(text: &str) -> Result<Self> {
        let workflow: Self = serde_yaml_ng::from_str(text)?;
        let known = |target: &str| {
            matches!(target, DONE | STOP) || workflow.steps.iter().any(|s| s.id == target)
        };
        for (index, step) in workflow.steps.iter().enumerate() {
            step.action()?;
            if let Some(wrong) = step
                .only
                .iter()
                .find(|c| !matches!(c.as_str(), "S" | "M" | "L" | "XL"))
            {
                bail!("Step {}: only: takes S, M, L and XL, not {wrong}.", step.id);
            }
            if !step.only.is_empty() && !workflow.steps.iter().any(|s| s.id == workflow.after(step))
            {
                bail!(
                    "Step {} ends the task, so it cannot be skipped with only:.",
                    step.id
                );
            }
            if workflow.steps[..index].iter().any(|s| s.id == step.id)
                || step.id == DONE
                || step.id == STOP
            {
                bail!("The step name {} cannot be used here.", step.id);
            }
            for target in [&step.pass, &step.fail, &step.moved].into_iter().flatten() {
                if !known(target) {
                    bail!("Step {} leads to {target}, which does not exist.", step.id);
                }
            }
        }
        if !known(&workflow.exhausted) {
            bail!(
                "exhausted: leads to {}, which does not exist.",
                workflow.exhausted
            );
        }
        workflow.refuse_endless_repairs()?;
        Ok(workflow)
    }

    /// Every loop through a failure must pass a step that uses up a repair. Otherwise a task
    /// could go round for ever.
    fn refuse_endless_repairs(&self) -> Result<()> {
        for start in &self.steps {
            let mut seen: Vec<&str> = Vec::new();
            let mut next: Vec<String> = start.fail.iter().cloned().collect();
            while let Some(id) = next.pop() {
                let Some(step) = self.steps.iter().find(|s| s.id == id) else {
                    continue;
                };
                if step.repair || seen.contains(&step.id.as_str()) {
                    continue;
                }
                if step.id == start.id {
                    bail!(
                        "Step {} can fail for ever: mark a step of its loop with repair: true.",
                        start.id
                    );
                }
                seen.push(&step.id);
                next.push(self.after(step));
                next.extend(step.fail.clone());
            }
        }
        Ok(())
    }

    pub fn step(&self, id: &str) -> Result<&Step> {
        self.steps
            .iter()
            .find(|step| step.id == id)
            .with_context(|| format!("The workflow {} has no step {id}.", self.name))
    }

    /// The step that says whether the work is good enough: the Lead's decision, or a review
    /// whose problems go straight back to the developer.
    pub fn judge(&self) -> Option<&Step> {
        self.steps.iter().find(|s| s.judges())
    }

    /// Where success leads: the named step, or the next one in the list.
    pub fn after(&self, step: &Step) -> String {
        step.pass.clone().unwrap_or_else(|| {
            self.steps
                .iter()
                .skip_while(|s| s.id != step.id)
                .nth(1)
                .map_or(DONE.into(), |s| s.id.clone())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::default_text;

    #[test]
    fn the_built_in_workflows_are_valid() {
        for name in ["end-to-end", "reviewed", "solo"] {
            Workflow::parse(&default_text(&format!("workflows/{name}.yaml")).unwrap()).unwrap();
        }
    }

    #[test]
    fn a_loop_without_a_repair_limit_is_refused() {
        let text = default_text("workflows/solo.yaml")
            .unwrap()
            .replace("    repair: true\n", "");
        let error = Workflow::parse(&text).unwrap_err().to_string();
        assert!(error.contains("for ever"), "{error}");
    }

    #[test]
    fn unknown_targets_and_mixed_steps_are_refused() {
        let text = default_text("workflows/solo.yaml").unwrap();
        assert!(Workflow::parse(&text.replace("moved: integrate", "moved: nowhere")).is_err());
        assert!(
            Workflow::parse(&text.replace("repair: true", "repair: true\n    only: [big]"))
                .is_err()
        );
        assert!(
            Workflow::parse(&text.replace("    check: full", "    check: full\n    git: deliver"))
                .is_err()
        );
    }
}
