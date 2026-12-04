mod common;

use common::{fixture, mcp_exchange};
use serde_json::Value;
use std::path::PathBuf;

fn snapshot_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("plugins/everett-hermes/everett_tools.json")
}

fn declared_tools() -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("plugins/everett-hermes/plugin.yaml");
    let text = std::fs::read_to_string(path).unwrap();
    let mut in_tools = false;
    let mut names = Vec::new();
    for line in text.lines() {
        if line == "provides_tools:" {
            in_tools = true;
            continue;
        }
        if in_tools {
            if let Some(rest) = line.strip_prefix("  - ") {
                names.push(rest.trim().to_string());
            } else if !line.starts_with(' ') && !line.trim().is_empty() {
                break;
            }
        }
    }
    names
}

#[test]
fn hermes_tool_snapshot_matches_live_mcp_tools_list() {
    let fx = fixture();
    let response = mcp_exchange(
        &fx,
        &["--harness", "hermes"],
        &[],
        &[("tools/list".to_string(), serde_json::json!({}))],
    )
    .remove(0);
    let declared: std::collections::BTreeSet<String> = declared_tools().into_iter().collect();
    let live: Vec<Value> = response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| declared.contains(tool["name"].as_str().unwrap_or("")))
        .cloned()
        .collect();
    let generated = serde_json::to_string_pretty(&live).unwrap() + "\n";
    let path = snapshot_path();
    if std::env::var_os("EVERETT_UPDATE_SNAPSHOTS").is_some() {
        std::fs::write(&path, generated).unwrap();
        return;
    }
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    if existing != generated {
        panic!(
            "plugins/everett-hermes/everett_tools.json is stale. Regenerate it with: cd everett-rs && EVERETT_UPDATE_SNAPSHOTS=1 cargo test --test hermes_tool_snapshot"
        );
    }
}
