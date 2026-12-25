use anyhow::{ensure, Result};

use super::system::{capture_stdout_env, SCAN_TIMEOUT};

pub fn native_system() -> bool {
    !super::rpm::fedora() && std::path::Path::new("/var/lib/dpkg/status").is_file()
}

pub fn base_name(id: &str) -> &str {
    id.split_once(':').map_or(id, |(name, _)| name)
}

// apt-mark and apt-get omit the native suffix even when dpkg uses a qualified ID.
pub fn native_alias<'a>(id: &'a str, native: &str) -> Option<&'a str> {
    id.split_once(':')
        .and_then(|(name, arch)| (arch == native).then_some(name))
}

pub async fn native_architecture() -> Result<String> {
    let output = capture_stdout_env(
        "dpkg",
        &["--print-architecture"],
        &[("LC_ALL", "C")],
        SCAN_TIMEOUT,
    )
    .await?;
    let arch = output.trim();
    ensure!(
        !arch.is_empty() && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Invalid dpkg architecture"
    );
    Ok(arch.to_owned())
}
