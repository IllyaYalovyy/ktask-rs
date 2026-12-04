//! Execution facts alongside the lifecycle phase, which continues to govern actions.
use super::{Kind, Task, lifecycle::State, session::ExecutionSession};
use crate::runner::provider::Provider;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wait {
    resume_at: Option<i64>,
    provider: Option<Provider>,
    rate_limit: bool,
}

impl Wait {
    pub fn read(
        reason: Option<&str>,
        resume_at: Option<i64>,
        provider: Option<&str>,
    ) -> Option<Self> {
        let rate_limit = match reason {
            Some("rate_limit") => true,
            Some("provider_unavailable") => false,
            _ => return None,
        };
        Some(Self {
            resume_at,
            provider: provider.and_then(|name| Provider::parse(name).ok()),
            rate_limit,
        })
    }

    pub fn resume_at(self) -> Option<i64> {
        self.resume_at
    }

    pub fn label(self) -> &'static str {
        if self.rate_limit {
            "Waiting for provider reset"
        } else {
            "Waiting for provider"
        }
    }

    pub fn detail(self) -> String {
        let time = self.resume_at().map_or_else(
            || "Retry time unknown".into(),
            |at| format!("Until {}", crate::clock::format_local(at, super::now_ms())),
        );
        let provider = self.provider.map_or("Provider", Provider::label);
        let reason = if self.rate_limit {
            "limit"
        } else {
            "unavailable"
        };
        format!("{provider} {reason} · {time} · continues automatically")
    }
}

/// The persisted facts needed for display, without loading output or attempt history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TaskFacts {
    pub phase: State,
    pub kind: Kind,
    pub wait: Option<Wait>,
    pub question_open: bool,
    pub capacity: bool,
    pub orphaned: bool,
}

impl TaskFacts {
    pub fn of(task: &Task) -> Self {
        let attempt = task.attempts.last();
        Self {
            phase: task.state(),
            kind: task.definition().definition.kind,
            wait: attempt.filter(|a| a.state == "waiting").and_then(|a| {
                let provider = a
                    .steps
                    .iter()
                    .rev()
                    .find_map(|step| step.provider.as_deref());
                Wait::read(a.wait_reason.as_deref(), a.resume_at_ms, provider)
            }),
            question_open: attempt.is_some_and(|a| a.question.is_some()),
            capacity: attempt.is_some_and(|a| a.resource_pause.is_some()),
            orphaned: attempt.and_then(|a| a.report.as_deref()) == Some(super::session::ORPHANED),
        }
    }

