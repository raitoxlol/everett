pub mod access;
mod account;
pub mod build_info;
pub mod adapters;
pub mod auth;
pub mod capability;
pub mod cards;
mod delivery_status;
pub mod claude_wake;
pub mod cli;
pub mod cloudflare_auth;
pub mod config;
pub mod control;
pub mod core;
pub mod dashboard;
pub mod directory;
pub mod doctor;
pub mod error;
pub mod events;
pub mod fmt;
pub mod gateway;
mod gateway_events;
pub mod hooks_common;
pub mod host;
pub mod execution;
pub mod harness;
pub mod inbox;
pub mod install;
pub mod mcp;
pub mod memory;
pub mod messaging;
pub mod onboard;
pub mod onboard_handoff;
pub mod omp_wake;
pub mod paths;
pub mod peer;
pub mod proc;
pub mod proof_wake;
pub mod receiver_wake;
pub mod receiver_webhook;
pub mod registry;
pub mod relay;
pub mod route;
pub mod run_state;
pub mod send;
pub mod session;
pub mod skill_match;
pub mod skills;
mod storage;
mod spawn_history;
mod search_terms;
mod nudge;
pub mod t3_wake;
pub mod tasks;
pub mod teresis;
pub mod timefmt;
pub mod trunk;
pub mod trunk_schedule;
pub mod tui;
pub mod tunnel;

#[cfg(windows)]
mod windows_profile;

#[cfg(test)]
mod test_support;

#[cfg(test)]
extern crate self as everett;
