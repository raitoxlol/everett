use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::session::home;

pub fn config_path() -> PathBuf {
    home().join(".everett").join("config.toml")
}

fn alias(name: &str) -> &str {
    match name {
        "everett.vault" => "vault",
        "jev.api_key" => "typesafe_api_key",
        "everett.vault_dir" => "vault_dir",
        "everett.default_harness" => "default_harness",
        "everett.router" => "router",
        _ => name,
    }
}

/// A `[section]` header, tolerating trailing comments (`[auth] # issuer`).
fn section_header(line: &str) -> Option<String> {
    let rest = line.strip_prefix('[')?;
    let end = rest.find(']')?;
    let name = rest[..end].trim().trim_matches(|c| c == '[' || c == ']').trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn parse(text: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = section_header(line) {
            section = name;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let mut value = value.trim().to_string();
        let first = value.chars().next().unwrap_or('\0');
        if first == '"' || first == '\'' {
            let chars: Vec<char> = value.chars().skip(1).collect();
            let mut end = chars.len();
            let mut i = 0;
            while i < chars.len() {
                if chars[i] == '\\' && first == '"' {
                    i += 2;
                    continue;
                }
                if chars[i] == first {
                    end = i;
                    break;
                }
                i += 1;
            }
            let inner: String = chars[..end].iter().collect();
            value = if first == '"' { toml_unescape(&inner) } else { inner };
        } else {
            value = value.split('#').next().unwrap_or("").trim().to_string();
        }
        let name = if section.is_empty() {
            key.trim().to_string()
        } else {
            format!("{}.{}", section, key.trim())
        };
        values.insert(alias(&name).to_string(), value);
    }
    values
}

/// Bounded, nonblocking read for offline diagnostics: regular files only, at most
/// `limit` bytes. `Ok(None)` means missing; `Err(())` means unreadable or oversized.
pub(crate) fn values_bounded(limit: u64) -> Result<Option<HashMap<String, String>>, ()> {
    use std::io::Read;
    let path = config_path();
    let file = match crate::storage::open_regular_read(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let metadata = file.metadata().map_err(|_| ())?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(());
    }
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text).map_err(|_| ())?;
    if text.len() as u64 > limit {
        return Err(());
    }
    Ok(Some(parse(&text)))
}

pub fn values() -> Result<HashMap<String, String>, String> {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(text) => Ok(parse(&text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(e) => Err(format!("cannot read {}: {}", path.display(), e)),
    }
}

/// Environment variable first, then the config file, then the default. Never fails.
pub fn get(key: &str, env: Option<&str>, default: &str) -> String {
    if let Some(env) = env {
        if let Ok(v) = std::env::var(env) {
            let v = v.trim();
            if !v.is_empty() {
                return v.to_string();
            }
        }
    }
    match values() {
        Ok(v) => v.get(key).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| default.to_string()),
        Err(_) => default.to_string(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JevKeySource {
    Env,
    Config,
}

impl JevKeySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Config => "config",
        }
    }
}

/// Resolve the first nonempty Jev key: environment, then Everett config.
///
/// Hermes's `~/.hermes/.env` is deliberately not read here: it is the default
/// profile's secret file, not Everett's, and a host integration passes the key
/// to the child it spawns instead (see the everett-hermes plugin).
pub fn jev_key() -> (String, Option<JevKeySource>) {
    let key = std::env::var("TYPESAFE_API_KEY").unwrap_or_default().trim().to_string();
    if !key.is_empty() {
        return (key, Some(JevKeySource::Env));
    }
    let key = get("typesafe_api_key", None, "");
    if !key.is_empty() {
        return (key, Some(JevKeySource::Config));
    }
    (String::new(), None)
}

