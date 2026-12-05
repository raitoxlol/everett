//! Evidence-backed lifecycle states for a run Everett starts or nudges.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Queued, Delivered, Accepted, Running, AwaitingApproval, Completed, Failed, Cancelled,
}

/// One direct executor observation; receipts never infer state from incidental payload fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Evidence {
    Queued { message_id: String }, Dispatched { run_id: String },
    RunStatus { run_id: String, status: String },
    ProcessExited { code: i32 }, InboxPickup,
}

impl Evidence {
    pub fn run_status(run_id: &str, status: &str) -> Option<Self> {
        let known = matches!(status, "preparing" | "queued" | "starting" | "running" | "waiting"
            | "awaiting_approval" | "approval_required" | "needs_input" | "waiting_for_answer"
            | "completed" | "failed" | "rolled_back" | "cancelled" | "interrupted");
        known.then(|| Self::RunStatus { run_id: run_id.into(), status: status.into() })
    }

    /// Events this observation adds after the preceding evidence.
    pub(crate) fn events(&self) -> Vec<Event> {
        use Event as E;
        match self {
            Self::Queued { .. } => vec![],
            Self::Dispatched { .. } | Self::InboxPickup => vec![E::DispatchConfirmed],
            Self::RunStatus { status, .. } => match status.as_str() {
                "preparing" | "queued" | "starting" | "waiting" => vec![E::Accepted],
                "running" => vec![E::Accepted, E::Started],
                "awaiting_approval" | "approval_required" | "needs_input" | "waiting_for_answer" =>
                    vec![E::Accepted, E::Started, E::ApprovalRequested],
                "completed" => vec![E::Accepted, E::Started, E::Completed],
                "failed" | "rolled_back" => vec![E::Accepted, E::Failed],
                "cancelled" | "interrupted" => vec![E::Accepted, E::Cancelled],
                _ => vec![],
            },
            Self::ProcessExited { code } => vec![E::DispatchConfirmed, E::Accepted, E::Started,
                if *code == 0 { E::Completed } else { E::Failed }],
        }
    }
}

impl RunState {
    pub const ALL: &[RunState] = &[Self::Queued, Self::Delivered, Self::Accepted, Self::Running,
        Self::AwaitingApproval, Self::Completed, Self::Failed, Self::Cancelled];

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
            _ => return Err(TransitionError { from: self, event }),
        })
    }

    /// Fold direct executor evidence; empty or contradictory evidence is no state.
    /// Ordered status logs are append-only: repeated causal milestones count once,
    /// and a verified active status after terminal evidence is explicit rollback
    /// evidence that starts a new epoch. Missing or unknown observations never
    /// enter the log, so they cannot regress a terminal state.
    pub fn fold_evidence(evidence: &[Evidence]) -> Option<Self> {
        if evidence.is_empty() { return None; }
        fn bit(event: Event) -> u16 {
            match event {
                Event::DispatchConfirmed => 1 << 0,
                Event::Accepted => 1 << 1,
                Event::Started => 1 << 2,
                Event::ApprovalRequested => 1 << 3,
                Event::Resumed => 1 << 4,
                Event::Completed => 1 << 5,
                Event::Failed => 1 << 6,
                Event::Cancelled => 1 << 7,
                Event::Replied => 1 << 8,
            }
        }
        let mut state = Self::Queued;
        let mut seen = 0u16;
        let mut terminal = false;
        let mut consistent = true;
        for item in evidence {
            let active = matches!(item, Evidence::RunStatus { status, .. } if matches!(status.as_str(),
                "preparing" | "queued" | "starting" | "running" | "waiting"
                | "awaiting_approval" | "approval_required" | "needs_input" | "waiting_for_answer"));
            if terminal && active {
                state = if seen & bit(Event::DispatchConfirmed) != 0 { Self::Delivered } else { Self::Queued };
                seen &= bit(Event::DispatchConfirmed);
                consistent = true;
            }
            let mut events = item.events();
            if state == Self::AwaitingApproval
                && matches!(item, Evidence::RunStatus { status, .. } if matches!(status.as_str(), "running" | "completed"))
            {
                events.insert(0, Event::Resumed);
            }
            if consistent {
                for event in events {
                    let bit = bit(event);
                    if seen & bit != 0 { continue; }
                    match state.advance(event) {
                        Ok(next) => {
                            state = next;
                            seen |= bit;
                        }
                        Err(_) => {
                            consistent = false;
                            break;
                        }
                    }
                }
            }
            if consistent {
                terminal = matches!(state, Self::Completed | Self::Failed | Self::Cancelled | Self::Replied);
            }
        }
        consistent.then_some(state)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued", Self::Delivered => "delivered", Self::Accepted => "accepted", Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval", Self::Completed => "completed", Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    DispatchConfirmed, Accepted, Started, ApprovalRequested, Resumed, Completed, Failed, Cancelled,
}

impl Event {
    pub const ALL: &[Event] = &[Self::DispatchConfirmed, Self::Accepted, Self::Started,
        Self::ApprovalRequested, Self::Resumed, Self::Completed, Self::Failed, Self::Cancelled];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DispatchConfirmed => "dispatch_confirmed", Self::Accepted => "accepted", Self::Started => "started",
            Self::ApprovalRequested => "approval_requested", Self::Resumed => "resumed", Self::Completed => "completed",
            Self::Failed => "failed", Self::Cancelled => "cancelled",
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