    pub fn situation(self, runtime: Runtime, readiness: &Readiness) -> Situation {
        let Runtime {
            supervisor,
            observer,
            session_paused,
            observer_enabled,
            launch_capacity,
        } = runtime;
        match self.phase {
            State::NeedsApproval => Situation::Approval,
            State::NeedsInput if self.question_open => Situation::Answer,
            State::NeedsInput if supervisor => Situation::Starting,
            State::NeedsInput => Situation::Answered,
            State::NeedsDependency => Situation::Dependency,
            State::Paused if self.capacity => Situation::Capacity,
            State::Paused if self.orphaned => Situation::SupervisorMissing,
            State::Paused => Situation::Paused,
            State::Failed if supervisor => Situation::Starting,
            State::Failed => Situation::Failed,
            State::Running if session_paused => Situation::Paused,
            State::Running => match self.wait {
                Some(wait)
                    if supervisor || observer && observer_enabled && wait.resume_at().is_some() =>
                {
                    Situation::Provider(wait)
                }
                _ if supervisor => Situation::Executing,
                _ => Situation::SupervisorMissing,
            },
            State::Pending if self.kind == Kind::Human => Situation::Human,
            State::Pending if launch_capacity => Situation::Capacity,
            State::Pending if session_paused => Situation::Paused,
            State::Pending if supervisor => Situation::Starting,
            State::Pending => match readiness {
                Readiness::Unknown => Situation::Queued,
                Readiness::Ready => Situation::Ready,
                Readiness::Blocked(reason) => Situation::Setup(reason.clone()),
            },
            terminal => Situation::Finished(terminal),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Runtime {
    pub supervisor: bool,
    pub observer: bool,
    pub session_paused: bool,
    pub observer_enabled: bool,
    pub launch_capacity: bool,
}

impl Runtime {
    pub fn new(
        supervisor: bool,
        observer: bool,
        session: Option<&ExecutionSession>,
        launch_capacity: bool,
    ) -> Self {
        Self {
            supervisor,
            observer,
            session_paused: session.is_some_and(|s| s.state == "paused"),
            observer_enabled: session.is_some_and(|s| s.observer_enabled),
            launch_capacity,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Readiness {
    #[default]
    Unknown,
    Ready,
    Blocked(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Situation {
    Queued,
    Ready,
    Setup(String),
    Starting,
    Executing,
    Provider(Wait),
    Paused,
    SupervisorMissing,
    Answer,
    Answered,
    Approval,
    Dependency,
    Capacity,
    Failed,
    Human,
    Finished(State),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Activity {
    Idle,
    Starting,
    Executing,
    Waiting,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Next {
    Automatic,
    Owner,
    None,
}

impl Situation {
    pub fn activity(&self) -> Activity {
        match self {
            Self::Starting => Activity::Starting,
            Self::Executing => Activity::Executing,
            Self::Provider(_)
            | Self::Answer
            | Self::Approval
            | Self::Dependency
            | Self::Capacity
            | Self::Setup(_) => Activity::Waiting,
            Self::Paused | Self::SupervisorMissing | Self::Answered | Self::Failed => {
                Activity::Stopped
            }
            _ => Activity::Idle,
        }
    }

    pub fn next(&self) -> Next {
        match self {
            Self::Starting | Self::Executing | Self::Provider(_) => Next::Automatic,
            Self::Finished(_) | Self::Queued => Next::None,
            _ => Next::Owner,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Queued => "Queued",
            Self::Ready => "Ready",
            Self::Setup(reason) => reason,
            Self::Starting => "Starting",
            Self::Executing => "Running",
            Self::Provider(wait) => wait.label(),
            Self::Paused => "Paused",
            Self::SupervisorMissing => "Supervisor missing",
            Self::Answer => "Needs input",
            Self::Answered => "Answer saved",
            Self::Approval => State::NeedsApproval.label(),
            Self::Dependency => "Needs dependency",
            Self::Capacity => "Capacity limit",
            Self::Failed => "Failed",
            Self::Human => "Your task",
            Self::Finished(phase) => phase.label(),
        }
    }

    pub fn detail(&self) -> Option<String> {
        match self {
            Self::Provider(wait) => Some(wait.detail()),
            _ => None,
        }
    }

    pub fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "label": self.label(),
            "activity": self.activity(),
            "next_actor": self.next(),
            "resume_at_ms": match self {
                Self::Provider(wait) => wait.resume_at(),
                _ => None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_wait_depends_on_who_can_resume_it() {
        let wait = Wait::read(Some("rate_limit"), Some(42), Some("codex")).unwrap();
        let facts = TaskFacts {
            phase: State::Running,
            kind: Kind::Ai,
            wait: Some(wait),
            question_open: false,
            capacity: false,
            orphaned: false,
        };
        let supervisor = Runtime {
            supervisor: true,
            ..Runtime::default()
        };
        let observer = Runtime {
            observer: true,
            observer_enabled: true,
            ..Runtime::default()
        };
        for runtime in [supervisor, observer] {
            let situation = facts.situation(runtime, &Readiness::Unknown);
            assert_eq!(situation, Situation::Provider(wait));
            assert_eq!(situation.activity(), Activity::Waiting);
            assert_eq!(situation.next(), Next::Automatic);
        }
        assert_eq!(
            facts.situation(Runtime::default(), &Readiness::Unknown),
            Situation::SupervisorMissing
        );
        assert_eq!(
            facts.situation(
                Runtime {
                    session_paused: true,
                    ..supervisor
                },
                &Readiness::Unknown
            ),
            Situation::Paused
        );
        assert_eq!(
            TaskFacts {
                phase: State::Paused,
                orphaned: true,
                ..facts
            }
            .situation(Runtime::default(), &Readiness::Unknown),
            Situation::SupervisorMissing
        );
    }

    #[test]
    fn readiness_does_not_override_active_work_or_intervention() {
        let facts = TaskFacts {
            phase: State::Pending,
            kind: Kind::Ai,
            wait: None,
            question_open: false,
            capacity: false,
            orphaned: false,
        };
        let stopped = Runtime::default();
        let live = Runtime {
            supervisor: true,
            ..stopped
        };
        let missing = Readiness::Blocked("Missing project check".into());
        assert_eq!(
            facts.situation(stopped, &Readiness::Unknown),
            Situation::Queued
        );
        assert_eq!(
            facts.situation(stopped, &Readiness::Ready),
            Situation::Ready
        );
        assert_eq!(
            facts.situation(stopped, &missing),
            Situation::Setup("Missing project check".into())
        );
        assert_eq!(facts.situation(live, &missing), Situation::Starting);
        assert_eq!(
            TaskFacts {
                phase: State::Running,
                ..facts
            }
            .situation(live, &missing),
            Situation::Executing
        );
        for (phase, expected) in [
            (State::NeedsInput, Situation::Answer),
            (State::NeedsApproval, Situation::Approval),
            (State::NeedsDependency, Situation::Dependency),
            (State::Paused, Situation::Capacity),
        ] {
            let facts = TaskFacts {
                phase,
                question_open: true,
                capacity: true,
                ..facts
            };
            assert_eq!(facts.situation(live, &Readiness::Ready), expected);
            assert_eq!(expected.next(), Next::Owner);
        }
    }
}
