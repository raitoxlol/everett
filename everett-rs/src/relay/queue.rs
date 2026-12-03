//! Bounded private JSON reads without following file symlinks.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::de::DeserializeOwned;

const FILE_LIMIT: u64 = 256 * 1024;

#[cfg(test)]
thread_local! {
    pub(super) static JSON_FILE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn read_record<T: DeserializeOwned>(path: &Path) -> Option<T> {
    read_record_with(path, |_| None)
}

pub(super) fn read_outgoing(path: &Path) -> Option<super::Outgoing> {
    #[cfg(windows)]
    {
        read_record_with(path, |file| crate::storage::repair_private_owner(file).ok())
    }
    #[cfg(not(windows))]
    {
        read_record(path)
    }
}

fn read_record_with<T: DeserializeOwned>(
    path: &Path,
    repair: impl FnOnce(&File) -> Option<()>,
) -> Option<T> {
    let file = crate::storage::open_regular_read(path).ok()?;
    if file.metadata().ok()?.len() > FILE_LIMIT {
        return None;
    }
    if !crate::storage::file_is_private(&file) {
        repair(&file)?;
    }
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > FILE_LIMIT {
        return None;
    }
    #[cfg(test)]
    JSON_FILE_READS.set(JSON_FILE_READS.get() + 1);
    serde_json::from_slice(&bytes).ok()
}
