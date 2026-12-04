//! Evidence-backed lifecycle states for a run Everett starts or nudges.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Queued,
    Delivered,
    Accepted,
    Running,
    AwaitingApproval,
    Completed,
    Failed,
    Cancelled,
    Replied,
}

impl RunState {
    pub const ALL: &[RunState] = &[
        Self::Queued,
        Self::Delivered,
        Self::Accepted,
        Self::Running,
        Self::AwaitingApproval,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
        Self::Replied,
    ];

    pub fn advance(self, event: Event) -> Result<Self, TransitionError> {
        use Event as E;
        use RunState as S;
        let next = match (self, event) {
            (S::Queued, E::DispatchConfirmed) => S::Delivered,
            (S::Delivered, E::Accepted) => S::Accepted,
            (S::Accepted, E::Started) => S::Running,
            (S::Running, E::ApprovalRequested) => S::AwaitingApproval,
            (S::AwaitingApproval, E::Resumed) => S::Running,
            (S::Running, E::Completed) => S::Completed,
            (S::Queued | S::Delivered | S::Accepted | S::Running | S::AwaitingApproval, E::Failed) => S::Failed,
            (S::Queued | S::Delivered | S::Accepted | S::Running | S::AwaitingApproval, E::Cancelled) => S::Cancelled,
            (S::Completed, E::Replied) => S::Replied,
            _ => return Err(TransitionError { from: self, event }),
        };
        Ok(next)
    }

    /// Furthest state evidenced by Everett's legacy confirmation booleans.
    /// Later confirmations imply the causal earlier transitions: a picked-up
    /// run was accepted and started, and a reply is evidence of completion.
    pub fn from_confirmations(
        dispatch_confirmed: bool,
        pickup_confirmed: bool,
        completion_confirmed: bool,
        reply_confirmed: bool,
    ) -> Self {
        let mut events = Vec::new();
        if dispatch_confirmed || pickup_confirmed || completion_confirmed || reply_confirmed {
            events.push(Event::DispatchConfirmed);
        }
        if pickup_confirmed || completion_confirmed || reply_confirmed {
            events.extend([Event::Accepted, Event::Started]);
        }
        if completion_confirmed || reply_confirmed {
            events.push(Event::Completed);
        }
        if reply_confirmed {
            events.push(Event::Replied);
        }
        drive(&events)
    }

    /// A local headless run is synchronous: success means the process ran to
    /// completion. Nonempty captured output is the reply evidence.
    pub fn synchronous(reply_observed: bool) -> Self {
        let mut events = vec![
            Event::DispatchConfirmed,
            Event::Accepted,
            Event::Started,
            Event::Completed,
        ];
        if reply_observed {
            events.push(Event::Replied);
        }
        drive(&events)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Accepted => "accepted",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Replied => "replied",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    DispatchConfirmed,
    Accepted,
    Started,
    ApprovalRequested,
    Resumed,
    Completed,
    Failed,
    Cancelled,
    Replied,
}

impl Event {
    pub const ALL: &[Event] = &[
        Self::DispatchConfirmed,
        Self::Accepted,
        Self::Started,
        Self::ApprovalRequested,
        Self::Resumed,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
        Self::Replied,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DispatchConfirmed => "dispatch_confirmed",
            Self::Accepted => "accepted",
            Self::Started => "started",
            Self::ApprovalRequested => "approval_requested",
            Self::Resumed => "resumed",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Replied => "replied",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionError {
    pub from: RunState,
    pub event: Event,
}

impl std::fmt::Display for TransitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot advance from {} on {}", self.from.as_str(), self.event.as_str())
    }
}

impl std::error::Error for TransitionError {}

fn drive(events: &[Event]) -> RunState {
    events.iter().fold(RunState::Queued, |state, event| {
        state.advance(*event).expect("receipt evidence is emitted in lifecycle order")
    })
}

#[cfg(test)]
mod tests {
    use super::{Event, RunState};

    fn expected(from: RunState, event: Event) -> Option<RunState> {
        use RunState as S;
        use Event as E;
        match (from, event) {
            (S::Queued, E::DispatchConfirmed) => Some(S::Delivered),
            (S::Delivered, E::Accepted) => Some(S::Accepted),
            (S::Accepted, E::Started) => Some(S::Running),
            (S::Running, E::ApprovalRequested) => Some(S::AwaitingApproval),
            (S::AwaitingApproval, E::Resumed) => Some(S::Running),
            (S::Running, E::Completed) => Some(S::Completed),
            (S::Queued | S::Delivered | S::Accepted | S::Running | S::AwaitingApproval, E::Failed) => Some(S::Failed),
            (S::Queued | S::Delivered | S::Accepted | S::Running | S::AwaitingApproval, E::Cancelled) => Some(S::Cancelled),
            (S::Completed, E::Replied) => Some(S::Replied),
            _ => None,
        }
    }

    #[test]
    fn every_state_event_pair_matches_the_transition_table() {
        for state in RunState::ALL {
            for event in Event::ALL {
                assert_eq!(state.advance(*event).ok(), expected(*state, *event), "{state:?} + {event:?}");
            }
        }
    }

    #[test]
    fn confirmations_cap_legacy_receipts_at_the_evidenced_state() {
        use RunState as S;
        assert_eq!(RunState::from_confirmations(false, false, false, false), S::Queued);
        assert_eq!(RunState::from_confirmations(true, false, false, false), S::Delivered);
        assert_eq!(RunState::from_confirmations(true, true, false, false), S::Running);
        assert_eq!(RunState::from_confirmations(true, true, true, false), S::Completed);
        assert_eq!(RunState::from_confirmations(true, true, true, true), S::Replied);
    }

    #[test]
    fn dispatch_confirmation_alone_never_completes() {
        let delivered = RunState::Queued.advance(Event::DispatchConfirmed).unwrap();
        assert_eq!(delivered, RunState::Delivered);
        assert!(delivered.advance(Event::Completed).is_err());
    }
}
