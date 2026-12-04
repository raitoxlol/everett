use std::ffi::OsStr;
use std::process::Command;

pub(crate) fn isolated(name: &str) -> bool {
    let receipt = format!("everett isolated test: {name}");
    if std::env::var_os("EVERETT_TEST_ISOLATED").as_deref() == Some(OsStr::new(name)) {
        eprintln!("{receipt}");
        return true;
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("EVERETT_TEST_ISOLATED", name);
    if let Some(tmpdir) = std::env::var_os("TMPDIR") {
        command.env("TMPDIR", tmpdir);
    }
    #[cfg(windows)]
    for name in ["SystemRoot", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "isolated test {name} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(&receipt),
        "isolated test {name} did not execute"
    );
    false
}

pub(crate) fn hermes_database(path: &std::path::Path, id: &str, title: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, started_at REAL, title TEXT, last_activity_at REAL);
        CREATE TABLE state_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
    db.execute("INSERT INTO sessions VALUES (?1, 'cli', ?2, ?3, ?2)", rusqlite::params![id, crate::session::now(), title]).unwrap();
    db.execute("INSERT INTO state_meta VALUES ('db_file_generation', ?)", [uuid::Uuid::new_v4().simple().to_string()]).unwrap();
}
