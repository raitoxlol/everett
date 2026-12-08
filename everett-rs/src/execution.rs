use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{EverettError, Result};

/// Names copied from Everett's own environment into every child it spawns.
///
/// Harness CLIs (Claude Code, Codex, Hermes, ...) authenticate from their own config
/// files, so provider credentials (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`,
/// `TYPESAFE_API_KEY`, ...) are deliberately absent: Everett must never hand one
/// vendor's key to another vendor's CLI. Everett's own credential-bearing settings
/// (`EVERETT_GATEWAY_TOKEN`, OAuth secrets, T3 MCP tokens, ...) are likewise absent:
/// only the explicit operational allowlist below reaches a child.
const PASS_ENV: &[&str] = &[
    "PATH",
    #[cfg(windows)]
    "PATHEXT",
    "HOME",
    #[cfg(windows)]
    "USERPROFILE",
    #[cfg(windows)]
    "APPDATA",
    #[cfg(windows)]
    "LOCALAPPDATA",
    #[cfg(windows)]
    "SYSTEMROOT",
    #[cfg(windows)]
    "CLAUDE_CODE_GIT_BASH_PATH",
    // Some CLIs resolve config or expand `~` from the passwd entry; keep it in step with HOME.
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LANGUAGE",
    "TZ",
    "TERM",
    "TMPDIR",
    "TMP",
    "TEMP",
    // Harness config/cache locations when the user relocated them off $HOME.
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    // Git over SSH inside a spawned harness signs with the running agent's socket.
    "SSH_AUTH_SOCK",
    // `hermes` picks its profile by HERMES_HOME; a spawned child must stay in the
    // profile Everett is running under instead of falling back to ~/.hermes.
    "HERMES_HOME",
    "HERMES_PROFILE",
    // Each harness CLI finds its own config and login through these when the owner
    // relocated them. They name folders, never hold credentials.
    "T3CODE_HOME",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "DEVIN_HOME",
    "PI_CODING_AGENT_DIR",
    "MUSE_DATA_HOME",
    // TLS trust for CLIs behind a custom certificate authority.
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Everett operational settings a spawned harness or nested Everett helper legitimately needs.
/// Credentials, test hooks, scheduler internals, event payloads, and server-only settings are
/// deliberately absent even when their names do not contain TOKEN, SECRET, KEY, or PASSWORD.
const EVERETT_PASS_ENV: &[&str] = &[
    // Everett profile location; nested Everett commands must use the same store.
    "EVERETT_HOME",
    // Absolute executable path used by installed plugins inside spawned harnesses.
    "EVERETT_BIN",
    // Marks Everett-generated delivery so hooks and forwarding rules match the caller's context.
    "EVERETT_SEND",
    // Carries the forwarding hop count across sessions.
    "EVERETT_HOPS",
    // Preserves the owner's forwarding hop limit.
    "EVERETT_HOP_LIMIT",
    // Identifies the calling session to Everett MCP and CLI helpers.
    "EVERETT_SESSION_ID",
    // Identifies the calling harness for session-bound validation.
    "EVERETT_HARNESS_NAME",
    // Preserves the owner's default harness selection.
    "EVERETT_HARNESS",
    // Keeps gateway workers in backend mode without exposing any gateway credential.
    "EVERETT_GATEWAY_WORKER",
    // Keeps exact destination enforcement enabled in gateway-scoped children.
    "EVERETT_GATEWAY_EXACT_IDS",
    // Preserves the Hermes profile that launched the caller.
    "EVERETT_HERMES_PROFILE",
    // Preserves the owner's opt-in to cross-profile Hermes access.
    "EVERETT_HERMES_CROSS_PROFILE",
    // Pins a Hermes session to its database generation for safe inbox pickup.
    "EVERETT_HERMES_INSTALLATION",
    // Preserves queue-only inbox enforcement for Hermes MCP children.
    "EVERETT_HERMES_QUEUE_ONLY_INBOX",
    // Selects the non-secret authentication provider mode for nested relay operations.
    "EVERETT_AUTH_PROVIDER",
    // Keeps nested relay operations on the same non-secret authentication issuer.
    "EVERETT_AUTH_ISSUER",
    // Keeps nested relay operations on the same non-secret authentication base URL.
    "EVERETT_AUTH_BASE_URL",
    // Preserves the owner's non-secret relay origin alias grouping.
    "EVERETT_AUTH_RELAY_ALIASES",
    // Keeps vault writes in the owner's configured notes location.
    "EVERETT_VAULT",
    // Keeps the vault subdirectory override with the selected vault.
    "EVERETT_VAULT_DIR",
    // Keeps memory reads and writes on the selected memory database, including `off`.
    "EVERETT_MEMORY_DB",
    // Preserves owner-configured extra skill roots.
    "EVERETT_SKILL_DIRS",
    // Preserves the owner's routing backend choice.
    "EVERETT_ROUTER",
    // Preserves the owner's relay transport selection.
    "EVERETT_RELAY_TRANSPORT",
    // Lets children find the same T3 CLI override.
    "EVERETT_T3_BIN",
    // Preserves the owner's notification mode; notification commands themselves are not inherited.
    "EVERETT_NOTIFY",
    // Preserves the owner's escalation interval for event notifications.
    "EVERETT_ESCALATE_MINUTES",
    // Preserves the owner's selected memory-merge harness.
    "EVERETT_MERGE_LLM",
];

fn passes_to_child(name: &str) -> bool {
    PASS_ENV.contains(&name) || EVERETT_PASS_ENV.contains(&name)
}

fn bare_origin(value: &str) -> bool {
    // The child receives `value` verbatim, so the raw text itself must already be
    // the canonical origin. Anything the parser would normalize away (`/x/..`,
    // `%2e%2e`, backslashes, tabs, newlines, userinfo) fails this equality.
    let Ok(url) = url::Url::parse(value) else { return false };
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback)) {
        return false;
    }
    let origin = url.origin().ascii_serialization();
    value == origin || value.strip_suffix('/') == Some(origin.as_str())
}

