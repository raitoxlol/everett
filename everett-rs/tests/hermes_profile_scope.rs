//! Review item 4: one Hermes profile must not see or drive another's sessions by default.

mod common;

use common::lib_home;
use everett::adapters::hermes;
use everett::send::command_for;
use everett::session::{now, Session};
use std::collections::HashMap;
use std::path::Path;

type SessionRow<'a> = (&'a str, &'a str, f64, &'a str, &'a str, Option<&'a str>, Option<&'a str>, i64, f64);

fn make_db(path: &Path, rows: &[SessionRow<'_>]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let con = rusqlite::Connection::open(path).unwrap();
    con.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT NOT NULL, started_at REAL NOT NULL, ended_at REAL,
           cwd TEXT, title TEXT, profile_name TEXT, parent_session_id TEXT, hidden INTEGER DEFAULT 0,
           archived INTEGER DEFAULT 0, last_activity_at REAL);
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL,
           content TEXT, timestamp REAL NOT NULL);",
    )
    .unwrap();
    for r in rows {
        con.execute(
            "INSERT INTO sessions (id, source, started_at, cwd, title, profile_name, parent_session_id, hidden, last_activity_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            rusqlite::params![r.0, r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8],
        )
        .unwrap();
    }
}

/// Two named profiles plus the default root, so scope mistakes are visible.
fn seed(home: &Path) {
    let t = now();
    make_db(&home.join(".hermes/profiles/max/state.db"), &[(
        "h-max-cli", "cli", t - 600.0, "/work/max", "Max task", None, None, 0, t - 60.0,
    )]);
    make_db(&home.join(".hermes/profiles/ada/state.db"), &[(
        "h-ada-cli", "cli", t - 600.0, "/work/ada", "Ada task", None, None, 0, t - 60.0,
    )]);
    make_db(&home.join(".hermes/state.db"), &[(
        "h-root-cli", "cli", t - 600.0, "/work/root", "Root task", None, None, 0, t - 60.0,
    )]);
}

fn clear_scope_env() {
    std::env::remove_var(hermes::PROFILE_ENV);
    std::env::remove_var(hermes::CROSS_PROFILE_ENV);
}

fn ids(sessions: Vec<Session>) -> Vec<String> {
    let mut ids: Vec<String> = sessions.into_iter().map(|s| s.id).collect();
    ids.sort();
    ids
}

fn by_id(sessions: Vec<Session>) -> HashMap<String, Session> {
    sessions.into_iter().map(|s| (s.id.clone(), s)).collect()
}

fn ada_session(home: &Path) -> Session {
    by_id(hermes::read_db("ada", &home.join(".hermes/profiles/ada/state.db"), 72.0).unwrap())
        .remove("h-ada-cli")
        .unwrap()
}

#[test]
fn scoped_listing_shows_only_the_calling_profile() {
    let h = lib_home();
    seed(&h.path());
    clear_scope_env();

    assert_eq!(
        ids(hermes::scan(72.0)),
        ["h-ada-cli", "h-max-cli", "h-root-cli"],
        "no profile set keeps the historical all-profiles view"
    );

    std::env::set_var(hermes::PROFILE_ENV, "max");
    assert_eq!(ids(hermes::scan(72.0)), ["h-max-cli"]);

    std::env::set_var(hermes::PROFILE_ENV, "ada");
    assert_eq!(ids(hermes::scan(72.0)), ["h-ada-cli"]);

    std::env::set_var(hermes::PROFILE_ENV, "default");
    assert_eq!(ids(hermes::scan(72.0)), ["h-root-cli"]);
    clear_scope_env();
}

#[test]
fn scoped_cli_listing_and_search_see_only_the_calling_profile() {
    let fx = common::fixture();
    seed(&fx.home());

    let scoped = fx.run_stdin(&["ls", "--json"], "", &[("EVERETT_HERMES_PROFILE", "max")]);
    assert_eq!(scoped.status.code(), Some(0), "{}", String::from_utf8_lossy(&scoped.stderr));
    let listed: Vec<serde_json::Value> = serde_json::from_slice(&scoped.stdout).unwrap();
    let titles: Vec<&str> = listed.iter().map(|s| s["title"].as_str().unwrap_or("")).collect();
    assert_eq!(titles, ["Max task"], "scoped listing leaked another profile");

    let unscoped = fx.run_stdin(&["ls", "--json"], "", &[]);
    let listed: Vec<serde_json::Value> = serde_json::from_slice(&unscoped.stdout).unwrap();
    assert_eq!(listed.len(), 3, "no profile set must keep the old all-profiles listing");
}

#[test]
fn resume_into_another_profile_is_refused() {
    let h = lib_home();
    seed(&h.path());
    clear_scope_env();
    std::env::set_var(hermes::PROFILE_ENV, "max");

    let ada = ada_session(&h.path());
    let err = command_for(&ada, "go").unwrap_err();
    assert_eq!(err.code, 2);
    assert!(err.message.contains("`ada`") && err.message.contains("`max`"), "{}", err.message);
    assert!(err.message.contains("hermes.cross_profile"), "{}", err.message);
    assert!(err.message.contains("EVERETT_HERMES_CROSS_PROFILE"), "{}", err.message);

    let own = by_id(hermes::scan(72.0)).remove("h-max-cli").unwrap();
    assert_eq!(
        command_for(&own, "go").unwrap(),
        ["hermes", "-p", "max", "chat", "--resume", "h-max-cli", "-Q", "-q", "go"]
    );
    clear_scope_env();
}

#[test]
fn cross_profile_opt_in_restores_listing_and_resume() {
    let h = lib_home();
    seed(&h.path());
    clear_scope_env();
    std::env::set_var(hermes::PROFILE_ENV, "max");
    std::env::set_var(hermes::CROSS_PROFILE_ENV, "1");
    assert_eq!(ids(hermes::scan(72.0)), ["h-ada-cli", "h-max-cli", "h-root-cli"]);
    assert_eq!(command_for(&ada_session(&h.path()), "go").unwrap()[..3], ["hermes", "-p", "ada"]);

    // The owner can also opt in from the Everett config instead of the environment.
    std::env::remove_var(hermes::CROSS_PROFILE_ENV);
    std::fs::create_dir_all(h.path().join(".everett")).unwrap();
    std::fs::write(h.path().join(".everett/config.toml"), "[hermes]\ncross_profile = true\n").unwrap();
    assert_eq!(ids(hermes::scan(72.0)), ["h-ada-cli", "h-max-cli", "h-root-cli"]);
    assert!(command_for(&ada_session(&h.path()), "go").is_ok());
    clear_scope_env();
}

#[test]
fn no_calling_profile_keeps_the_historical_behaviour() {
    let h = lib_home();
    seed(&h.path());
    clear_scope_env();

    assert_eq!(ids(hermes::scan(72.0)), ["h-ada-cli", "h-max-cli", "h-root-cli"]);
    assert_eq!(command_for(&ada_session(&h.path()), "go").unwrap()[..3], ["hermes", "-p", "ada"]);
}
