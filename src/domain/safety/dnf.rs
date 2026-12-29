use super::Protection;

const CRITICAL: &[&str] = &[
    "basesystem",
    "bash",
    "bootc",
    "ca-certificates",
    "coreutils",
    "coreutils-common",
    "coreutils-single",
    "dbus",
    "dbus-broker",
    "dbus-daemon",
    "dnf",
    "dnf-data",
    "dnf5",
    "dnf5-plugins",
    "efibootmgr",
    "filesystem",
    "firewalld",
    "flatpak",
    "gdm",
    "generic-release",
    "glib2",
    "gnome-control-center",
    "gnome-settings-daemon",
    "gnome-shell",
    "gtk3",
    "gtk4",
    "iproute",
    "kmod",
    "kwin",
    "lightdm",
    "login",
    "mutter",
    "ostree",
    "pam",
    "passwd",
    "pipewire",
    "plasma-desktop",
    "plasma-workspace",
    "polkit",
    "python3",
    "qt5-qtbase",
    "qt6-qtbase",
    "redhat-release",
    "rpm",
    "rpm-ostree",
    "sddm",
    "setup",
    "shadow-utils",
    "snapd",
    "sudo",
    "system-release",
    "tzdata",
    "util-linux",
    "util-linux-core",
    "wireplumber",
    "xorg-x11-server-xorg",
    "xorg-x11-server-xwayland",
    "yum",
];

const CRITICAL_PREFIXES: &[&str] = &[
    "crypto-policies",
    "dracut",
    "fedora-",
    "glibc",
    "gnome-session",
    "grub2",
    "kernel",
    "libdnf",
    "linux-firmware",
    "networkmanager",
    "packagekit",
    "policycoreutils",
    "python3-dnf",
    "python3-libdnf",
    "rpm-",
    "selinux-policy",
    "shim",
    "systemd",
];

pub(super) fn check(name: &str) -> Protection {
    let protection = check_update_dependency(name);
    if !protection.protected && is_library(&name.to_lowercase()) {
        return Protection::denied(format!(
            "'{name}' is a shared library. Scope removes apps, not libraries."
        ));
    }
    protection
}

/// Apps are updated together with their libraries, so only system packages are refused here.
pub fn check_update_dependency(name: &str) -> Protection {
    if !is_valid_name(name) {
        return Protection::denied("This package name is not valid.");
    }
    let n = name.to_lowercase();
    if CRITICAL.contains(&n.as_str())
        || CRITICAL_PREFIXES
            .iter()
            .any(|prefix| n.starts_with(prefix) && !is_user_rpm_tool(&n))
    {
        return Protection::denied(format!(
            "'{name}' is part of the system and cannot be removed or changed through Scope."
        ));
    }
    Protection::allowed()
}

pub fn is_valid_name(name: &str) -> bool {
    name.len() <= 255
        && name
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

fn is_user_rpm_tool(name: &str) -> bool {
    matches!(name, "rpm-build" | "rpmdevtools" | "rpmlint")
}

fn is_library(name: &str) -> bool {
    name.ends_with("-libs")
        || (name.starts_with("lib") && name.len() > 3 && !name.starts_with("libre"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_packages_are_protected() {
        for name in [
            "systemd",
            "systemd-udev",
            "kernel",
            "kernel-core",
            "glibc",
            "glibc-langpack-en",
            "dnf5",
            "libdnf5",
            "rpm",
            "rpm-libs",
            "fedora-release-workstation",
            "fedora-repos",
            "gnome-shell",
            "gnome-session-wayland-session",
            "NetworkManager",
            "NetworkManager-wifi",
            "PackageKit",
            "selinux-policy-targeted",
            "grub2-efi-x64",
            "shim-x64",
            "sudo",
            "plasma-workspace",
            "python3",
        ] {
            assert!(check(name).protected, "expected '{name}' to be protected");
        }
    }

    #[test]
    fn shared_libraries_are_protected() {
        for name in ["libX11", "libxml2", "gstreamer1-plugins-bad-free-libs"] {
            assert!(check(name).protected, "expected '{name}' to be protected");
        }
    }

    #[test]
    fn libraries_may_accompany_an_update_but_system_packages_may_not() {
        for name in ["libcurl", "gimp-libs", "libX11"] {
            assert!(!check_update_dependency(name).protected, "{name}");
        }
        for name in ["glibc", "libdnf5", "rpm-libs", "systemd-libs", "-rf"] {
            assert!(check_update_dependency(name).protected, "{name}");
        }
    }

    #[test]
    fn regular_apps_and_tools_are_allowed() {
        for name in [
            "firefox",
            "gimp",
            "htop",
            "vim-enhanced",
            "gnome-calculator",
            "libreoffice-writer",
            "librewolf",
            "rpm-build",
            "code",
            "google-chrome-stable",
        ] {
            assert!(!check(name).protected, "expected '{name}' to be allowed");
        }
    }

    #[test]
    fn names_with_unexpected_characters_are_rejected() {
        for name in ["", "-rf", "foo bar", "foo;rm", "../etc", "a/b", "foo:bar"] {
            assert!(check(name).protected, "expected '{name}' to be rejected");
        }
    }
}
