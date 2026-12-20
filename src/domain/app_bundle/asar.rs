//! Bounded reader for the top-level `package.json` inside an Electron
//! `app.asar` archive. Layout: a Chromium pickle holding the JSON file index,
//! followed by the packed file contents.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use serde::Deserialize;

use super::{PackageJson, METADATA_LIMIT};

const INDEX_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Index {
    files: Files,
}

#[derive(Deserialize)]
struct Files {
    #[serde(rename = "package.json")]
    package: Option<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    offset: Option<String>,
    size: u64,
    #[serde(default)]
    unpacked: bool,
}

pub fn package_json(path: &Path) -> Option<PackageJson> {
    let mut file = super::open_regular(path)?;
    let length = file.metadata().ok()?.len();
    let mut prefix = [0_u8; 16];
    file.read_exact(&mut prefix).ok()?;
    let word = |i: usize| {
        u64::from(u32::from_le_bytes([
            prefix[i],
            prefix[i + 1],
            prefix[i + 2],
            prefix[i + 3],
        ]))
    };
    let (pickle_size, index_size) = (word(4), word(12));
    if word(0) != 4 || index_size > INDEX_LIMIT || 16 + index_size > 8 + pickle_size {
        return None;
    }
    let mut index = vec![0_u8; usize::try_from(index_size).ok()?];
    file.read_exact(&mut index).ok()?;
    let entry = serde_json::from_slice::<Index>(&index)
        .ok()?
        .files
        .package?;
    if entry.unpacked || entry.size > METADATA_LIMIT {
        return None;
    }
    let start = (8 + pickle_size).checked_add(entry.offset?.parse::<u64>().ok()?)?;
    if start.checked_add(entry.size)? > length {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut contents = vec![0_u8; usize::try_from(entry.size).ok()?];
    file.read_exact(&mut contents).ok()?;
    serde_json::from_slice(&contents).ok()
}

#[cfg(test)]
pub(crate) fn write_fixture(path: &Path, package_json: &str) {
    let index = format!(
        r#"{{"files":{{"package.json":{{"size":{},"offset":"0"}},"dist":{{"files":{{}}}}}}}}"#,
        package_json.len()
    );
    let padded = index.len().div_ceil(4) * 4;
    let mut bytes = Vec::new();
    for word in [4, 8 + padded, 4 + padded, index.len()] {
        bytes.extend_from_slice(&u32::try_from(word).unwrap().to_le_bytes());
    }
    bytes.extend_from_slice(index.as_bytes());
    bytes.resize(16 + padded, 0);
    bytes.extend_from_slice(package_json.as_bytes());
    std::fs::write(path, bytes).unwrap();
}
