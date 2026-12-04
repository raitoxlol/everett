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

fn missing_declared_tools(
    declared: &std::collections::BTreeSet<String>,
    live: &[Value],
) -> Vec<String> {
    let live_names: std::collections::BTreeSet<&str> = live
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    declared
        .iter()
        .filter(|name| !live_names.contains(name.as_str()))
        .cloned()
        .collect()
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
    let missing = missing_declared_tools(&declared, &live);
    if !missing.is_empty() {
        panic!(
            "Everett MCP tools/list is missing plugin.yaml-declared Hermes tools: {}. Restore server support or update plugin.yaml before regenerating the snapshot.",
            missing.join(", ")
        );
    }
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

#[test]
fn manifest_only_names_are_reported() {
    let declared =
        std::collections::BTreeSet::from(["everett_ls".to_string(), "everett_tasks".to_string()]);
    let live = vec![serde_json::json!({"name": "everett_ls"})];
    assert_eq!(
        missing_declared_tools(&declared, &live),
        vec!["everett_tasks".to_string()]
    );
}
