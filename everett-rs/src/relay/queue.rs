//! Bounded private JSON reads without following file symlinks.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

const FILE_LIMIT: u64 = 256 * 1024;

#[cfg(test)]
thread_local! {
    pub(super) static JSON_FILE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn json_paths(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

pub(crate) fn read_record<T: DeserializeOwned>(path: &Path) -> Option<T> {
    read_record_with(path, FILE_LIMIT, reject_shared_record).ok().flatten()
}

pub(super) fn read_outgoing(path: &Path) -> Option<super::Outgoing> {
    read_retry_record(path).ok().flatten()
}

pub(super) fn read_retry_record<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    read_retry_record_with_limit(path, FILE_LIMIT)
}

pub(super) fn read_retry_record_with_limit<T: DeserializeOwned>(
    path: &Path,
    max_bytes: u64,
) -> io::Result<Option<T>> {
    #[cfg(windows)]
    return read_record_with(path, max_bytes, crate::storage::repair_private_owner);
    #[cfg(not(windows))]
    read_record_with(path, max_bytes, reject_shared_record)
}

fn reject_shared_record(_: &File) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "shared relay record",
    ))
}

fn read_record_with<T: DeserializeOwned>(
    path: &Path,
    max_bytes: u64,
    repair: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<Option<T>> {
    let file = match crate::storage::open_regular_read(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if file.metadata()?.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "relay record exceeds size limit",
        ));
    }
    if !crate::storage::file_is_private(&file) {
        repair(&file)?;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "relay record exceeds size limit",
        ));
    }
    #[cfg(test)]
    JSON_FILE_READS.set(JSON_FILE_READS.get() + 1);
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(io::Error::from)
}
