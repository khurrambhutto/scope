//! Turns APT `APT::Status-Fd` lines and lock waits into progress updates.
//! Formats follow APT's doc/progress-reporting.md.

#[derive(Debug, Clone, PartialEq)]
pub enum AptStatus {
    /// A friendly stage label and, when known, a 0.0–1.0 fraction.
    Progress {
        label: String,
        fraction: Option<f32>,
    },
    /// A `pmerror` report: the package (or archive) and APT's message.
    Error { item: String, message: String },
    /// A machine-readable line with nothing to show.
    Ignored,
}

/// Classifies one streamed output line. `None` means an ordinary log line.
pub fn parse(line: &str) -> Option<AptStatus> {
    let line = line.trim();
    if line.contains("Waiting for cache lock") {
        let label = match lock_holder(line) {
            Some(name) => format!("Waiting for {name} to finish"),
            None => "Waiting for another package manager to finish".into(),
        };
        return Some(AptStatus::Progress {
            label,
            fraction: None,
        });
    }
    let (kind, rest) = line.split_once(':')?;
    match kind {
        "pmstatus" | "dlstatus" | "pmconffile" | "pmerror" => {}
        "media-change" => return Some(AptStatus::Ignored),
        _ => return None,
    }
    let Some((item, percent, description)) = fields(rest) else {
        return Some(AptStatus::Ignored);
    };
    let fraction = Some((percent / 100.0).clamp(0.0, 1.0));
    Some(match kind {
        "dlstatus" => AptStatus::Progress {
            label: "Downloading".into(),
            fraction,
        },
        "pmconffile" => AptStatus::Progress {
            label: "Configuring".into(),
            fraction,
        },
        "pmerror" => AptStatus::Error {
            item: item.into(),
            message: description.trim().into(),
        },
        _ => AptStatus::Progress {
            label: stage(description).into(),
            fraction,
        },
    })
}

/// Splits `<item>:<percent>:<description>`. The item may itself contain
/// colons (`libfoo:i386`), so the first numeric field marks the percentage.
fn fields(rest: &str) -> Option<(&str, f32, &str)> {
    let mut offset = 0;
    for (index, part) in rest.split(':').enumerate() {
        let start = offset;
        offset += part.len() + 1;
        if index == 0 {
            continue;
        }
        if let Ok(percent) = part.trim().parse::<f32>() {
            if !percent.is_finite() {
                return None;
            }
            let item = &rest[..start - 1];
            let description = rest.get(offset..).unwrap_or("");
            return Some((item, percent, description));
        }
    }
    None
}

fn stage(description: &str) -> &'static str {
    let description = description.trim();
    if description.starts_with("Preparing to configure") || description.starts_with("Configuring") {
        "Configuring"
    } else if description.starts_with("Removing")
        || description.starts_with("Removed")
        || description.starts_with("Preparing for removal")
        || description.starts_with("Completely removing")
        || description.starts_with("Completely removed")
    {
        "Removing"
    } else if description.starts_with("Installed")
        || description.starts_with("Running post-installation trigger")
        || description.starts_with("Running dpkg")
    {
        "Finishing"
    } else {
        "Installing"
    }
}

fn lock_holder(line: &str) -> Option<&str> {
    let rest = &line[line.find("held by process ")? + "held by process ".len()..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    rest[digits..]
        .trim_start()
        .strip_prefix('(')
        .and_then(|tail| tail.split_once(')'))
        .map(|(name, _)| name.trim())
        .filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(label: &str, fraction: Option<f32>) -> Option<AptStatus> {
        Some(AptStatus::Progress {
            label: label.into(),
            fraction,
        })
    }

    #[test]
    fn maps_dpkg_stages_to_friendly_labels() {
        assert_eq!(
            parse("pmstatus:demo:20.0000:Installing demo (amd64)"),
            progress("Installing", Some(0.2))
        );
        assert_eq!(
            parse("pmstatus:demo:40:Preparing to configure demo (amd64)"),
            progress("Configuring", Some(0.4))
        );
        assert_eq!(
            parse("pmstatus:demo:60:Configuring demo (amd64)"),
            progress("Configuring", Some(0.6))
        );
        assert_eq!(
            parse("pmstatus:demo:80:Installed demo (amd64)"),
            progress("Finishing", Some(0.8))
        );
        assert_eq!(
            parse("pmstatus:dpkg-exec:0:Running dpkg"),
            progress("Finishing", Some(0.0))
        );
        assert_eq!(
            parse("pmstatus:man-db:95:Running post-installation trigger man-db"),
            progress("Finishing", Some(0.95))
        );
        assert_eq!(
            parse("pmstatus:old:10:Removing old (amd64)"),
            progress("Removing", Some(0.1))
        );
    }

    #[test]
    fn downloads_and_conffiles_report_progress() {
        assert_eq!(
            parse("dlstatus:1:50.5:Retrieving file 1 of 2"),
            progress("Downloading", Some(0.505))
        );
        assert_eq!(
            parse("pmconffile:/etc/demo.conf:30:'/etc/demo.conf' '/etc/demo.conf.dpkg-new' 1 1"),
            progress("Configuring", Some(0.3))
        );
    }

    #[test]
    fn architecture_qualified_packages_and_colons_in_messages_parse() {
        assert_eq!(
            parse("pmstatus:libdemo:i386:25:Unpacking libdemo:i386 (1.0)"),
            progress("Installing", Some(0.25))
        );
        assert_eq!(
            parse("pmerror:/tmp/scope-deb-x/package.deb:50:trying to overwrite '/usr/bin/x': also in y"),
            Some(AptStatus::Error {
                item: "/tmp/scope-deb-x/package.deb".into(),
                message: "trying to overwrite '/usr/bin/x': also in y".into(),
            })
        );
    }

    #[test]
    fn clamps_fractions() {
        assert_eq!(
            parse("pmstatus:demo:150:Installing demo"),
            progress("Installing", Some(1.0))
        );
    }

    #[test]
    fn lock_wait_names_the_holder() {
        assert_eq!(
            parse("Waiting for cache lock: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 1234 (unattended-upgr)... 12s"),
            progress("Waiting for unattended-upgr to finish", None)
        );
        assert_eq!(
            parse("Waiting for cache lock: Could not get lock /var/lib/dpkg/lock. It is held by process 1234... 3s"),
            progress("Waiting for another package manager to finish", None)
        );
    }

    #[test]
    fn ordinary_lines_pass_through() {
        for line in [
            "Reading package lists...",
            "Setting up demo (1.0) ...",
            "E: Sub-process /usr/bin/dpkg returned an error code (1)",
            "Get:1 http://archive.ubuntu.com/ubuntu noble/main amd64 helper 1.0",
            "",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
    }

    #[test]
    fn malformed_status_lines_are_consumed_without_progress() {
        assert_eq!(parse("pmstatus:demo"), Some(AptStatus::Ignored));
        assert_eq!(parse("media-change:disc:label"), Some(AptStatus::Ignored));
    }
}
