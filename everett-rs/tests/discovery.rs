//! Exercise the ranked MCP picker with synthetic native and archived sessions.
mod common;

use common::{fixture, jsonl, mcp_calls, tool_json, Fixture};
use serde_json::json;

const ENV: &[(&str, &str)] = &[("EVERETT_SESSION_ID", "caller"), ("PATH", "")];

fn sessions() -> Fixture {
    let fx = fixture();
    let mut titles = Vec::new();
    for (id, title, request, archived) in [
        ("topic-1", "Review", "Audit Atlas checksum", false),
        ("topic-10", "Atlas", "Audit Atlas manifest", false),
        ("topic-100", "Atlas checksum", "Audit Atlas checksum", true),
    ] {
        titles.push(json!({"id":id, "thread_name":title}));
        let store = if archived {
            "archived_sessions"
        } else {
            "sessions/2026/12/29"
        };
        fx.write(
            &format!(".codex/{store}/rollout-{id}.jsonl"),
            &jsonl(&[
                json!({"type":"session_meta","payload":{"id":id,"cwd":"/work/depot"}}),
                json!({"type":"response_item","payload":{"type":"message","role":"user",
                    "content":[{"type":"input_text","text":request}]}}),
            ]),
        );
    }
    fx.write(".codex/session_index.jsonl", &jsonl(&titles));
    fx
}

#[test]
fn search_prefers_all_distinct_terms_before_limiting_and_returns_an_exact_destination() {
    let fx = sessions();
    let query = "Checksum and Atlas ATLAS";
    let results = mcp_calls(
        &fx,
        &[],
        ENV,
        &[
            ("everett_ls", json!({"query":query,"limit":1})),
            ("everett_search", json!({"query":query})),
            ("everett_ls", json!({"query":"atlas"})),
        ],
    );
    let full = &tool_json(&results[1])["results"];
    assert_eq!(full.as_array().unwrap().len(), 2, "{full}");
    assert_eq!(full[0]["id"], "topic-1", "{full}");
    assert_eq!(full[0]["matched"], json!(["checksum", "atlas"]));
    assert_eq!(full[0]["score"], 4.0);
    assert_eq!(full[1]["score"], 5.0);
    assert_eq!(full[0]["to"], "local:codex/topic-1");
    let limited = &tool_json(&results[0])["results"];
    assert_eq!(limited.as_array().unwrap().len(), 1);
    assert_eq!(limited[0]["id"], "topic-1");
    assert_eq!(tool_json(&results[2])["results"][0]["id"], "topic-10");
}

#[test]
fn short_and_long_queries_count_whole_words_once_per_field() {
    let fx = sessions();
    fx.write(".everett/cards/topic-1.md", "CAFÉ_café retries");
    fx.write(".everett/cards/topic-10.md", "caféteria");
    let results = mcp_calls(
        &fx,
        &[],
        ENV,
        &[
            ("everett_ls", json!({"query":"café"})),
            ("everett_ls", json!({"query":"café missing other terms"})),
        ],
    );
    for result in results {
        let rows = &tool_json(&result)["results"];
        assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
        assert_eq!(rows[0]["id"], "topic-1");
        assert_eq!(rows[0]["matched"], json!(["café"]));
        assert_eq!(rows[0]["score"], 2.0);
    }
}

#[test]
fn retrying_the_top_search_result_reaches_only_that_session_once() {
    let fx = sessions();
    let search = mcp_calls(
        &fx,
        &[],
        ENV,
        &[("everett_ls", json!({"query":"atlas checksum","limit":1}))],
    );
    let top = &tool_json(&search[0])["results"][0];
    let send = (
        "everett_send",
        json!({"mode":"inbox","to":top["to"],"text":"continue","idempotency_key":"audit-42"}),
    );
    let attempts = mcp_calls(&fx, &[], ENV, &[send.clone(), send]);
    let first = tool_json(&attempts[0]);
    let replay = tool_json(&attempts[1]);
    assert!(first["message_id"].is_string(), "{first}");
    assert_eq!(replay["message_id"], first["message_id"]);
    assert_eq!(replay["replayed"], true);

    let inbox = ("everett_inbox", json!({}));
    let reads = mcp_calls(
        &fx,
        &[],
        &[
            ("EVERETT_SESSION_ID", "topic-1"),
            ("EVERETT_HARNESS_NAME", "codex"),
            ("PATH", ""),
        ],
        &[inbox.clone(), inbox],
    );
    let messages = &tool_json(&reads[0])["messages"];
    assert_eq!(messages.as_array().unwrap().len(), 1);
    assert_eq!(messages[0]["id"], first["message_id"]);
    assert_eq!(tool_json(&reads[1])["messages"], json!([]));
    for other in ["topic-10", "topic-100"] {
        assert!(!fx
            .home()
            .join(format!(".everett/inbox/{other}.jsonl"))
            .exists());
    }
}

#[test]
fn archived_choice_cannot_fall_through_to_a_live_id_prefix() {
    let fx = sessions();
    let search = mcp_calls(
        &fx,
        &[],
        ENV,
        &[("everett_ls", json!({"query":"checksum"}))],
    );
    let to = tool_json(&search[0])["results"][0]["to"].clone();
    assert_eq!(to, "local:codex/topic-1");
    std::fs::rename(
        fx.home()
            .join(".codex/sessions/2026/12/29/rollout-topic-1.jsonl"),
        fx.home()
            .join(".codex/archived_sessions/rollout-topic-1.jsonl"),
    )
    .unwrap();
    let sent = mcp_calls(
        &fx,
        &[],
        ENV,
        &[(
            "everett_send",
            json!({"mode":"inbox","to":to,"text":"continue"}),
        )],
    );
    assert_eq!(sent[0]["isError"], true, "{sent:?}");
    assert!(!fx.home().join(".everett/inbox/topic-10.jsonl").exists());
    assert!(
        sent[0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("No session matches"),
        "{sent:?}"
    );
}