fn passes_value_to_child(name: &str, value: &std::ffi::OsStr) -> bool {
    let valid = match name {
        "EVERETT_AUTH_ISSUER" | "EVERETT_AUTH_BASE_URL" => value.to_str().is_some_and(bare_origin),
        "EVERETT_AUTH_RELAY_ALIASES" => value.to_str().is_some_and(|value| {
            value.split(',').map(str::trim).filter(|part| !part.is_empty()).all(bare_origin)
        }),
        _ => true,
    };
    valid && passes_to_child(name)
}

static NOTIFY_COMMAND_DROP_REPORTED: AtomicBool = AtomicBool::new(false);

pub type ChildEnv = HashMap<String, OsString>;

fn filtered_os_env() -> ChildEnv {
    let owner_agent = std::env::var_os("EVERETT_GATEWAY_OWNER_AGENT").is_some();
    let vars = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value)));
    #[cfg(windows)]
    let vars = vars.map(|(name, value)| (name.to_ascii_uppercase(), value));
    let mut env: ChildEnv = vars.filter(|(name, value)| passes_value_to_child(name, value)).collect();
    // A Claude child must open the profile Everett lists, which may come from
    // Everett's config, and must resolve it the same from any directory.
    if let Some((dir, _)) = crate::adapters::claude::relocated() {
        env.insert(crate::adapters::claude::DIR_ENV.into(), dir.into_os_string());
    }
    if owner_agent {
        for key in ["EVERETT_SESSION_ID", "EVERETT_HARNESS_NAME", "EVERETT_GATEWAY_WORKER"] {
            env.remove(key);
        }
    }
    env
}

pub(crate) fn inherited_os_env() -> ChildEnv {
    filtered_os_env()
}

pub(crate) fn inherited_env() -> HashMap<String, String> {
    filtered_os_env()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value.into_string().ok()?)))
        .collect()
}

/// Environment for a headless harness run: card hooks stay quiet, hop count carries over.
pub fn child_env(extra: &HashMap<String, String>) -> ChildEnv {
    if std::env::var_os("EVERETT_NOTIFY_COMMAND").is_some()
        && !NOTIFY_COMMAND_DROP_REPORTED.swap(true, Ordering::Relaxed)
    {
        eprintln!("EVERETT_NOTIFY_COMMAND is not passed to spawned agents; set notify_command in the Everett profile for nested notifications.");
    }
    let mut env = filtered_os_env();
    env.insert("EVERETT_SEND".into(), "1".into());
    for (k, v) in extra {
        env.insert(k.clone(), v.into());
    }
    if let Some(path) = env.get_mut("CODEX_HOME").filter(|path| !path.is_empty()) {
        *path = crate::adapters::codex::absolute_home(PathBuf::from(path.as_os_str())).into_os_string();
    }
    env
}

