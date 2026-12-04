use everett::run_state::{Event, RunState};

fn expected(from: RunState, event: Event) -> Option<RunState> {
    use Event as E;
    use RunState as S;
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
