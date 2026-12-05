use everett::run_state::{Event, Evidence, RunState};
use serde_json::json;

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
fn dispatch_confirmation_alone_never_completes() {
    let delivered = RunState::Queued.advance(Event::DispatchConfirmed).unwrap();
    assert_eq!(delivered, RunState::Delivered);
    assert!(delivered.advance(Event::Completed).is_err());
}

#[test]
fn executor_receipt_evidence_never_exceeds_what_was_observed() {
    assert_eq!(RunState::fold_evidence(&[]), None);
    assert_eq!(RunState::fold_evidence(&[Evidence::Queued { message_id: "m".into() }]), Some(RunState::Queued));
    assert_eq!(RunState::fold_evidence(&[Evidence::Dispatched { run_id: "r".into() }]), Some(RunState::Delivered));
    assert_eq!(RunState::fold_evidence(&[Evidence::Queued { message_id: "m".into() }, Evidence::InboxPickup]), Some(RunState::Delivered));
    assert_eq!(RunState::fold_evidence(&[Evidence::ProcessExited { code: 0, reply_observed: false }]), Some(RunState::Completed));
    assert_eq!(RunState::fold_evidence(&[Evidence::ProcessExited { code: 0, reply_observed: true }]), Some(RunState::Replied));
    assert_eq!(RunState::fold_evidence(&[Evidence::ProcessExited { code: 1, reply_observed: true }]), Some(RunState::Failed));
    assert_eq!(RunState::fold_evidence(&[Evidence::Dispatched { run_id: "r".into() }, Evidence::run_status("r", "waiting", false).unwrap()]), Some(RunState::Accepted));
    assert_eq!(RunState::fold_evidence(&[Evidence::Dispatched { run_id: "r".into() }, Evidence::run_status("r", "awaiting_approval", false).unwrap()]), Some(RunState::AwaitingApproval));
}

#[test]
fn t3_receipt_fields_create_only_run_specific_evidence() {
    for receipt in [json!({"threadId":"t","projectId":"p","runId":null}), json!({"threadId":"t","projectId":"p"}),
        json!({"threadId":"t","projectId":"p","runId":""})] {
        assert!(everett::control::t3_evidence(&receipt, true).is_empty(), "{receipt}");
    }
    for waited in [false, true] {
        for status in [None, Some("bogus"), Some("waiting"), Some("running"), Some("completed")] {
            let mut receipt = json!({"threadId":"t","runId":"r","reply":null});
            if let Some(status) = status { receipt["status"] = json!(status); }
            let evidence = everett::control::t3_evidence(&receipt, waited);
            assert!(evidence.iter().any(|item| matches!(item, Evidence::Dispatched { .. })), "{receipt}");
            assert_eq!(evidence.iter().any(|item| matches!(item, Evidence::RunStatus { .. })), waited && matches!(status, Some("waiting" | "running" | "completed")), "{receipt}");
            assert_ne!(RunState::fold_evidence(&evidence), Some(RunState::AwaitingApproval), "{receipt}");
        }
    }
    let null_status = json!({"threadId":"t","messageId":null,"runId":"r","status":null,"reply":null});
    let null_evidence = everett::control::t3_evidence(&null_status, true);
    assert!(!null_evidence.iter().any(|item| matches!(item, Evidence::RunStatus { .. })), "{null_status}");
    assert_eq!(RunState::fold_evidence(&null_evidence), Some(RunState::Delivered));
    let running = json!({"threadId":"t","runId":"r","status":"running","reply":null});
    assert_eq!(RunState::fold_evidence(&everett::control::t3_evidence(&running, false)), Some(RunState::Delivered));
    assert_eq!(RunState::fold_evidence(&everett::control::t3_evidence(&running, true)), Some(RunState::Running));
}
