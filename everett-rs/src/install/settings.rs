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
    pub(super) path: PathBuf,
    pub(super) text: String,
    permissions: Option<Permissions>,
}

impl SettingsFile {
    pub(super) fn open(directory: &Path, name: &'static str) -> Result<Self, String> {
        let path = directory.join(name);
        let directory = Directory::open(directory).map_err(|error| {
            format!(
                "cannot open settings directory for {}: {error}",
                path.display()
            )
        })?;
        let mut text = String::new();
        let permissions = match directory.read(name) {
            Ok(mut file) => {
                let metadata = file.metadata().map_err(|error| error.to_string())?;
                if !metadata.is_file() {
                    return Err(format!("{} must be a regular file", path.display()));
                }
                file.read_to_string(&mut text)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
                Some(metadata.permissions())
            }
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(format!("cannot open {}: {error}", path.display())),
        };
        Ok(Self {
            directory,
            name,
            path,
            text,
            permissions,
        })
    }

    pub(super) fn replace(&self, text: &str) -> Result<Option<PathBuf>, String> {
        self.replace_inner(text)
            .map_err(|error| format!("cannot update {}: {error}", self.path.display()))
    }

    fn replace_inner(&self, text: &str) -> io::Result<Option<PathBuf>> {
        let saved = self.backup()?;
        let name = format!(".everett-{}.tmp", uuid::Uuid::new_v4());
        let mut file = self.directory.create(&name)?;
        let result = self
            .write(&mut file, text)
            .and_then(|()| self.directory.rename(&file, &name, self.name));
        if result.is_err() {
            self.directory.discard(&file, &name);
        }
        result.map(|()| saved)
    }

    fn backup(&self) -> io::Result<Option<PathBuf>> {
        if self.permissions.is_none() {
            return Ok(None);
        }
        let stamp = crate::timefmt::strftime_local("%Y%m%d-%H%M%S", crate::session::now());
        let stem = format!("{}.everett-bak-{stamp}", self.name);
        let mut index = 0u64;
        loop {
            let name = if index == 0 {
                stem.clone()
            } else {
                format!("{stem}-{index}")
            };
            match self.directory.create(&name) {
                Ok(mut file) => {
                    // Preserve the bytes read from the validated handle, even if the name was replaced.
                    if let Err(error) = self.write(&mut file, &self.text) {
                        self.directory.discard(&file, &name);
                        return Err(error);
                    }
                    return Ok(Some(self.path.with_file_name(name)));
                }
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
    fn backup_preserves_the_settings_snapshot_used_for_the_update() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hooks.json");
        let original = "{\r\n  \"hooks\": {}\r\n}\r\n";
        fs::write(&path, original).unwrap();
        let settings = SettingsFile::open(directory.path(), "hooks.json").unwrap();
        assert_eq!(settings.text, original);

        fs::rename(&path, directory.path().join("previous.json")).unwrap();
        fs::write(&path, "{}").unwrap();

        let backup = settings.replace("updated").unwrap().unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), original);
        assert_eq!(fs::read_to_string(path).unwrap(), "updated");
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
