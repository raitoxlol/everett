use std::fs::{File, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
#[path = "settings/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "settings/windows.rs"]
mod platform;

use platform::Directory;

pub(super) struct SettingsFile {
    directory: Directory,
    name: &'static str,
    pending: String,
    pub(super) path: PathBuf,
    pub(super) text: String,
    permissions: Option<Permissions>,
}

impl SettingsFile {
    pub(super) fn open(profile: &Path, name: &'static str) -> Result<Self, String> {
        let mut directory = Directory::open_or_create(profile).map_err(|error| {
            #[cfg(unix)]
            if error.raw_os_error() == Some(libc::EILSEQ) {
                return format!("filesystem requires a UTF-8 directory name: {profile:?}");
            }
            format!("cannot open settings directory {profile:?}: {error}")
        })?;
        directory.lock().map_err(|error| {
            format!(
                "cannot lock settings directory {}: {error}",
                profile.display()
            )
        })?;
        let path = directory
            .path(profile)
            .map_err(|error| {
                format!(
                    "cannot resolve settings directory {}: {error}",
                    profile.display()
                )
            })?
            .join(name);
        let mut settings = Self {
            directory,
            name,
            pending: format!(".everett-{name}.pending"),
            path,
            text: String::new(),
            permissions: None,
        };
        settings
            .recover_pending()
            .map_err(|error| format!("cannot recover {}: {error}", settings.path.display()))?;
        match settings.directory.read(name) {
            Ok(mut file) => {
                let metadata = file.metadata().map_err(|error| error.to_string())?;
                if !metadata.is_file() {
                    return Err(format!(
                        "{} must be a regular file",
                        settings.path.display()
                    ));
                }
                file.read_to_string(&mut settings.text)
                    .map_err(|error| format!("cannot read {}: {error}", settings.path.display()))?;
                settings.permissions = Some(metadata.permissions());
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot open {}: {error}", settings.path.display())),
        }
        Ok(settings)
    }

    fn recover_pending(&self) -> io::Result<()> {
        let original = match self.directory.read_for_move(&self.pending) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if !original.metadata()?.is_file() {
            return Err(io::Error::other("pending backup must be a regular file"));
        }
        match self.directory.rename(&original, &self.pending, self.name) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let permissions = original.metadata()?.permissions();
                let mut bytes = Vec::new();
                (&original).read_to_end(&mut bytes)?;
                self.save_backup(&bytes, &permissions)?;
                #[cfg(unix)]
                self.directory.sync()?;
                self.retain_displaced(&original, &self.pending)?;
            }
            Err(error) => return Err(error),
        }
        #[cfg(unix)]
        self.directory.sync()?;
        Ok(())
    }

    pub(super) fn replace(self, text: &str) -> Result<Option<PathBuf>, String> {
        self.replace_inner(text, || {})
            .map_err(|error| format!("cannot update {}: {error}", self.path.display()))
    }

    pub(super) fn confirm_unchanged(&self) -> Result<(), String> {
        let confirm = || {
            let mut current = self.directory.read(self.name)?;
            self.check_snapshot(&mut current)?;
            self.sync_publication(&current)?;
            self.verify_profile()
        };
        confirm().map_err(|error| format!("cannot confirm {}: {error}", self.path.display()))
    }

    fn sync_publication(&self, _file: &File) -> io::Result<()> {
        #[cfg(unix)]
        self.directory.sync()?;
        #[cfg(target_vendor = "apple")]
        sync_file(_file)?;
        Ok(())
    }

    fn verify_profile(&self) -> io::Result<()> {
        let profile = self
            .path
            .parent()
            .expect("settings have a profile directory");
        self.directory.verify_path(profile).map_err(|error| {
            io::Error::other(format!("profile directory changed at {profile:?}: {error}"))
        })
    }

    fn replace_inner(
        &self,
        text: &str,
        before_publish: impl FnOnce(),
    ) -> io::Result<Option<PathBuf>> {
        self.verify_profile()?;
        let original = if self.permissions.is_some() {
            let mut file = self.directory.read(self.name)?;
            self.check_snapshot(&mut file)?;
            Some(file)
        } else {
            None
        };
        let name = format!(".everett-{}.swap", uuid::Uuid::new_v4());
        let mut staged = self
            .stage(&name, text.as_bytes(), self.permissions.as_ref())
            .map_err(|error| {
                io::Error::new(error.kind(), format!("cannot stage settings ({error})"))
            })?;
        let backup = match self.publish(&mut staged, &name, original.as_ref(), before_publish) {
            Ok(backup) => backup,
            Err(error) => {
                self.directory.discard(&staged, &name);
                return Err(error);
            }
        };

        #[cfg(unix)]
        if let Some(original) = &original {
            self.finish_exchange(&staged, &name, original)?;
        }
        let finished = self.sync_publication(&staged);
        if let Err(error) = self.verify_profile() {
            if original.is_none() {
                self.directory
                    .retract(&staged, &name, self.name)
                    .map_err(|rollback| {
                        io::Error::other(format!(
                            "{error}; cannot retract new settings ({rollback})"
                        ))
                    })?;
            }
            return Err(error);
        }
        finished?;
        let published = self
            .directory
            .read(self.name)
            .and_then(|live| self.directory.same_file(&staged, &live))
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("cannot verify published settings ({error})"),
                )
            })?;
        if !published {
            return Err(settings_changed());
        }
        Ok(backup)
    }

    fn publish(
        &self,
        staged: &mut File,
        name: &str,
        original: Option<&File>,
        before_publish: impl FnOnce(),
    ) -> io::Result<Option<PathBuf>> {
        // Persist the snapshot and both staging names before replacing the live file.
        let backup = self
            .permissions
            .as_ref()
            .map(|permissions| self.save_backup(self.text.as_bytes(), permissions))
            .transpose()?;
        #[cfg(unix)]
        self.directory.sync()?;
        if let Some(original) = original {
            let mut current = self.directory.read(self.name)?;
            if !self.directory.same_file(original, &current)? {
                return Err(settings_changed());
            }
            self.check_snapshot(&mut current)?;
        }
        self.verify_profile()?;
        before_publish();
        if let Some(original) = original {
            #[cfg(unix)]
            let result = {
                let _ = original;
                self.directory.replace(staged, name, self.name)
            };
            #[cfg(windows)]
            let result = self
                .directory
                .replace(staged, name, &self.path, original, |file| {
                    self.check_snapshot(file)
                });
            result
        } else {
            self.directory.rename(staged, name, self.name)
        }
        .map_err(|error| {
            io::Error::new(error.kind(), format!("cannot publish settings ({error})"))
        })?;
        Ok(backup)
    }

    #[cfg(unix)]
    fn finish_exchange(&self, staged: &File, name: &str, original: &File) -> io::Result<()> {
        // The exchange leaves the actual displaced entry at the staging name.
        // An outside writer can publish or edit it after the preceding check.
        let checked = (|| {
            let mut displaced = self.directory.read(name)?;
            if !self.directory.same_file(original, &displaced)? {
                return Err(settings_changed());
            }
            self.verify_profile()?;
            self.check_snapshot(&mut displaced)
        })();
        if let Err(error) = checked {
            // Only try to restore while our staged file is still live. An
            // exchange retains both entries even if a third writer races it.
            if matches!(
                self.directory
                    .read(self.name)
                    .and_then(|live| self.directory.same_file(staged, &live)),
                Ok(true)
            ) {
                self.directory.replace(staged, name, self.name)?;
            }
            if matches!(
                self.directory
                    .read(name)
                    .and_then(|file| self.directory.same_file(staged, &file)),
                Ok(true)
            ) {
                self.directory.discard(staged, name);
                self.directory.sync()?;
                return Err(error);
            }
            let recovery = self.retain_displaced(staged, name)?;
            self.directory.sync()?;
            return Err(io::Error::other(format!(
                "{error}; exchanged settings retained at {}",
                recovery.display()
            )));
        }
        // Keep the old inode reachable for writers that still hold it open.
        self.retain_displaced(staged, name)?;
        Ok(())
    }

    fn retain_displaced(&self, file: &File, name: &str) -> io::Result<PathBuf> {
        let recovery = format!(
            ".everett-{}.displaced-{}",
            self.name,
            uuid::Uuid::new_v4().simple()
        );
        self.directory
            .rename(file, name, &recovery)
            .map_err(|error| {
                io::Error::other(format!(
                    "could not move {} to {recovery}: {error}",
                    self.path.with_file_name(name).display()
                ))
            })?;
        Ok(self.path.with_file_name(recovery))
    }

    fn check_snapshot(&self, file: &mut File) -> io::Result<()> {
        let metadata = file.metadata()?;
        if metadata.is_file() && self.permissions.as_ref() == Some(&metadata.permissions()) {
            let mut contents = Vec::new();
            file.read_to_end(&mut contents)?;
            if contents == self.text.as_bytes() {
                return Ok(());
            }
        }
        Err(settings_changed())
    }

    fn save_backup(&self, bytes: &[u8], permissions: &Permissions) -> io::Result<PathBuf> {
        let temporary = format!(".everett-{}.tmp", uuid::Uuid::new_v4());
        let snapshot = self.stage(&temporary, bytes, Some(permissions))?;
        let result = self.publish_backup(&snapshot, &temporary);
        if result.is_err() {
            self.directory.discard(&snapshot, &temporary);
        }
        result
    }

    fn publish_backup(&self, snapshot: &File, temporary: &str) -> io::Result<PathBuf> {
        let stamp = crate::timefmt::strftime_local("%Y%m%d-%H%M%S", crate::session::now());
        let stem = format!("{}.everett-bak-{stamp}", self.name);
        let mut index = 0u64;
        loop {
            let name = if index == 0 {
                stem.clone()
            } else {
                format!("{stem}-{index}")
            };
            match self.directory.rename(snapshot, temporary, &name) {
                Ok(()) => return Ok(self.path.with_file_name(name)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => index += 1,
                Err(error) => return Err(error),
            }
        }
    }

    fn stage(
        &self,
        name: &str,
        bytes: &[u8],
        permissions: Option<&Permissions>,
    ) -> io::Result<File> {
        let mut file = self.directory.create(name)?;
        let result = (|| {
            file.write_all(bytes)?;
            if let Some(permissions) = permissions {
                file.set_permissions(permissions.clone())?;
            }
            sync_file(&file)
        })();
        if let Err(error) = result {
            self.directory.discard(&file, name);
            return Err(error);
        }
        Ok(file)
    }
}