/// Headless command that starts a NEW session with this request.
pub fn spawn_command(harness: &str, text: &str, session_id: &str, out_file: &str) -> Result<Vec<String>> {
    if crate::harness::EXTERNAL.contains(&harness) {
        return Err(EverettError::new(
            2,
            "External agents must be registered explicitly and are inbox-only; Everett cannot spawn them.",
        ));
    }
    if text.trim().is_empty() {
        return Err(EverettError::new(2, "The request must not be empty."));
    }
    match harness {
        "claude" => Ok(if session_id.is_empty() {
            vec!["claude".into(), "--print".into(), text.into()]
        } else {
            vec!["claude".into(), "--session-id".into(), session_id.into(), "--print".into(), text.into()]
        }),
        "codex" => {
            let mut cmd = vec!["codex".into(), "exec".into(), "--skip-git-repo-check".into()];
            if !out_file.is_empty() {
                cmd.push("-o".into());
                cmd.push(out_file.into());
            }
            cmd.push(text.into());
            Ok(cmd)
        }
        "omp" => Ok(vec!["omp".into(), "-p".into(), text.into()]),
        "pi" => Ok(vec!["pi".into(), "-p".into(), text.into()]),
        "hermes" => Ok(vec!["hermes".into(), "chat".into(), "-Q".into(), "-q".into(), text.into()]),
        "grok" => Ok(if session_id.is_empty() {
            vec!["grok".into(), "-p".into(), text.into()]
        } else {
            vec!["grok".into(), "--session-id".into(), session_id.into(), "-p".into(), text.into()]
        }),
        "devin" => Ok(vec!["devin".into(), "-p".into(), text.into()]),
        "muse" => Ok(vec!["muse".into(), "exec".into(), text.into()]),
        other => Err(EverettError::new(
            2,
            format!("Cannot spawn harness {:?}; choose one of {}.", other, crate::harness::SPAWNABLE.join(", ")),
        )),
    }
}

#[cfg(unix)]
fn create_private_output_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn create_private_output_file(path: &Path) -> std::io::Result<std::fs::File> {
    crate::storage::create_private_file(path)
}

fn create_private_output(path: &Path) -> std::io::Result<()> {
    let file = create_private_output_file(path)?;
    if crate::storage::file_is_private(&file) {
        return Ok(());
    }
    drop(file);
    let _ = std::fs::remove_file(path);
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "Codex reply file is not private",
    ))
}

fn utf8_path(path: &Path, description: &str) -> std::io::Result<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{description} is not valid UTF-8"),
        )
    })
}

fn prepare_private_directory(path: &Path, description: &str) -> std::io::Result<PathBuf> {
    utf8_path(path, description)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing directory parent"))?;
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing directory name")
    })?;
    let canonical_parent = crate::storage::trusted_canonical_directory_chain(parent)?;
    let path = canonical_parent.join(name);
    utf8_path(&path, description)?;
    crate::storage::private_dir_leaf_io(&path)?;
    if !crate::storage::path_is_private_directory(&path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{description} is not private"),
        ));
    }
    let canonical = crate::storage::trusted_canonical_directory_chain(&path)?;
    utf8_path(&canonical, description)?;
    Ok(canonical)
}

fn codex_reply_root() -> std::io::Result<PathBuf> {
    let everett = std::path::absolute(crate::session::home().join(".everett"))?;
    let everett = prepare_private_directory(&everett, "Everett private directory")?;
    let root = everett.join("codex-replies");
    prepare_private_directory(&root, "Codex reply directory")
}

#[cfg(unix)]
type CodexReplyDirectory = tempfile::TempDir;
#[cfg(windows)]
type CodexReplyDirectory = crate::storage::PrivateTempDir;

struct CodexReply {
    path: PathBuf,
    arg: String,
    _directory: CodexReplyDirectory,
}

impl CodexReply {
    fn create() -> std::io::Result<Self> {
        let root = codex_reply_root()?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("reply-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        #[cfg(unix)]
        let directory = builder.tempdir_in(&root)?;
        #[cfg(windows)]
        let directory = crate::storage::create_private_tempdir(&root)?;
        let directory_path = crate::storage::trusted_canonical_directory_chain(directory.path())?;
        if !crate::storage::path_is_private_directory(&directory_path) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Codex reply directory is not private",
            ));
        }
        let path = directory_path.join("reply.txt");
        let arg = utf8_path(&path, "Codex reply file")?;
        let path = PathBuf::from(&arg);
        create_private_output(&path)?;
        Ok(Self { path, arg, _directory: directory })
    }
}

