//! The path to this binary that Everett writes into harness settings and
//! schedules. A package manager upgrades by retargeting a launcher symlink and
//! deleting the old versioned directory, while `current_exe` resolves that
//! symlink on Linux and would record the directory that is about to disappear.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const NAME: &str = if cfg!(windows) { "everett.exe" } else { "everett" };

/// The `everett` on PATH that resolves to the binary at `running`. Never a
/// different binary, and never one reached through a relative PATH entry.
fn find(running: &Path, path_env: &OsStr) -> Option<PathBuf> {
    let real = running.canonicalize().ok()?;
    std::env::split_paths(path_env)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(NAME))
        // A recorded TOML/JSON command must be valid UTF-8; lossy conversion would
        // register a path that does not exist.
        .filter(|candidate| candidate.to_str().is_some())
        .filter(|candidate| candidate.canonicalize().is_ok_and(|target| target == real))
        // First in PATH order within the best kind: a link (what an upgrade
        // retargets), then a path through a linked directory, then the file.
        .min_by_key(|candidate| match candidate.symlink_metadata() {
            Ok(metadata) if metadata.file_type().is_symlink() => 0,
            _ if candidate.as_os_str() != real.as_os_str() => 1,
            _ => 2,
        })
}

/// The path to record, and whether PATH supplied it. Without a matching PATH
/// entry this is `current_exe`, which is exact but may not outlive an upgrade.
pub(crate) fn current() -> Option<(PathBuf, bool)> {
    let running = std::env::current_exe().ok()?;
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    Some(match find(&running, &path_env) {
        Some(launcher) => (launcher, true),
        None => (running, false),
    })
}

/// Explains the tradeoff after an install that could not record a launcher.
pub(crate) fn note() -> Option<String> {
    let (path, on_path) = current()?;
    (!on_path).then(|| {
        format!(
            "note: no `everett` on PATH is this binary, so its exact path was recorded: {}. \
             If an upgrade moves it, run `everett setup doctor` and repair.",
            path.display()
        )
    })
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

    #[test]
    fn non_utf8_path_candidates_are_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let running = dir.path().join("cellar/everett");
        std::fs::create_dir_all(running.parent().unwrap()).unwrap();
        std::fs::write(&running, b"").unwrap();
        let mut bytes = dir.path().as_os_str().as_encoded_bytes().to_vec();
        bytes.extend_from_slice(b"/bin-\xff");
        let non_utf8 = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        std::fs::create_dir_all(&non_utf8).unwrap();
        symlink(&running, non_utf8.join(NAME)).unwrap();
        assert!(find(&running, non_utf8.as_os_str()).is_none());
    }
}
