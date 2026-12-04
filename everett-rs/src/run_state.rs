//! Evidence-backed lifecycle states for a run Everett starts or nudges.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Queued, Delivered, Accepted, Running, AwaitingApproval, Completed, Failed, Cancelled, Replied,
}

impl RunState {
    pub const ALL: &[RunState] = &[
        Self::Queued, Self::Delivered, Self::Accepted, Self::Running, Self::AwaitingApproval,
        Self::Completed, Self::Failed, Self::Cancelled, Self::Replied,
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

    /// Furthest state explicitly evidenced by a verified T3 run status.
    pub fn t3_status(status: &str, reply_observed: bool) -> Option<Self> {
        use Event as E;
        let mut events = vec![E::DispatchConfirmed, E::Accepted];
        match status {
            "preparing" | "queued" | "starting" => {}
            "running" => events.push(E::Started),
            "waiting" => events.extend([E::Started, E::ApprovalRequested]),
            "completed" => {
                events.extend([E::Started, E::Completed]);
                if reply_observed {
                    events.push(E::Replied);
                }
            }
            "failed" | "rolled_back" => events.push(E::Failed),
            "cancelled" | "interrupted" => events.push(E::Cancelled),
            _ => return None,
        }
        Some(drive(&events))
    }

    /// A local headless run is synchronous: success means the process ran to
    /// completion. Nonempty captured output is the reply evidence.
    pub fn synchronous(reply_observed: bool) -> Self {
        let mut events = vec![Event::DispatchConfirmed, Event::Accepted, Event::Started, Event::Completed];
        if reply_observed {
            events.push(Event::Replied);
        }
        drive(&events)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued", Self::Delivered => "delivered", Self::Accepted => "accepted",
            Self::Running => "running", Self::AwaitingApproval => "awaiting_approval",
            Self::Completed => "completed", Self::Failed => "failed", Self::Cancelled => "cancelled",
            Self::Replied => "replied",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    DispatchConfirmed, Accepted, Started, ApprovalRequested, Resumed, Completed, Failed, Cancelled, Replied,
}

impl Event {
    pub const ALL: &[Event] = &[
        Self::DispatchConfirmed, Self::Accepted, Self::Started, Self::ApprovalRequested,
        Self::Resumed, Self::Completed, Self::Failed, Self::Cancelled, Self::Replied,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DispatchConfirmed => "dispatch_confirmed", Self::Accepted => "accepted",
            Self::Started => "started", Self::ApprovalRequested => "approval_requested",
            Self::Resumed => "resumed", Self::Completed => "completed", Self::Failed => "failed",
            Self::Cancelled => "cancelled", Self::Replied => "replied",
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