pub(crate) struct HeadlessCommand {
    pub argv: Vec<String>,
    output: Option<CodexReply>,
}

impl HeadlessCommand {
    pub fn new(harness: &str, text: &str, session_id: &str) -> Result<Self> {
        let output = if harness == "codex" {
            Some(CodexReply::create().map_err(|error| {
                EverettError::new(5, format!("Could not create the private Codex reply file: {error}"))
            })?)
        } else {
            None
        };
        let output_arg = output.as_ref().map(|output| output.arg.as_str()).unwrap_or("");
        let argv = spawn_command(harness, text, session_id, output_arg)?;
        Ok(Self { argv, output })
    }

    pub fn output(&self) -> Option<String> {
        self.output.as_ref().and_then(|output| std::fs::read_to_string(&output.path).ok()).filter(|text| !text.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub(names: &[&str]) {
        for name in names {
            std::env::remove_var(name);
        }
    }

    #[test]
    fn everett_allowlist_never_contains_credential_names() {
        for name in EVERETT_PASS_ENV {
            assert!(name.starts_with("EVERETT_"), "{name} is not an Everett variable");
            for marker in ["TOKEN", "SECRET", "KEY", "PASSWORD"] {
                assert!(!name.contains(marker), "{name} must never be added to the child allowlist");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn codex_reply_accepts_a_search_only_ancestor_around_an_owner_writable_home() {
        if !crate::test_support::isolated("execution::tests::codex_reply_accepts_a_search_only_ancestor_around_an_owner_writable_home") {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let traverse = dir.path().join("traverse");
        let home = traverse.join("home");
        std::fs::create_dir(&traverse).unwrap();
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&traverse, std::fs::Permissions::from_mode(0o111)).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();

        std::env::set_var("EVERETT_HOME", &home);
        let result = CodexReply::create();
        std::env::remove_var("EVERETT_HOME");
        std::fs::set_permissions(&traverse, std::fs::Permissions::from_mode(0o700)).unwrap();
        let reply = result.unwrap();
        assert!(
            reply.path.starts_with(home.canonicalize().unwrap()),
            "reply escaped the writable Everett home: {:?}",
            reply.path
        );
        assert!(crate::storage::path_is_private_directory(reply.path.parent().unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn codex_reply_accepts_an_owner_writable_search_only_home() {
        if !crate::test_support::isolated("execution::tests::codex_reply_accepts_an_owner_writable_search_only_home") {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o300)).unwrap();

        std::env::set_var("EVERETT_HOME", &home);
        let result = CodexReply::create();
        std::env::remove_var("EVERETT_HOME");
        let home_mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let reply = result.unwrap();
        assert!(
            reply.path.starts_with(home.canonicalize().unwrap()),
            "reply escaped the owner-writable search-only home: {:?}",
            reply.path
        );
        assert!(crate::storage::path_is_private_directory(reply.path.parent().unwrap()));
        assert_eq!(home_mode, 0o300, "reply setup changed the Everett home mode");
    }

    #[cfg(unix)]
    #[test]
    fn codex_reply_accepts_an_existing_private_store_in_a_search_only_home() {
        if !crate::test_support::isolated("execution::tests::codex_reply_accepts_an_existing_private_store_in_a_search_only_home") {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let everett = home.join(".everett");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&everett).unwrap();
        std::fs::set_permissions(&everett, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o111)).unwrap();

        std::env::set_var("EVERETT_HOME", &home);
        let result = CodexReply::create();
        std::env::remove_var("EVERETT_HOME");
        let home_mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let reply = result.unwrap();
        assert!(
            reply.path.starts_with(home.canonicalize().unwrap()),
            "reply escaped the search-only home: {:?}",
            reply.path
        );
        assert!(crate::storage::path_is_private_directory(reply.path.parent().unwrap()));
        assert_eq!(home_mode, 0o111, "reply setup changed the Everett home mode");
    }

    #[cfg(unix)]
    #[test]
    fn codex_reply_rejects_a_writable_ancestor_before_launch() {
        if !crate::test_support::isolated("execution::tests::codex_reply_rejects_a_writable_ancestor_before_launch") {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        let home = shared.join("home");
        std::fs::create_dir(&shared).unwrap();
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::env::set_var("EVERETT_HOME", &home);
        let result = codex_reply_root();
        std::env::remove_var("EVERETT_HOME");
        let error = match result {
            Ok(_) => panic!("created a Codex reply root through a writable ancestor"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("writable or replaceable"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn codex_reply_validates_redirected_ancestors_before_repairing_permissions() {
        if !crate::test_support::isolated("execution::tests::codex_reply_validates_redirected_ancestors_before_repairing_permissions") {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        let target = dir.path().join("target");
        let everett = target.join(".everett");
        std::fs::create_dir(&shared).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir(&everett).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&everett, std::fs::Permissions::from_mode(0o777)).unwrap();
        let link = shared.join("home-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        std::env::set_var("EVERETT_HOME", &link);
        let result = codex_reply_root();
        std::env::remove_var("EVERETT_HOME");
        let error = match result {
            Ok(_) => panic!("created or repaired a Codex reply root through a redirected ancestor"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("writable or replaceable"), "{error}");
        assert_eq!(
            std::fs::metadata(&everett).unwrap().permissions().mode() & 0o777,
            0o777,
            "validation failure still chmodded the redirected .everett directory"
        );
    }

    #[cfg(unix)]
    #[test]
    fn codex_reply_rejects_a_non_utf8_path_before_creating_anything() {
        if !crate::test_support::isolated("execution::tests::codex_reply_rejects_a_non_utf8_path_before_creating_anything") {
            return;
        }
        use std::os::unix::ffi::OsStringExt;
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join(OsString::from_vec(b"cwd-\xff".to_vec()));
        match std::fs::create_dir(&raw) {
            Ok(()) => {}
            Err(error) if cfg!(target_os = "macos") && error.raw_os_error() == Some(libc::EILSEQ) => {
                eprintln!("{} cannot host the raw-byte test fixture: {error}", raw.display());
                return;
            }
            Err(error) => panic!("cannot create raw-byte fixture {raw:?}: {error}"),
        }
        let original = std::env::current_dir().unwrap();
        std::env::set_var("EVERETT_HOME", ".");
        std::env::set_current_dir(&raw).unwrap();
        let result = CodexReply::create();
        std::env::set_current_dir(original).unwrap();
        std::env::remove_var("EVERETT_HOME");
        let error = match result {
            Ok(_) => panic!("created a Codex reply through a non-UTF-8 path"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("UTF-8"), "{error}");
        assert!(!raw.join(".everett").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn private_output_rejects_an_inherited_acl_before_launch() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("chmod")
            .args(["+a", "nobody allow read,file_inherit"])
            .arg(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "chmod could not write the inherited ACL fixture");
        let path = dir.path().join("reply");
        let error = create_private_output(&path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(!path.exists());
    }

    #[test]
    fn bare_origin_rejects_raw_paths_that_normalize_away() {
        assert!(bare_origin("https://auth.example.com"));
        assert!(bare_origin("https://auth.example.com/"));
        assert!(bare_origin("http://127.0.0.1:8787"));
        assert!(bare_origin("http://localhost:8787/"));
        assert!(bare_origin("https://[::1]:8443"));
        for bad in [
            "https://auth.example.com/sk-secret/..",
            "https://auth.example.com/sk-secret/%2e%2e",
            "https://auth.example.com/sk-secret/%2E%2E/",
            "https://user:pass@auth.example.com",
            "https://token@auth.example.com/",
            "https://auth.example.com/?token=x",
            "https://auth.example.com/#x",
            "https://auth.example.com//",
            "javascript:alert(1)",
            "http://auth.example.com",
            "https://auth.example.com\\sk-secret\\..",
            "https://auth.example.com/sk\tsecret/..",
            "https://auth.ex\nample.com",
            " https://auth.example.com",
            "HTTPS://auth.example.com",
            "https:///",
        ] {
            assert!(!bare_origin(bad), "{bad} must not pass to a child");
        }
    }

    #[test]
    fn child_env_drops_proxy_urls_and_invalid_auth_origins() {
        if !crate::test_support::isolated("execution::tests::child_env_drops_proxy_urls_and_invalid_auth_origins") {
            return;
        }
        for (name, value) in [
            ("EVERETT_JEV_URL", "https://jev.example/?token=secret"),
            ("EVERETT_AUTH_ISSUER", "https://user:pass@auth.example"),
            ("EVERETT_AUTH_BASE_URL", "https://relay.example/?token=secret"),
            ("EVERETT_AUTH_RELAY_ALIASES", "https://a.example,https://b.example/path"),
        ] {
            std::env::set_var(name, value);
        }
        let env = child_env(&HashMap::new());
        for name in ["EVERETT_JEV_URL", "EVERETT_AUTH_ISSUER", "EVERETT_AUTH_BASE_URL", "EVERETT_AUTH_RELAY_ALIASES"] {
            assert!(!env.contains_key(name), "{name} must not reach the child");
            std::env::remove_var(name);
        }

        std::env::set_var("EVERETT_AUTH_ISSUER", "https://auth.example");
        std::env::set_var("EVERETT_AUTH_BASE_URL", "https://relay.example:8443");
        std::env::set_var("EVERETT_AUTH_RELAY_ALIASES", "https://auth.example,https://relay.example:8443");
        let env = child_env(&HashMap::new());
        assert_eq!(env.get("EVERETT_AUTH_ISSUER").map(|v| v.to_str().unwrap()), Some("https://auth.example"));
        assert_eq!(env.get("EVERETT_AUTH_BASE_URL").map(|v| v.to_str().unwrap()), Some("https://relay.example:8443"));
        assert_eq!(env.get("EVERETT_AUTH_RELAY_ALIASES").map(|v| v.to_str().unwrap()), Some("https://auth.example,https://relay.example:8443"));
        for name in ["EVERETT_AUTH_ISSUER", "EVERETT_AUTH_BASE_URL", "EVERETT_AUTH_RELAY_ALIASES"] {
            std::env::remove_var(name);
        }
    }

    #[test]
    fn child_env_passes_everett_bin_but_not_notify_command() {
        if !crate::test_support::isolated("execution::tests::child_env_passes_everett_bin_but_not_notify_command") {
            return;
        }
        std::env::set_var("EVERETT_BIN", "/opt/everett/bin/everett");
        std::env::set_var("EVERETT_NOTIFY_COMMAND", "/opt/notify");
        let env = child_env(&HashMap::new());
        assert_eq!(env.get("EVERETT_BIN").map(|v| v.to_str().unwrap()), Some("/opt/everett/bin/everett"));
        assert!(!env.contains_key("EVERETT_NOTIFY_COMMAND"));
        std::env::remove_var("EVERETT_BIN");
        std::env::remove_var("EVERETT_NOTIFY_COMMAND");
    }

    #[cfg(unix)]
    #[test]
    fn inherited_os_env_preserves_non_utf8_socket_paths() {
        if !crate::test_support::isolated("execution::tests::inherited_os_env_preserves_non_utf8_socket_paths") {
            return;
        }
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let value = std::ffi::OsString::from_vec(b"/tmp/ssh-\xff.sock".to_vec());
        std::env::set_var("SSH_AUTH_SOCK", &value);
        let env = inherited_os_env();
        assert_eq!(env.get("SSH_AUTH_SOCK").map(|v| v.as_os_str().as_bytes()), Some(value.as_os_str().as_bytes()));
        std::env::remove_var("SSH_AUTH_SOCK");
    }

    #[test]
    fn notify_command_drop_reports_profile_migration_once() {
        if std::env::var_os("EVERETT_NOTIFY_DROP_CHILD").is_some() {
            std::env::set_var("EVERETT_NOTIFY_COMMAND", "/opt/notify");
            let _ = child_env(&HashMap::new());
            let _ = child_env(&HashMap::new());
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "execution::tests::notify_command_drop_reports_profile_migration_once", "--nocapture"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("EVERETT_NOTIFY_DROP_CHILD", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(stderr.matches("set notify_command in the Everett profile").count(), 1, "{stderr}");
    }

    #[test]
    fn spawned_child_gets_the_allowlist_and_never_a_provider_key() {
        if !crate::test_support::isolated("execution::tests::spawned_child_gets_the_allowlist_and_never_a_provider_key") {
            return;
        }
        let secrets = [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "TYPESAFE_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "EVERETT_GATEWAY_TOKEN",
            "EVERETT_OAUTH_INTROSPECTION_SECRET",
            "EVERETT_GATEWAY_IDENTITY_ADMIN_TOKEN",
            "EVERETT_FOO_SECRET",
        ];
        for name in secrets {
            std::env::set_var(name, "sk-parent-only");
        }
        std::env::set_var("UNRELATED_PARENT_VAR", "leaked");
        std::env::set_var("EVERETT_HOME", "/tmp/everett-child-home");
        std::env::set_var("EVERETT_HOPS", "2");
        let env = child_env(&HashMap::new());
        scrub(&secrets);
        std::env::remove_var("UNRELATED_PARENT_VAR");
        std::env::remove_var("EVERETT_HOME");
        std::env::remove_var("EVERETT_HOPS");

        let command: Vec<String> = vec!["/bin/sh".into(), "-c".into(),
            "for k in OPENAI_API_KEY ANTHROPIC_API_KEY TYPESAFE_API_KEY AWS_SECRET_ACCESS_KEY \
             EVERETT_GATEWAY_TOKEN EVERETT_OAUTH_INTROSPECTION_SECRET EVERETT_GATEWAY_IDENTITY_ADMIN_TOKEN \
             EVERETT_FOO_SECRET UNRELATED_PARENT_VAR; do \
             eval \"v=\\${$k-unset}\"; echo \"$k=$v\"; done; echo \"PATH=$PATH\"; echo \"EVERETT_SEND=$EVERETT_SEND\"; \
             echo \"EVERETT_HOME=$EVERETT_HOME\"; echo \"EVERETT_HOPS=$EVERETT_HOPS\""
                .into()];
        let output = crate::proc::run_capture(&command, None, &env, 10.0).unwrap();
        assert_eq!(output.code, 0, "{}", output.stderr);
        let mut checked = 0;
        for line in output.stdout.lines() {
            let (name, value) = line.split_once('=').unwrap_or((line, ""));
            match name {
                "PATH" => assert!(!value.is_empty(), "PATH must survive"),
                "EVERETT_SEND" => assert_eq!(value, "1"),
                "EVERETT_HOME" => assert_eq!(value, "/tmp/everett-child-home"),
                "EVERETT_HOPS" => assert_eq!(value, "2"),
                _ => assert_eq!(value, "unset", "{name} must not reach the child"),
            }
            checked += 1;
        }
        assert_eq!(checked, 13, "every probe line must be observed");
    }

    #[test]
    fn gateway_owner_agent_still_strips_session_binding_markers() {
        if !crate::test_support::isolated("execution::tests::gateway_owner_agent_still_strips_session_binding_markers") {
            return;
        }
        for (name, value) in [
            ("EVERETT_GATEWAY_OWNER_AGENT", "1"),
            ("EVERETT_SESSION_ID", "owner-session"),
            ("EVERETT_HARNESS_NAME", "claude"),
            ("EVERETT_GATEWAY_WORKER", "1"),
        ] {
            std::env::set_var(name, value);
        }
        let env = inherited_env();
        for name in [
            "EVERETT_GATEWAY_OWNER_AGENT",
            "EVERETT_SESSION_ID",
            "EVERETT_HARNESS_NAME",
            "EVERETT_GATEWAY_WORKER",
        ] {
            assert!(!env.contains_key(name), "{name} must not reach an owner-agent child");
            std::env::remove_var(name);
        }
    }

    #[test]
    fn inherited_env_keeps_everett_and_hermes_profile_names() {
        if !crate::test_support::isolated("execution::tests::inherited_env_keeps_everett_and_hermes_profile_names") {
            return;
        }
        std::env::set_var("EVERETT_HOME", "/tmp/everett-home-test");
        std::env::set_var("HERMES_HOME", "/tmp/hermes-home-test");
        let env = inherited_env();
        assert_eq!(env.get("EVERETT_HOME").map(String::as_str), Some("/tmp/everett-home-test"));
        assert_eq!(env.get("HERMES_HOME").map(String::as_str), Some("/tmp/hermes-home-test"));
        // A relocated harness home must reach the harness, or its CLI cannot find its data.
        std::env::set_var("T3CODE_HOME", "/tmp/t3-home-test");
        assert_eq!(inherited_env().get("T3CODE_HOME").map(String::as_str), Some("/tmp/t3-home-test"));
        std::env::remove_var("T3CODE_HOME");
        std::env::remove_var("EVERETT_HOME");
        std::env::remove_var("HERMES_HOME");
    }
}