/// Inverse of toml_escape for the escapes Everett writes.
fn toml_unescape(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            let simple = match next {
                'n' => Some('\n'),
                'r' => Some('\r'),
                't' => Some('\t'),
                '"' => Some('"'),
                '\\' => Some('\\'),
                _ => None,
            };
            if let Some(c) = simple {
                out.push(c);
                i += 2;
                continue;
            }
            if next == 'u' && i + 5 < chars.len() {
                let hex: String = chars[i + 2..i + 6].iter().collect();
                if let Ok(n) = u32::from_str_radix(&hex, 16) {
                    if let Some(c) = char::from_u32(n) {
                        out.push(c);
                        i += 6;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Escape a value for a TOML basic string.
fn toml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// The file `set_value` atomically replaces. Following an existing symlink keeps
/// dotfiles workflows intact: the symlink remains in `~/.everett` while its
/// target is replaced. A broken symlink keeps the old behavior and is replaced.
fn write_target(path: &Path) -> PathBuf {
    let linked = fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false);
    if linked {
        if let Ok(target) = fs::canonicalize(path) {
            return target;
        }
    }
    path.to_path_buf()
}

/// Validate the operations `set_value` needs before an installer writes harness
/// files: create/open the lock, read the existing config as UTF-8, and write a
/// temporary file beside it. The temporary file is removed before returning.
pub(crate) fn ensure_saveable() -> io::Result<PathBuf> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock_target = path.with_file_name(".config.lock");
    let lock = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&lock_target)?;
    use fs2::FileExt;
    lock.lock_exclusive()?;
    match fs::read_to_string(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // `set_value` writes a temporary file in this directory before replacing
    // the config. Prove that is possible now rather than after a partial install.
    let target = write_target(&path);
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{}.", target.file_name().unwrap().to_string_lossy()))
        .suffix(".preflight")
        .tempfile_in(parent)?;
    use std::io::Write;
    tmp.write_all(b"preflight")?;
    tmp.close()?;
    Ok(path)
}

pub fn set_value(key: &str, value: &str) -> io::Result<PathBuf> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Serialize read-modify-write across processes; only a missing file is empty.
    let lock_target = path.with_file_name(".config.lock");
    let lock = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&lock_target)?;
    use fs2::FileExt;
    lock.lock_exclusive()?;
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    // Dotted keys name a section (`auth.provider` lives under `[auth]`); a
    // top-level `auth.provider = ...` line loses to the section in parse().
    let (section, leaf) = match key.split_once('.') {
        Some((s, l)) if !s.is_empty() && !l.is_empty() => (Some(s), l),
        _ => (None, key),
    };
    let entry = format!("{} = \"{}\"", leaf, toml_escape(value));

    // Bounds of the wanted section: just after its header to the next header.
    let mut bounds = None;
    if let Some(want) = section {
        for (i, raw) in lines.iter().enumerate() {
            if section_header(raw.trim()).as_deref() == Some(want) {
                let start = i + 1;
                let end = lines[start..]
                    .iter()
                    .position(|l| section_header(l.trim()).is_some())
                    .map(|p| start + p)
                    .unwrap_or(lines.len());
                bounds = Some((start, end));
                break;
            }
        }
    }
    let top_end = lines
        .iter()
        .position(|l| section_header(l.trim()).is_some())
        .unwrap_or(lines.len());

    let mut replaced = false;
    match bounds {
        Some((start, end)) => {
            for raw in &mut lines[start..end] {
                let name = raw.trim().split('=').next().unwrap_or("").trim();
                if name == leaf {
                    *raw = entry.clone();
                    replaced = true;
                    break;
                }
            }
            if !replaced {
                lines.insert(start, entry);
            }
        }
        None if section.is_none() => {
            for raw in &mut lines[..top_end] {
                let name = raw.trim().split('=').next().unwrap_or("").trim();
                if name == leaf {
                    *raw = entry.clone();
                    replaced = true;
                    break;
                }
            }
            if !replaced {
                lines.insert(top_end, entry);
            }
        }
        None => {
            // No [section] yet: keep an existing legacy dotted top-level line,
            // otherwise append a real section so strict TOML stays valid.
            let dotted = format!("{} = \"{}\"", key, toml_escape(value));
            for raw in &mut lines[..top_end] {
                let name = raw.trim().split('=').next().unwrap_or("").trim();
                if name == key {
                    *raw = dotted;
                    replaced = true;
                    break;
                }
            }
            if !replaced {
                if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push(format!("[{}]", section.unwrap()));
                lines.push(entry);
            }
        }
    }
    let target = write_target(&path);
    let rendered = lines.join("\n") + "\n";
    crate::storage::save(&target, rendered.as_bytes()).map_err(io::Error::other)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_value_escapes_and_roundtrips_toml() {
        if !crate::test_support::isolated("config::tests::set_value_escapes_and_roundtrips_toml") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("EVERETT_HOME", dir.path());
        set_value("vault", "a\"b\\c\nline").unwrap();
        let text = fs::read_to_string(config_path()).unwrap();
        assert!(text.contains(r#"vault = "a\"b\\c\nline""#), "{text}");
        assert_eq!(get("vault", None, ""), "a\"b\\c\nline");
    }

    #[cfg(unix)]
    #[test]
    fn writes_use_the_open_temp_file_under_a_restrictive_umask() {
        const CHILD_HOME: &str = "EVERETT_CONFIG_UMASK_CHILD_HOME";
        const CHILD_OPERATION: &str = "EVERETT_CONFIG_UMASK_CHILD_OPERATION";
        if let Some(home) = std::env::var_os(CHILD_HOME) {
            std::env::set_var("EVERETT_HOME", PathBuf::from(home));
            let operation = std::env::var(CHILD_OPERATION).unwrap();
            match operation.as_str() {
                "preflight" => {
                    ensure_saveable().unwrap();
                }
                "set_value" => {
                    set_value("vault", "local").unwrap();
                }
                operation => panic!("unknown umask child operation {operation}"),
            }
            eprintln!("config restrictive-umask {operation} child completed");
            return;
        }

        for operation in ["preflight", "set_value"] {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join(".everett")).unwrap();
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "config::tests::writes_use_the_open_temp_file_under_a_restrictive_umask",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env(CHILD_HOME, dir.path())
                .env(CHILD_OPERATION, operation);
            if let Some(tmpdir) = std::env::var_os("TMPDIR") {
                command.env("TMPDIR", tmpdir);
            }
            use std::os::unix::process::CommandExt;
            // SAFETY: umask is async-signal-safe and runs before exec.
            unsafe {
                command.pre_exec(|| {
                    libc::umask(0o777);
                    Ok(())
                });
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "restrictive-umask {operation} child failed: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains(&format!("config restrictive-umask {operation} child completed")),
                "restrictive-umask {operation} child did not execute"
            );
            if operation == "set_value" {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(dir.path().join(".everett/config.toml")).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
        }
    }

    #[test]
    fn preflight_does_not_clobber_an_existing_file() {
        if !crate::test_support::isolated("config::tests::preflight_does_not_clobber_an_existing_file") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("EVERETT_HOME", dir.path());
        let config_dir = dir.path().join(".everett");
        fs::create_dir_all(&config_dir).unwrap();
        let occupied = config_dir.join(format!(".config.toml.{}.preflight", std::process::id()));
        fs::write(&occupied, b"keep me").unwrap();

        ensure_saveable().unwrap();

        assert_eq!(fs::read(&occupied).unwrap(), b"keep me");
    }

    #[test]
    fn set_value_does_not_clobber_an_existing_temp_file() {
        if !crate::test_support::isolated("config::tests::set_value_does_not_clobber_an_existing_temp_file") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("EVERETT_HOME", dir.path());
        let config_dir = dir.path().join(".everett");
        fs::create_dir_all(&config_dir).unwrap();
        let occupied = config_dir.join(format!(".config.toml.{}.tmp", std::process::id()));
        fs::write(&occupied, b"keep me").unwrap();

        set_value("vault", "local").unwrap();

        assert_eq!(fs::read(&occupied).unwrap(), b"keep me");
    }

    #[test]
    fn set_value_writes_into_existing_section() {
        if !crate::test_support::isolated("config::tests::set_value_writes_into_existing_section") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("EVERETT_HOME", dir.path());
        fs::create_dir_all(config_path().parent().unwrap()).unwrap();
        fs::write(config_path(), "[auth] # issuer\nprovider = \"other\"\n").unwrap();
        set_value("auth.provider", "cloudflare").unwrap();
        assert_eq!(get("auth.provider", None, ""), "cloudflare");
        let text = fs::read_to_string(config_path()).unwrap();
        assert!(text.contains("[auth] # issuer"), "{text}");
        assert!(text.contains("provider = \"cloudflare\""), "{text}");
    }

    #[test]
    fn set_value_appends_missing_section() {
        if !crate::test_support::isolated("config::tests::set_value_appends_missing_section") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("EVERETT_HOME", dir.path());
        fs::create_dir_all(config_path().parent().unwrap()).unwrap();
        fs::write(config_path(), "vault = \"v\"\n").unwrap();
        set_value("auth.provider", "cloudflare").unwrap();
        assert_eq!(get("auth.provider", None, ""), "cloudflare");
        let text = fs::read_to_string(config_path()).unwrap();
        assert!(text.contains("[auth]\nprovider = \"cloudflare\""), "{text}");
        // Idempotent: a second write replaces inside the section, not a duplicate.
        set_value("auth.provider", "cloudflare").unwrap();
        let text = fs::read_to_string(config_path()).unwrap();
        assert_eq!(text.matches("provider").count(), 1, "{text}");
    }

    #[test]
    fn set_value_replaces_legacy_dotted_line() {
        if !crate::test_support::isolated("config::tests::set_value_replaces_legacy_dotted_line") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("EVERETT_HOME", dir.path());
        fs::create_dir_all(config_path().parent().unwrap()).unwrap();
        fs::write(config_path(), "auth.provider = \"old\"\n").unwrap();
        set_value("auth.provider", "cloudflare").unwrap();
        assert_eq!(get("auth.provider", None, ""), "cloudflare");
        let text = fs::read_to_string(config_path()).unwrap();
        assert!(!text.contains("[auth]"), "{text}");
    }

    #[test]
    fn parse_reads_keys_under_commented_section_headers() {
        let values = parse("[auth] # issuer\nprovider = \"cloudflare\"\n");
        assert_eq!(values.get("auth.provider").map(String::as_str), Some("cloudflare"));
    }
}
