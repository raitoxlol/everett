//! Evidence-backed lifecycle states for a run Everett starts or nudges.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Queued, Delivered, Accepted, Running, AwaitingApproval, Completed, Failed, Cancelled, Replied,
}

/// One direct executor observation; receipts never infer state from incidental payload fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Evidence {
    Queued { message_id: String }, Dispatched { run_id: String },
    RunStatus { run_id: String, status: String, reply_observed: bool },
    ProcessExited { code: i32, reply_observed: bool }, InboxPickup,
}

impl Evidence {
    pub fn run_status(run_id: &str, status: &str, reply_observed: bool) -> Option<Self> {
        let known = matches!(status, "preparing" | "queued" | "starting" | "running" | "waiting"
            | "awaiting_approval" | "approval_required" | "needs_input" | "waiting_for_answer"
            | "completed" | "failed" | "rolled_back" | "cancelled" | "interrupted");
        known.then(|| Self::RunStatus { run_id: run_id.into(), status: status.into(), reply_observed })
    }

    /// Events this observation adds after the preceding evidence.
    fn events(&self) -> Vec<Event> {
        use Event as E;
        match self {
            Self::Queued { .. } => vec![],
            Self::Dispatched { .. } | Self::InboxPickup => vec![E::DispatchConfirmed],
            Self::RunStatus { status, reply_observed, .. } => match status.as_str() {
                "preparing" | "queued" | "starting" | "waiting" => vec![E::Accepted],
                "running" => vec![E::Accepted, E::Started],
                "awaiting_approval" | "approval_required" | "needs_input" | "waiting_for_answer" =>
                    vec![E::Accepted, E::Started, E::ApprovalRequested],
                "completed" => {
                    let mut events = vec![E::Accepted, E::Started, E::Completed];
                    if *reply_observed { events.push(E::Replied); }
                    events
                }
                "failed" | "rolled_back" => vec![E::Accepted, E::Failed],
                "cancelled" | "interrupted" => vec![E::Accepted, E::Cancelled],
                _ => vec![],
            },
            Self::ProcessExited { code, reply_observed } => {
                let mut events = vec![E::DispatchConfirmed, E::Accepted, E::Started,
                    if *code == 0 { E::Completed } else { E::Failed }];
                if *code == 0 && *reply_observed { events.push(E::Replied); }
                events
            }
        }
    }
}

impl RunState {
    pub const ALL: &[RunState] = &[Self::Queued, Self::Delivered, Self::Accepted, Self::Running,
        Self::AwaitingApproval, Self::Completed, Self::Failed, Self::Cancelled, Self::Replied];

    pub fn advance(self, event: Event) -> Result<Self, TransitionError> {
        use Event as E;
        use RunState as S;
        Ok(match (self, event) {
            (S::Queued, E::DispatchConfirmed) => S::Delivered,
            (S::Delivered, E::Accepted) => S::Accepted,
            (S::Accepted, E::Started) => S::Running,
            (S::Running, E::ApprovalRequested) => S::AwaitingApproval,
            (S::Running, E::Accepted) | (S::Running, E::Started) | (S::Running, E::Resumed) => S::Running,
            (S::AwaitingApproval, E::Accepted) | (S::AwaitingApproval, E::ApprovalRequested) => S::AwaitingApproval,
            (S::AwaitingApproval, E::Started) | (S::AwaitingApproval, E::Resumed) => S::Running,
            (S::Running, E::Completed) => S::Completed,
            (S::Queued | S::Delivered | S::Accepted | S::Running | S::AwaitingApproval, E::Failed) => S::Failed,
            (S::Queued | S::Delivered | S::Accepted | S::Running | S::AwaitingApproval, E::Cancelled) => S::Cancelled,
            (S::Completed, E::Replied) => S::Replied,
            _ => return Err(TransitionError { from: self, event }),
        })
    }

    /// Fold direct executor evidence; empty or contradictory evidence is no state.
    pub fn fold_evidence(evidence: &[Evidence]) -> Option<Self> {
        if evidence.is_empty() { return None; }
        let mut state = Self::Queued;
        for item in evidence {
            for event in item.events() {
                state = state.advance(event).ok()?;
            }
        }
        Some(state)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued", Self::Delivered => "delivered", Self::Accepted => "accepted", Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval", Self::Completed => "completed", Self::Failed => "failed",
            Self::Cancelled => "cancelled", Self::Replied => "replied",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    DispatchConfirmed, Accepted, Started, ApprovalRequested, Resumed, Completed, Failed, Cancelled, Replied,
}

impl Event {
    pub const ALL: &[Event] = &[Self::DispatchConfirmed, Self::Accepted, Self::Started,
        Self::ApprovalRequested, Self::Resumed, Self::Completed, Self::Failed, Self::Cancelled, Self::Replied];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DispatchConfirmed => "dispatch_confirmed", Self::Accepted => "accepted", Self::Started => "started",
            Self::ApprovalRequested => "approval_requested", Self::Resumed => "resumed", Self::Completed => "completed",
            Self::Failed => "failed", Self::Cancelled => "cancelled", Self::Replied => "replied",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionError { pub from: RunState, pub event: Event }

impl std::fmt::Display for TransitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot advance from {} on {}", self.from.as_str(), self.event.as_str())
    }
}

impl std::error::Error for TransitionError {}
