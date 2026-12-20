//! Remote-desktop and VPN clients. Their per-user folders can hold saved
//! connections, device IDs and access settings, so every place needs its own
//! selection (`sensitive`). System state such as `/etc/anydesk` or
//! `/var/lib/tailscale` belongs to the package and is never per-user cleanup.

use super::{cache, config, data, home, Rule, BASE};

const ANYDESK: Rule = Rule {
    aliases: &["anydesk"],
    places: &[home(".anydesk")],
    commands: &["anydesk"],
    evidence: "Observed with the anydesk 8.1 .deb on Ubuntu: user.conf, trace logs, cache and thumbnails in ~/.anydesk; the service's /etc/anydesk is removed by the package's purge script.",
    ..BASE
};
const TEAMVIEWER: Rule = Rule {
    aliases: &["teamviewer"],
    places: &[
        config("teamviewer"),
        data("teamviewer15"),
        cache("TeamViewer"),
    ],
    commands: &["teamviewer"],
    evidence: "Observed TeamViewer 15 .deb leftovers after removal: ~/.config/teamviewer, ~/.local/share/teamviewer15 and ~/.cache/TeamViewer (https://debianforum.de/forum/viewtopic.php?t=186462).",
    ..BASE
};
const TAILSCALE: Rule = Rule {
    aliases: &["tailscale"],
    commands: &["tailscale"],
    evidence: "Observed with the tailscale 1.106 .deb on Ubuntu: node state is root-owned in /var/lib/tailscale and the client creates no reviewed per-user folder.",
    name_match: true,
    ..BASE
};

pub(super) const RULES: &[&Rule] = &[&ANYDESK, &TEAMVIEWER, &TAILSCALE];
