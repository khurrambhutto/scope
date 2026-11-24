//! Explains APT/dpkg lock failures caused by another running package manager.

/// Returns a plain explanation when `stderr` reports that another process
/// holds the APT or dpkg lock, or `None` for any other failure.
pub(super) fn lock_message(stderr: &str) -> Option<String> {
    let line = stderr.lines().find(|line| is_lock_error(line))?;
    let holder = match holder(line) {
        Some((pid, Some(name))) => format!(" ({name}, process {pid})"),
        Some((pid, None)) => format!(" (process {pid})"),
        None => String::new(),
    };
    Some(format!(
        "Another package manager is running{holder}. Wait for it to finish or close it, then try again."
    ))
}

fn is_lock_error(line: &str) -> bool {
    line.contains("Could not get lock")
        || line.contains("Unable to acquire the dpkg frontend lock")
        || line.contains("Unable to lock directory /var/lib/apt/lists")
        || line.contains("dpkg frontend lock was locked by another process")
        || line.contains("dpkg status database is locked by another process")
}

/// Parses `held by process <pid> (<name>)` from APT's lock error.
fn holder(line: &str) -> Option<(u32, Option<&str>)> {
    let rest = &line[line.find("held by process ")? + "held by process ".len()..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let pid = rest[..digits].parse().ok()?;
    let name = rest[digits..]
        .trim_start()
        .strip_prefix('(')
        .and_then(|tail| tail.split_once(')'))
        .map(|(name, _)| name.trim())
        .filter(|name| !name.is_empty());
    Some((pid, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_process_holding_the_frontend_lock() {
        let stderr = "E: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 760240 (apt)\n\
                      E: Unable to acquire the dpkg frontend lock (/var/lib/dpkg/lock-frontend), is another process using it?\n";
        assert_eq!(
            lock_message(stderr).as_deref(),
            Some(
                "Another package manager is running (apt, process 760240). Wait for it to finish or close it, then try again."
            )
        );
    }

    #[test]
    fn finds_the_lock_after_unrelated_lines() {
        let stderr = "WARNING: apt does not have a stable CLI interface.\n\
                      E: Could not get lock /var/lib/dpkg/lock. It is held by process 42\n";
        assert_eq!(
            lock_message(stderr).as_deref(),
            Some(
                "Another package manager is running (process 42). Wait for it to finish or close it, then try again."
            )
        );
    }

    #[test]
    fn explains_lock_errors_without_a_holder() {
        for stderr in [
            "E: Unable to acquire the dpkg frontend lock (/var/lib/dpkg/lock-frontend), are you root?",
            "dpkg: error: dpkg frontend lock was locked by another process with pid 7",
            "E: Unable to lock directory /var/lib/apt/lists/",
        ] {
            assert_eq!(
                lock_message(stderr).as_deref(),
                Some(
                    "Another package manager is running. Wait for it to finish or close it, then try again."
                ),
                "{stderr}"
            );
        }
    }

    #[test]
    fn ignores_other_failures() {
        assert_eq!(lock_message("E: Unable to locate package foo"), None);
        assert_eq!(lock_message(""), None);
    }
}