fn settings_changed() -> io::Error {
    io::Error::other("settings changed during install, retry the command")
}

fn sync_file(file: &File) -> io::Result<()> {
    file.sync_all()?;
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        // Flush the storage cache as well as the kernel's cache on macOS.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(windows)]
    #[test]
    fn ntfs_rejects_a_competing_publish_after_the_snapshot_check() {
        let directory = tempfile::tempdir().unwrap();
        let live = directory.path().join("hooks.json");
        let incoming = directory.path().join("incoming.json");
        fs::write(&live, "original").unwrap();
        fs::write(&incoming, "competing settings").unwrap();
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();

        let result = settings.replace_inner("install", || {
            fs::rename(&live, directory.path().join("old.json")).unwrap();
            fs::rename(&incoming, &live).unwrap();
        });
        let actual = fs::read_to_string(live).unwrap();
        assert!(
            result.is_err(),
            "installer returned {result:?}, live settings are {actual:?}"
        );
        assert_eq!(actual, "competing settings");
    }

    #[cfg(unix)]
    #[test]
    fn noop_install_retries_a_failed_publication_sync() {
        const PROFILE: &str = "EVERETT_TEST_RETRY_PUBLICATION_PROFILE";
        const TEST: &str =
            "install::settings::tests::noop_install_retries_a_failed_publication_sync";
        if let Some(profile) = std::env::var_os(PROFILE) {
            let profile = Path::new(&profile);
            type Install = fn() -> Result<String, String>;
            let cases: [(&str, &str, &[Install]); 2] = [
                (
                    "hooks.json",
                    r#"{"hooks":{}}"#,
                    &[|| crate::install::apply("codex", None)],
                ),
                (
                    "config.toml",
                    "model = 'custom'\n",
                    &[
                        || crate::install::apply_mcp("codex", false),
                        || crate::install::apply_mcp("codex", true),
                    ],
                ),
            ];
            for (name, original, installers) in cases {
                let live = profile.join(name);
                fs::write(&live, original).unwrap();
                platform::SYNC_FAILURE_AFTER.set(Some(1));
                assert!(installers[0]().unwrap_err().contains("Input/output error"));
                let published = fs::read_to_string(&live).unwrap();
                assert_ne!(published, original);

                for install in installers {
                    platform::SYNC_FAILURE_AFTER.set(Some(0));
                    let error = install().unwrap_err();
                    assert!(error.contains("Input/output error"), "{name}: {error}");
                    assert!(install().unwrap().contains("already"));
                    assert_eq!(fs::read_to_string(&live).unwrap(), published);
                }
            }
            return;
        }
        let profile = tempfile::tempdir().unwrap();
        let test_exe = std::env::current_exe().unwrap();
        let bin = tempfile::tempdir_in(test_exe.parent().unwrap()).unwrap();
        let everett = bin.path().join("everett");
        // MCP status validates the launcher's executable name.
        fs::hard_link(test_exe, &everett).unwrap();
        let result = std::process::Command::new(everett)
            .args(["--exact", TEST])
            .env(PROFILE, profile.path())
            .env("CODEX_HOME", profile.path())
            .env("HOME", profile.path())
            .env("EVERETT_HOME", profile.path())
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }

    #[cfg(unix)]
    #[test]
    fn first_install_retracts_publication_if_profile_moves() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let moved = root.path().join("moved");
        let settings = SettingsFile::open(&profile, "hooks.json").unwrap();
        let result = settings.replace_inner("install", || {
            fs::rename(&profile, &moved).unwrap();
            fs::create_dir(&profile).unwrap();
            fs::write(profile.join("hooks.json"), "new profile").unwrap();
        });
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("profile directory changed"));
        assert_eq!(
            fs::read_to_string(profile.join("hooks.json")).unwrap(),
            "new profile"
        );
        assert_eq!(fs::read_dir(moved).unwrap().count(), 0);
    }

    #[test]
    fn update_rejects_a_replaced_settings_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hooks.json");
        let original = "{\r\n  \"hooks\": {}\r\n}\r\n";
        fs::write(&path, original).unwrap();
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();
        assert_eq!(settings.text, original);

        fs::rename(&path, directory.path().join("previous.json")).unwrap();
        fs::write(&path, "{}").unwrap();

        assert!(settings.replace("updated").is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "{}");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn update_rejects_an_in_place_edit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hooks.json");
        fs::write(&path, "original").unwrap();
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();
        fs::write(&path, "new text").unwrap();

        assert!(settings.replace("updated").is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "new text");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn update_does_not_replace_a_file_created_since_the_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hooks.json");
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();
        fs::write(&path, "{}").unwrap();

        assert!(settings.replace("updated").is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "{}");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn update_preserves_exact_original_bytes_in_distinct_backups() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hooks.json");
        let original = "{\r\n  \"hooks\": {}\r\n}\r\n";
        fs::write(&path, original).unwrap();
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();
        let first = settings.replace("next").unwrap().unwrap();
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();
        settings.confirm_unchanged().unwrap();
        let second = settings.replace("updated").unwrap().unwrap();

        assert_ne!(first, second);
        assert_eq!(fs::read(first).unwrap(), original.as_bytes());
        assert_eq!(fs::read(second).unwrap(), b"next");
        assert_eq!(fs::read(path).unwrap(), b"updated");
    }

    #[test]
    fn retry_recovers_an_interrupted_apply_without_overwriting_a_new_file() {
        for current in [None, Some("new settings")] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("hooks.json");
            let pending = directory.path().join(".everett-hooks.json.pending");
            fs::write(&pending, "original settings").unwrap();
            if let Some(current) = current {
                fs::write(&path, current).unwrap();
            }
            let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();

            assert_eq!(settings.text, current.unwrap_or("original settings"));
            assert!(!pending.exists());
            if current.is_some() {
                let backup = fs::read_dir(directory.path())
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|entry| {
                        entry
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("hooks.json.everett-bak-")
                    });
                assert_eq!(
                    fs::read_to_string(backup.unwrap()).unwrap(),
                    "original settings"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn update_rejects_a_replaced_profile_directory() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let moved = root.path().join("moved");
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("config.toml"), "original").unwrap();
        let settings = SettingsFile::open(&profile, "config.toml").unwrap();

        fs::rename(&profile, &moved).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("config.toml"), "replacement").unwrap();

        let error = settings.replace("updated").unwrap_err();
        assert!(error.contains("profile directory changed"), "{error}");
        assert_eq!(
            fs::read_to_string(moved.join("config.toml")).unwrap(),
            "original"
        );
        assert_eq!(
            fs::read_to_string(profile.join("config.toml")).unwrap(),
            "replacement"
        );
        assert_eq!(fs::read_dir(profile).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_update_keeps_the_live_path_readable() {
        const PROFILE: &str = "EVERETT_TEST_INTERRUPTED_SETTINGS_PROFILE";
        const STAGING: &str = ".everett-interrupted.swap";
        if let Some(profile) = std::env::var_os(PROFILE) {
            let settings = SettingsFile::open(Path::new(&profile), "hooks.json").unwrap();
            let original = settings.directory.read_for_move(settings.name).unwrap();
            let mut staged = settings
                .stage(STAGING, b"updated", settings.permissions.as_ref())
                .unwrap();
            settings
                .publish(&mut staged, STAGING, Some(&original), || {})
                .unwrap();
            // Exit before the installer can finish moving the displaced file.
            std::process::exit(73);
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hooks.json");
        fs::write(&path, "original").unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "install::settings::tests::interrupted_update_keeps_the_live_path_readable",
            ])
            .env(PROFILE, directory.path())
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(73), "{result:?}");

        assert_eq!(fs::read_to_string(&path).unwrap(), "updated");
        assert_eq!(
            fs::read_to_string(directory.path().join(STAGING)).unwrap(),
            "original"
        );
        let snapshot = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("hooks.json.everett-bak-")
            })
            .unwrap();
        assert_eq!(fs::read_to_string(snapshot).unwrap(), "original");
        let retry = SettingsFile::open(directory.path(), "hooks.json").unwrap();
        assert_eq!(retry.text, "updated");
    }

    #[cfg(unix)]
    #[test]
    fn backup_is_immutable_to_a_writer_with_the_displaced_file_open() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hooks.json");
        fs::write(&path, "original").unwrap();
        let mut writer = fs::OpenOptions::new().append(true).open(&path).unwrap();
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();

        let backup = settings.replace("updated").unwrap().unwrap();
        writer.write_all(b" plus later edits").unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), "original");
        assert_eq!(fs::read_to_string(path).unwrap(), "updated");
        assert!(fs::read_dir(directory.path()).unwrap().any(|entry| {
            let entry = entry.unwrap();
            entry.file_name().to_string_lossy().contains(".displaced-")
                && fs::read_to_string(entry.path()).unwrap() == "original plus later edits"
        }));
    }
}
