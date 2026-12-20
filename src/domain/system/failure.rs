//! Picks the most useful explanation for a failed command.

use super::package_lock;

/// Summarizes a failed command. `elevated` marks commands run through pkexec,
/// whose 127 exit status means authorization failed rather than a missing
/// program.
pub(super) fn summary(exit_code: Option<i32>, stderr: &str, elevated: bool) -> String {
    if let Some(message) = package_lock::lock_message(stderr) {
        return message;
    }
    if elevated && exit_code == Some(127) {
        return "Authorization failed.".into();
    }
    if stale_package_lists(stderr) {
        return "Package lists are out of date. Update your software sources and try again.".into();
    }
    let line = preferred_line(stderr).unwrap_or("command failed");
    format!("Operation failed (exit {exit_code:?}): {line}")
}

fn stale_package_lists(stderr: &str) -> bool {
    stderr
        .lines()
        .any(|line| line.contains("Failed to fetch") && line.contains("404"))
}

/// Prefers specific APT `E:` errors, then dpkg errors, then any `E:` line,
/// then the first line that is not an `N:`/`W:` notice.
pub fn preferred_line(stderr: &str) -> Option<&str> {
    let lines = || {
        stderr
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
    };
    let generic = |line: &str| line.contains("Sub-process") && line.contains("returned an error");
    lines()
        .find(|line| line.starts_with("E:") && !generic(line))
        .or_else(|| lines().find(|line| line.starts_with("dpkg: error")))
        .or_else(|| lines().find(|line| line.starts_with("E:")))
        .or_else(|| lines().find(|line| !line.starts_with("N:") && !line.starts_with("W:")))
        .or_else(|| lines().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_errors_over_notices() {
        let stderr = "N: Download is performed unsandboxed as root\nW: Some warning\nE: Unable to correct problems, you have held broken packages.\n";
        assert_eq!(
            preferred_line(stderr),
            Some("E: Unable to correct problems, you have held broken packages.")
        );
    }

    #[test]
    fn prefers_the_dpkg_error_over_the_generic_subprocess_failure() {
        let stderr = "N: notice\ndpkg: error processing archive /tmp/x.deb (--unpack):\nE: Sub-process /usr/bin/dpkg returned an error code (1)\n";
        assert_eq!(
            preferred_line(stderr),
            Some("dpkg: error processing archive /tmp/x.deb (--unpack):")
        );
        assert_eq!(
            preferred_line("E: Sub-process /usr/bin/dpkg returned an error code (1)\n"),
            Some("E: Sub-process /usr/bin/dpkg returned an error code (1)")
        );
    }

    #[test]
    fn falls_back_to_a_non_notice_line_then_any_line() {
        assert_eq!(
            preferred_line("N: a\nsomething broke\n"),
            Some("something broke")
        );
        assert_eq!(
            preferred_line("W: only a warning\n"),
            Some("W: only a warning")
        );
        assert_eq!(preferred_line("\n"), None);
    }

    #[test]
    fn explains_stale_package_lists() {
        let stderr = "E: Failed to fetch http://archive.ubuntu.com/pool/main/f/foo.deb  404  Not Found [IP: 1.2.3.4 80]\n";
        assert_eq!(
            summary(Some(100), stderr, true),
            "Package lists are out of date. Update your software sources and try again."
        );
    }

    #[test]
    fn pkexec_127_is_an_authorization_failure_only_when_elevated() {
        assert_eq!(summary(Some(127), "", true), "Authorization failed.");
        assert!(summary(Some(127), "sh: foo: not found", false).contains("not found"));
    }

    #[test]
    fn lock_errors_keep_their_explanation() {
        let stderr =
            "E: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 7 (apt)\n";
        assert!(summary(Some(100), stderr, true).starts_with("Another package manager"));
    }
}
