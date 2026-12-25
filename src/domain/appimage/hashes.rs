use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;
use sha1::Digest as _;

pub(super) const BUFFER_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digests {
    pub sha1: String,
    pub sha256: String,
}

type Key = (PathBuf, u64, u128);

fn cache() -> &'static Mutex<HashMap<Key, Digests>> {
    static CACHE: std::sync::OnceLock<Mutex<HashMap<Key, Digests>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub fn digests(path: &Path) -> Result<Digests> {
    let (size, modified) = super::identity(path)?;
    let key = (path.to_path_buf(), size, modified);
    if let Some(found) = cache().lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
        return Ok(found.clone());
    }
    let computed = compute(path)?;
    remember(path, (size, modified), computed.clone());
    Ok(computed)
}

/// Records digests computed while writing or verifying `path`, keyed by the
/// `(size, mtime)` identity the caller observed on the hashed file handle, so
/// the next update check does not read the file again.
pub fn remember(path: &Path, identity: (u64, u128), digests: Digests) {
    let mut guard = cache().lock().unwrap_or_else(|p| p.into_inner());
    guard.retain(|(cached, _, _), _| cached != path);
    guard.insert((path.to_path_buf(), identity.0, identity.1), digests);
}

pub fn compute(path: &Path) -> Result<Digests> {
    stream(std::fs::File::open(path)?, |_| Ok(()), &|_| {})
}

/// SHA-256 alone, for previews that only compare that digest.
pub fn sha256(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; BUFFER_BYTES];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sha2::Digest::update(&mut hasher, &buffer[..read]);
    }
    Ok(hex(&sha2::Digest::finalize(hasher)))
}

/// Hashes everything read from `input` in one pass, handing each chunk to
/// `sink` (for example a staged copy) and the running byte count to
/// `progress`.
pub fn stream(
    mut input: impl Read,
    mut sink: impl FnMut(&[u8]) -> std::io::Result<()>,
    progress: &dyn Fn(u64),
) -> Result<Digests> {
    let mut sha1 = sha1::Sha1::new();
    let mut sha256 = sha2::Sha256::new();
    let mut buffer = vec![0u8; BUFFER_BYTES];
    let mut done = 0u64;
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sha1.update(&buffer[..read]);
        sha2::Digest::update(&mut sha256, &buffer[..read]);
        sink(&buffer[..read])?;
        done += read as u64;
        progress(done);
    }
    Ok(Digests {
        sha1: hex(&sha1.finalize()),
        sha256: hex(&sha2::Digest::finalize(sha256)),
    })
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_known_digests() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abc").unwrap();
        let digests = digests(&path).unwrap();
        assert_eq!(digests.sha1, "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            digests.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(sha256(&path).unwrap(), digests.sha256);
    }

    #[test]
    fn remembered_digests_are_served_for_the_same_identity_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abc").unwrap();
        let seeded = Digests {
            sha1: "seeded".into(),
            sha256: "seeded".into(),
        };
        remember(
            &path,
            super::super::identity(&path).unwrap(),
            seeded.clone(),
        );
        assert_eq!(digests(&path).unwrap(), seeded);
        remember(&path, (999, 1), seeded);
        assert_eq!(compute(&path).unwrap(), digests(&path).unwrap());
    }
}
