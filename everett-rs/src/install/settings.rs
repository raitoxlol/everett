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

#[cfg(all(test, unix))]
thread_local! {
    static AFTER_PUBLISH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
}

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
        #[cfg(windows)]
        self.directory.require_transactions(&self.path)?;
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
        #[cfg(windows)]
        if original.is_some() {
            self.directory.require_transactions(&self.path)?;
        }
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

        #[cfg(all(test, unix))]
        if let Some(after_publish) = AFTER_PUBLISH.take() {
            after_publish();
        }
        #[cfg(unix)]
        if let Some(original) = &original {
            self.finish_exchange(&staged, &name, original)?;
        }
        let finished = self.sync_publication(&staged);
        if let Err(error) = self.verify_profile() {
            if original.is_none() {
                let name = self.recovery_name();
                let recovery = self
                    .directory
                    .retract(&staged, self.name, &name)
                    .map(|retained| retained.then(|| self.recovery_location(&name)));
                return Err(self.report_rollback(error, recovery));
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
            let recovery = (|| {
                // Restore only while our candidate is still live. If a third
                // writer races the exchange, both entries remain reachable.
                if matches!(
                    self.directory
                        .read(self.name)
                        .and_then(|live| self.directory.same_file(staged, &live)),
                    Ok(true)
                ) {
                    self.directory
                        .replace(staged, name, self.name)
                        .map_err(|rollback| {
                            io::Error::other(format!(
                                "cannot restore exchanged settings from {}: {rollback}",
                                self.recovery_location(name)
                            ))
                        })?;
                }
                // Either inode may have been edited while it was live.
                self.retain_displaced(staged, name)
                    .map(|recovery| Some(self.recovery_location(&recovery)))
            })();
            return Err(self.report_rollback(error, recovery));
        }
        // Keep the old inode reachable for writers that still hold it open.
        self.retain_displaced(staged, name)?;
        Ok(())
    }

    fn report_rollback(
        &self,
        error: io::Error,
        recovery: io::Result<Option<String>>,
    ) -> io::Error {
        let message = match recovery {
            Ok(Some(location)) => format!("{error}; settings retained at {location}"),
            Ok(None) => error.to_string(),
            Err(rollback) => format!("{error}; settings rollback failed ({rollback})"),
        };
        #[cfg(unix)]
        if let Err(sync) = self
            .directory
            .sync()
            .and_then(|()| self.directory.sync_ancestors())
        {
            return io::Error::other(format!("{message}; cannot sync settings rollback ({sync})"));
        }
        io::Error::other(message)
    }

    fn recovery_name(&self) -> String {
        format!(
            ".everett-{}.displaced-{}",
            self.name,
            uuid::Uuid::new_v4().simple()
        )
    }

    fn recovery_location(&self, name: &str) -> String {
        let profile = self
            .path
            .parent()
            .expect("settings have a profile directory");
        let unverified = |path: &Path, error: io::Error| {
            let moved = match self.directory.identifies_path(path) {
                Ok(identifies) => !identifies,
                Err(error) => matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
            };
            if moved {
                format!("{name} in the moved profile directory")
            } else {
                format!(
                    "{name} in {} (cannot verify the profile directory: {error})",
                    path.display()
                )
            }
        };
        let path = match self.directory.path(profile) {
            Ok(path) if path.is_absolute() => path,
            Ok(_) => return unverified(profile, io::Error::other("expected an absolute path")),
            Err(error) => return unverified(profile, error),
        };
        if let Err(error) = self.directory.verify_path(&path) {
            return unverified(&path, error);
        }
        match self.directory.verify_file(name) {
            Ok(()) => path.join(name).display().to_string(),
            Err(error) => format!(
                "{name} in {} (cannot verify the recovery file: {error})",
                path.display()
            ),
        }
    }

    fn retain_displaced(&self, file: &File, name: &str) -> io::Result<String> {
        let recovery = self.recovery_name();
        self.directory
            .rename(file, name, &recovery)
            .map_err(|error| {
                io::Error::other(format!(
                    "could not move {} to {recovery}: {error}",
                    self.recovery_location(name)
                ))
            })?;
        Ok(recovery)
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

    #[cfg(windows)]
    #[test]
    fn windows_retraction_keeps_the_published_file_reachable() {
        let directory = tempfile::tempdir().unwrap();
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();
        let staged = settings.stage("candidate", b"installer", None).unwrap();
        let live = directory.path().join(settings.name);
        settings
            .directory
            .rename(&staged, "candidate", settings.name)
            .unwrap();
        let mut writer = fs::OpenOptions::new().append(true).open(&live).unwrap();
        writer.write_all(b" and user edits").unwrap();

        let name = settings.recovery_name();
        assert!(settings
            .directory
            .retract(&staged, settings.name, &name)
            .unwrap());
        writer.write_all(b" after rollback").unwrap();
        assert!(!live.exists());
        assert_eq!(
            fs::read(directory.path().join(&name)).unwrap(),
            b"installer and user edits after rollback"
        );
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
        run_codex_install_test(PROFILE, TEST);
    }

    #[cfg(unix)]
    fn run_codex_install_test(profile_env: &str, test: &str) {
        let profile = tempfile::tempdir().unwrap();
        let result = run_codex_install_child(profile_env, test, profile.path());
        assert!(result.status.success(), "{}", child_output(&result));
    }

    #[cfg(unix)]
    fn run_codex_install_child(
        profile_env: &str,
        test: &str,
        profile: &Path,
    ) -> std::process::Output {
        let test_exe = std::env::current_exe().unwrap();
        let bin = tempfile::tempdir_in(test_exe.parent().unwrap()).unwrap();
        let everett = bin.path().join("everett");
        // MCP status validates the launcher's executable name.
        fs::hard_link(test_exe, &everett).unwrap();
        std::process::Command::new(everett)
            .args(["--exact", test, "--nocapture"])
            .env(profile_env, profile)
            .env("CODEX_HOME", profile)
            .env("HOME", profile)
            .env("EVERETT_HOME", profile)
            .output()
            .unwrap()
    }

    #[cfg(unix)]
    fn child_output(result: &std::process::Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        )
    }

    #[cfg(unix)]
    type Install = fn() -> Result<String, String>;

    #[cfg(unix)]
    const CODEX_INSTALLERS: [(&str, &str, Install); 2] = [
        ("hooks.json", r#"{"hooks":{}}"#, || {
            crate::install::apply("codex", None)
        }),
        ("config.toml", "model = 'custom'\n", || {
            crate::install::apply_mcp("codex", false)
        }),
    ];

    #[cfg(unix)]
    #[test]
    fn rollback_retains_edits_to_first_install() {
        rollback_retains_published_edits(false, false);
    }

    #[cfg(unix)]
    #[test]
    fn rollback_retains_edits_to_update() {
        rollback_retains_published_edits(true, false);
    }

    #[cfg(unix)]
    #[test]
    fn rollback_reports_a_write_only_recovery_file_in_the_original_profile() {
        use std::os::unix::fs::PermissionsExt;

        // Root can read a write-only file.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let profile = tempfile::tempdir().unwrap();
        let live = profile.path().join("hooks.json");
        fs::write(&live, "original").unwrap();
        let mut original = fs::OpenOptions::new().append(true).open(&live).unwrap();
        let settings = SettingsFile::open(profile.path(), "hooks.json").unwrap();
        let original_path = settings.path.clone();
        AFTER_PUBLISH.set(Some(Box::new(move || {
            original.write_all(b" with user edits").unwrap();
            original
                .set_permissions(Permissions::from_mode(0o200))
                .unwrap();
            fs::set_permissions(live, Permissions::from_mode(0o200)).unwrap();
        })));
        let error = settings.replace("installer output").unwrap_err();
        fs::set_permissions(&original_path, Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            fs::read_to_string(original_path).unwrap(),
            "installer output"
        );
        let recovery = fs::read_dir(profile.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".everett-hooks.json.displaced-")
            })
            .unwrap();
        assert_eq!(
            fs::metadata(&recovery).unwrap().permissions().mode() & 0o777,
            0o200
        );
        fs::set_permissions(&recovery, Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            fs::read_to_string(&recovery).unwrap(),
            "original with user edits"
        );
        assert!(
            error.contains(recovery.canonicalize().unwrap().to_str().unwrap()),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rollback_reports_the_profile_path_after_read_permission_is_lost() {
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().canonicalize().unwrap();
        let settings = SettingsFile::open(&profile, "hooks.json").unwrap();
        let recovery = settings.recovery_name();
        fs::write(profile.join(&recovery), "retained edits").unwrap();
        fs::set_permissions(&profile, Permissions::from_mode(0o300)).unwrap();
        let location = settings.recovery_location(&recovery);
        fs::set_permissions(&profile, Permissions::from_mode(0o700)).unwrap();

        assert!(location.contains(profile.to_str().unwrap()), "{location}");
        let error = io::Error::from_raw_os_error(libc::EACCES).to_string();
        assert!(location.contains(&error), "{location}");
        assert!(!location.contains("moved"), "{location}");
    }

    #[cfg(unix)]
    #[test]
    fn rollback_names_retained_edits_if_the_moved_profile_cannot_be_resolved() {
        rollback_retains_published_edits(false, true);
    }

    #[cfg(unix)]
    fn rollback_retains_published_edits(update: bool, hide_moved_path: bool) {
        const PROFILE: &str = "EVERETT_TEST_ROLLBACK_PROFILE";
        let Some(profile) = std::env::var_os(PROFILE) else {
            let test = match (update, hide_moved_path) {
                (_, true) => {
                    "install::settings::tests::rollback_names_retained_edits_if_the_moved_profile_cannot_be_resolved"
                }
                (true, false) => "install::settings::tests::rollback_retains_edits_to_update",
                (false, false) => "install::settings::tests::rollback_retains_edits_to_first_install",
            };
            let root = tempfile::tempdir().unwrap();
            let failures: Vec<_> = CODEX_INSTALLERS
                .iter()
                .map(|(name, _, _)| run_codex_install_child(PROFILE, test, &root.path().join(name)))
                .filter(|result| !result.status.success())
                .map(|result| child_output(&result))
                .collect();
            assert!(failures.is_empty(), "{}", failures.join("\n"));
            return;
        };
        let profile = PathBuf::from(profile);
        let (name, original, install) = CODEX_INSTALLERS
            .into_iter()
            .find(|(name, _, _)| profile.file_name().unwrap() == *name)
            .unwrap();
        fs::create_dir(&profile).unwrap();
        let profile = profile.canonicalize().unwrap();
        let moved = profile.with_file_name(format!("{name}-moved"));
        let live = profile.join(name);
        let old = update.then(|| {
            fs::write(&live, original).unwrap();
            fs::OpenOptions::new().write(true).open(&live).unwrap()
        });
        let writer = std::rc::Rc::new(std::cell::RefCell::new(None));
        let open_writer = writer.clone();
        let source = profile.clone();
        let destination = moved.clone();
        AFTER_PUBLISH.set(Some(Box::new(move || {
            if let Some(mut old) = old {
                old.write_all(b"user changed the original").unwrap();
            } else {
                fs::rename(&source, &destination).unwrap();
                fs::create_dir(&source).unwrap();
                fs::write(source.join(name), "competing profile").unwrap();
            }
            let published = if update { source } else { destination }.join(name);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(published)
                .unwrap();
            file.write_all(b"user changed the published file").unwrap();
            open_writer.replace(Some(file));
            platform::HANDLE_PATH_UNAVAILABLE.set(hide_moved_path);
        })));
        let error = install();
        platform::HANDLE_PATH_UNAVAILABLE.set(false);
        let error = error.unwrap_err();
        writer
            .take()
            .unwrap()
            .write_all(b" after rollback")
            .unwrap();
        if update {
            assert!(fs::read_to_string(live)
                .unwrap()
                .starts_with("user changed the original"));
        } else {
            assert!(!moved.join(name).exists());
            assert_eq!(fs::read_to_string(live).unwrap(), "competing profile");
        }
        let recovered_in = if update { &profile } else { &moved };
        let retained = fs::read_dir(recovered_in)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                fs::read(path)
                    .is_ok_and(|bytes| bytes == b"user changed the published file after rollback")
            })
            .unwrap_or_else(|| panic!("{name}: published edits became unreachable, {error}"));
        if hide_moved_path {
            let filename = retained.file_name().unwrap().to_str().unwrap();
            assert!(
                error.contains(&format!("{filename} in the moved profile directory")),
                "{name}: {error}"
            );
            assert!(!error.contains(profile.join(filename).to_str().unwrap()), "{error}");
        } else {
            assert!(error.contains(retained.to_str().unwrap()), "{name}: {error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn retry_syncs_ancestors_above_search_only_directory() {
        use std::os::unix::fs::PermissionsExt;

        // Root can open the test directory regardless of its mode.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let search_only = root_path.join("search-only");
        let profile = search_only.join("profile");
        fs::create_dir_all(&profile).unwrap();
        fs::set_permissions(&search_only, Permissions::from_mode(0o111)).unwrap();
        platform::SYNC_FAILURE_AT.set(Some(root_path));
        let result = SettingsFile::open(&profile, "hooks.json");
        platform::SYNC_FAILURE_AT.set(None);
        fs::set_permissions(&search_only, Permissions::from_mode(0o700)).unwrap();
        let error = result.err().expect("ancestor sync should fail");
        assert!(error.contains("Input/output error"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn retry_syncs_parent_of_already_created_profile() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().canonicalize().unwrap().join("outer");
        fs::create_dir(&parent).unwrap();
        let mut skipped = Vec::new();
        for (name, _, _) in CODEX_INSTALLERS {
            let profile = parent.join(name);
            platform::SYNC_FAILURE_AT.set(Some(parent.clone()));
            let error = SettingsFile::open(&profile, name).err().unwrap();
            assert!(error.contains("Input/output error"), "{name}: {error}");
            assert!(profile.is_dir());
            // A fresh attempt sees a complete directory tree. The next
            // simulated failure at its parent still has to reach the caller.
            platform::SYNC_FAILURE_AT.set(Some(parent.clone()));
            let retry = SettingsFile::open(&profile, name);
            if retry.is_ok() {
                skipped.push(name);
                platform::SYNC_FAILURE_AT.set(None);
            }
            drop(retry);
            assert!(SettingsFile::open(&profile, name).is_ok());
            platform::SYNC_FAILURE_AT.set(Some(parent.parent().unwrap().to_owned()));
            if SettingsFile::open(&profile, name).is_ok() {
                skipped.push(name);
                platform::SYNC_FAILURE_AT.set(None);
            }
        }
        assert!(
            skipped.is_empty(),
            "retry omitted the parent sync for {skipped:?}"
        );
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
        let error = result.unwrap_err().to_string();
        assert!(error.contains("profile directory changed"), "{error}");
        assert_eq!(
            fs::read_to_string(profile.join("hooks.json")).unwrap(),
            "new profile"
        );
        assert!(!moved.join("hooks.json").exists());
        let mut entries = fs::read_dir(moved).unwrap();
        let recovery = entries.next().unwrap().unwrap().path();
        assert!(entries.next().is_none());
        assert!(error.contains(recovery.to_str().unwrap()), "{error}");
        assert_eq!(fs::read_to_string(recovery).unwrap(), "install");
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
