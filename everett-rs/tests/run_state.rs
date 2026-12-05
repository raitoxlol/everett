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
        (S::Running, E::Accepted) | (S::Running, E::Started) | (S::Running, E::Resumed) => Some(S::Running),
        (S::AwaitingApproval, E::Accepted) | (S::AwaitingApproval, E::ApprovalRequested) => Some(S::AwaitingApproval),
        (S::AwaitingApproval, E::Started) | (S::AwaitingApproval, E::Resumed) => Some(S::Running),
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
fn approval_and_resume_cycles_repeat_until_completion() {
    let evidence = [
        Evidence::Dispatched { run_id: "r".into() },
        Evidence::run_status("r", "waiting_for_answer", false).unwrap(),
        Evidence::run_status("r", "running", false).unwrap(),
        Evidence::run_status("r", "waiting_for_answer", false).unwrap(),
        Evidence::run_status("r", "running", false).unwrap(),
        Evidence::run_status("r", "completed", false).unwrap(),
    ];
    assert_eq!(RunState::fold_evidence(&evidence), Some(RunState::Completed));
}

#[test]
fn t3_receipt_shapes_create_only_command_specific_evidence() {
    for receipt in [json!({"threadId":"t","projectId":"p","runId":null}), json!({"threadId":"t","projectId":"p"}),
        json!({"threadId":"t","projectId":"p","runId":""}), json!({"threadId":"t","projectId":"p","runId":null,"messageId":"m"})] {
        assert!(everett::control::t3_start_evidence(&receipt, false).is_empty(), "{receipt}");
    }
    let launched = json!({"threadId":"t","projectId":"p","runId":"r","messageId":"unrelated"});
    assert_eq!(RunState::fold_evidence(&everett::control::t3_start_evidence(&launched, false)), Some(RunState::Delivered));

    for waited in [false, true] {
        for status in [None, Some("bogus"), Some("waiting"), Some("running"), Some("completed")] {
            let mut receipt = json!({"threadId":"t","messageId":"m","runId":"r","reply":null});
            if let Some(status) = status { receipt["status"] = json!(status); }
            let evidence = everett::control::t3_send_evidence(&receipt, waited);
            assert!(evidence.iter().any(|item| matches!(item, Evidence::Dispatched { .. })), "{receipt}");
            assert_eq!(evidence.iter().any(|item| matches!(item, Evidence::RunStatus { .. })), waited && matches!(status, Some("waiting" | "running" | "completed")), "{receipt}");
            assert_ne!(RunState::fold_evidence(&evidence), Some(RunState::AwaitingApproval), "{receipt}");
        }
    }
    for delivery in ["queued", "started"] {
        let receipt = json!({"threadId":"t","messageId":"m","runId":"r","status":"running","delivery":delivery});
        assert_eq!(RunState::fold_evidence(&everett::control::t3_send_evidence(&receipt, false)),
            if delivery == "queued" { Some(RunState::Queued) } else { Some(RunState::Delivered) }, "{receipt}");
    }
    let null_status = json!({"threadId":"t","messageId":"m","runId":"r","status":null,"reply":null});
    let null_evidence = everett::control::t3_send_evidence(&null_status, true);
    assert!(!null_evidence.iter().any(|item| matches!(item, Evidence::RunStatus { .. })), "{null_status}");
    assert_eq!(RunState::fold_evidence(&null_evidence), Some(RunState::Delivered));
    let started_waited = json!({"threadId":"t","runId":"r","status":"completed","reply":"done","error":null});
    assert_eq!(RunState::fold_evidence(&everett::control::t3_start_evidence(&started_waited, true)), Some(RunState::Replied));
    assert_eq!(RunState::fold_evidence(&everett::control::t3_start_evidence(&started_waited, false)), Some(RunState::Delivered));
    let waited_queue_field = json!({"threadId":"t","runId":"r","status":"completed","reply":"done","delivery":"queued","error":null});
    assert_eq!(RunState::fold_evidence(&everett::control::t3_send_evidence(&waited_queue_field, true)), Some(RunState::Replied));
    let waited_message_field = json!({"threadId":"t","messageId":"incidental","runId":"r","status":"completed","reply":"done","error":null});
    let waited_message_evidence = everett::control::t3_send_evidence(&waited_message_field, true);
    assert!(!waited_message_evidence.iter().any(|item| matches!(item, Evidence::Queued { .. })), "{waited_message_field}");
    assert_eq!(RunState::fold_evidence(&waited_message_evidence), Some(RunState::Replied));
    let running = json!({"threadId":"t","runId":"r","status":"running","reply":null});
    assert_eq!(RunState::fold_evidence(&everett::control::t3_send_evidence(&running, false)), Some(RunState::Delivered));
    assert_eq!(RunState::fold_evidence(&everett::control::t3_send_evidence(&running, true)), Some(RunState::Running));
}
