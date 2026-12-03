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
        self.restore_or_save(&original).map(|_| ())
    }

    fn restore_or_save(&self, original: &File) -> io::Result<Option<PathBuf>> {
        match self.directory.rename(original, &self.pending, self.name) {
            Ok(()) => Ok(None),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                self.save_backup(original).map(Some)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn replace(self, text: &str) -> Result<Option<PathBuf>, String> {
        self.replace_inner(text)
            .map_err(|error| format!("cannot update {}: {error}", self.path.display()))
    }

    fn replace_inner(&self, text: &str) -> io::Result<Option<PathBuf>> {
        let name = format!(".everett-{}.tmp", uuid::Uuid::new_v4());
        let mut file = self.directory.create(&name)?;
        let original = match self
            .write(&mut file, text)
            .and_then(|()| self.commit(&file, &name))
        {
            Ok(original) => original,
            Err(error) => {
                self.directory.discard(&file, &name);
                return Err(error);
            }
        };
        original
            .map(|original| self.save_backup(&original))
            .transpose()
    }

    fn commit(&self, staged: &File, name: &str) -> io::Result<Option<File>> {
        if self.permissions.is_none() {
            self.directory.rename(staged, name, self.name)?;
            return Ok(None);
        }

        let mut original = self.directory.read_for_move(self.name)?;
        self.check_snapshot(&mut original)?;
        // There is no compare-and-replace rename. Keep the displaced file
        // under a recovery name, then publish only into an empty slot.
        self.directory.rename(&original, self.name, &self.pending)?;
        // Another application can rename over the settings between the
        // initial comparison and the move. Check the file actually displaced.
        let result = self
            .directory
            .read(&self.pending)
            .and_then(|mut displaced| self.check_snapshot(&mut displaced))
            .and_then(|()| self.directory.rename(staged, name, self.name));
        if let Err(error) = result {
            // Keep any version a competing writer has already published.
            let error = match self.restore_or_save(&original) {
                Ok(None) => error,
                Ok(Some(path)) => io::Error::other(format!(
                    "{error}; displaced settings saved at {}",
                    path.display()
                )),
                Err(restore) => {
                    let path = self.path.with_file_name(&self.pending);
                    io::Error::other(format!(
                        "{error}; could not recover settings from {}: {restore}",
                        path.display()
                    ))
                }
            };
            return Err(error);
        }
        Ok(Some(original))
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
        Err(io::Error::other(
            "settings changed during install, retry the command",
        ))
    }

    fn save_backup(&self, original: &File) -> io::Result<PathBuf> {
        let stamp = crate::timefmt::strftime_local("%Y%m%d-%H%M%S", crate::session::now());
        let stem = format!("{}.everett-bak-{stamp}", self.name);
        let mut index = 0u64;
        loop {
            let name = if index == 0 {
                stem.clone()
            } else {
                format!("{stem}-{index}")
            };
            match self.directory.rename(original, &self.pending, &name) {
                Ok(()) => return Ok(self.path.with_file_name(name)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => index += 1,
                Err(error) => return Err(error),
            }
        }
    }

    fn write(&self, file: &mut File, text: &str) -> io::Result<()> {
        file.write_all(text.as_bytes())?;
        if let Some(permissions) = &self.permissions {
            file.set_permissions(permissions.clone())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
    fn update_and_backup_stay_in_the_opened_directory() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let moved = root.path().join("moved");
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("config.toml"), "original").unwrap();
        let settings = SettingsFile::open(&profile, "config.toml").unwrap();

        fs::rename(&profile, &moved).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("config.toml"), "replacement").unwrap();

        let backup = settings.replace("updated").unwrap().unwrap();
        assert_eq!(
            fs::read_to_string(moved.join(backup.file_name().unwrap())).unwrap(),
            "original"
        );
        assert_eq!(
            fs::read_to_string(moved.join("config.toml")).unwrap(),
            "updated"
        );
        assert_eq!(
            fs::read_to_string(profile.join("config.toml")).unwrap(),
            "replacement"
        );
        assert_eq!(fs::read_dir(profile).unwrap().count(), 1);
    }
}
