//! The task state machine (docs/USECASES.md). The TUI, the CLI and the runner all ask this
//! module what a task allows, so every surface offers and refuses the same actions.
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    NeedsApproval,
    Pending,
    Running,
    Paused,
    Failed,
    Done,
    Cancelled,
    Superseded,
}

/// Everything an owner or agent can do to a task. Edits and queue moves are listed so a
/// surface can say why they are unavailable; execution internals are not actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Approve,
    Reject,
    Run,
    Resume,
    Retry,
    Restart,
    Pause,
    Stop,
    MarkDone,
    SetStopAfter,
    Cancel,
    Supersede,
    CopyToQueue,
    Edit,
    Move,
    /// The planner's alone: no owner surface offers it.
    ReturnToDraft,
}

impl State {
    /// From the stored status (`task_details.status`). A provider-limit wait belongs to
    /// Running: its supervisor resumes by itself. A question for the owner is no state of
    /// its own: it returns the task to draft.
    pub fn of(status: &str) -> Self {
        match status {
            "new" => Self::NeedsApproval,
            "running" | "waiting" => Self::Running,
            "paused" => Self::Paused,
            "failed" => Self::Failed,
            "succeeded" | "succeeded_override" => Self::Done,
            "superseded" => Self::Superseded,
            "cancelled" | "deleted" | "failed_skipped" => Self::Cancelled,
            _ => Self::Pending,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsApproval => "Draft",
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Paused => "Paused",
            Self::Failed => "Failed",
            Self::Done => "Done",
            Self::Cancelled => "Cancelled",
            Self::Superseded => "Superseded",
        }
    }

    pub fn terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Superseded)
    }

    /// What this state offers. Run, Resume and Retry move the task forward;
    /// Stop returns it to Pending; only Pending can be cancelled or superseded.
    pub fn actions(self) -> &'static [Action] {
        use Action::*;
        match self {
            Self::NeedsApproval => &[Approve, Reject, Edit, Move, MarkDone, SetStopAfter],
            Self::Pending => &[Run, Edit, Move, Cancel, Supersede, MarkDone, SetStopAfter],
            Self::Running => &[Pause, Stop, Restart, MarkDone, SetStopAfter],
            Self::Paused => &[Resume, Edit, Stop, Restart, MarkDone, SetStopAfter],
            Self::Failed => &[Retry, Edit, Stop, Restart, MarkDone, SetStopAfter],
            Self::Done | Self::Cancelled | Self::Superseded => &[CopyToQueue],
        }
    }

    pub fn allows(self, action: Action) -> bool {
        self.actions().contains(&action)
    }

    /// What the planner's review may do: approve a draft, and revise or return to draft
    /// work that has not started.
    pub fn planner_allows(self, action: Action) -> bool {
        matches!(
            (self, action),
            (Self::NeedsApproval, Action::Approve | Action::Edit)
                | (Self::Pending, Action::Edit | Action::ReturnToDraft)
        )
    }

    /// The one action that moves this state forward, if any.
    pub fn forward(self) -> Option<Action> {
        match self {
            Self::NeedsApproval => Some(Action::Approve),
            Self::Pending => Some(Action::Run),
            Self::Paused => Some(Action::Resume),
            Self::Failed => Some(Action::Retry),
            _ => None,
        }
    }

    /// Why `action` is refused here, naming what the state does offer.
    pub fn refusal(self, action: Action) -> String {
        let offered = self
            .actions()
            .iter()
            .map(|a| a.label())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{} is not available for a {} task; it offers {offered}",
            action.label(),
            self.label().to_lowercase()
        )
    }
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Approve => "Approve",
            Self::Reject => "Reject",
            Self::Run => "Run",
            Self::Resume => "Resume",
            Self::Retry => "Retry",
            Self::Restart => "Restart",
            Self::Pause => "Pause",
            Self::Stop => "Stop",
            Self::MarkDone => "Mark done",
            Self::SetStopAfter => "Set or clear stop after completion",
            Self::Cancel => "Cancel",
            Self::Supersede => "Supersede",
            Self::CopyToQueue => "Copy to queue",
            Self::Edit => "Edit",
            Self::Move => "Move",
            Self::ReturnToDraft => "Return to draft",
        }
    }
}

impl super::Task {
    pub fn state(&self) -> State {
        State::of(&self.status)
    }

    /// Refuse `action` unless the task's state offers it.
    pub fn require(&self, action: Action) -> super::Result<()> {
        let state = self.state();
        super::require(state.allows(action), &state.refusal(action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_live_state_returns_to_pending_and_only_pending_cancels() {
        for state in [State::Running, State::Paused, State::Failed] {
            assert!(state.allows(Action::Stop), "{state:?}");
            assert!(!state.allows(Action::Cancel), "{state:?}");
        }
        assert!(State::Pending.allows(Action::Cancel));
        assert!(State::Pending.allows(Action::Supersede));
        for state in [State::Done, State::Cancelled, State::Superseded] {
            assert_eq!(state.actions(), [Action::CopyToQueue]);
        }
        for state in [
            State::NeedsApproval,
            State::Pending,
            State::Running,
            State::Paused,
            State::Failed,
        ] {
            assert!(state.allows(Action::MarkDone), "{state:?}");
        }
    }

    #[test]
    fn the_planner_approves_drafts_and_returns_only_work_that_has_not_started() {
        for state in [
            State::NeedsApproval,
            State::Pending,
            State::Running,
            State::Paused,
            State::Failed,
            State::Done,
            State::Cancelled,
            State::Superseded,
        ] {
            assert_eq!(
                state.planner_allows(Action::Approve),
                state == State::NeedsApproval,
                "{state:?}"
            );
            assert_eq!(
                state.planner_allows(Action::ReturnToDraft),
                state == State::Pending,
                "{state:?}"
            );
            assert!(!state.allows(Action::ReturnToDraft), "{state:?}");
        }
    }

    #[test]
    fn provider_waits_belong_to_running() {
        assert_eq!(State::of("waiting"), State::Running);
        assert_eq!(State::of("ready"), State::Pending);
        assert_eq!(State::of("succeeded_override"), State::Done);
        assert_eq!(
            State::Running.refusal(Action::Cancel),
            "Cancel is not available for a running task; it offers Pause, Stop, Restart, Mark done, Set or clear stop after completion"
        );
    }
}
