mod common;

use common::fixture;

#[test]
fn doctor_does_not_let_a_route_read_as_sent_or_done() {
    let fx = fixture();
    let out = fx.run_stdin(&["doctor"], "", &[]);
    let text = fx.stdout(&out);
    assert!(
        text.contains("[--  ] messages: a route that did not send is not sent; done requires a reply"),
        "{text}"
    );
}
