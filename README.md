<p align="center">
  <img src="assets/scope-icon.svg" alt="Scope for Linux logo" width="96" />
</p>

<h1 align="center">Scope for Linux</h1>

<p align="center">Browse, update, and uninstall Linux apps in one place.</p>

<p align="center">
  <a href="https://khurrambhutto.github.io/scope/">Website</a> ·
  <a href="https://github.com/khurrambhutto/scope/releases">Downloads</a> ·
  <a href="https://github.com/khurrambhutto/scope/issues">Report an issue</a>
</p>

Scope for Linux brings installed apps, command-line tools, and Steam games into one searchable list. Inspect app details and preview updates or removals before confirming. Scope supports Ubuntu and traditional Fedora Linux installations with DNF5 on x86-64.

<p align="center">
  <img src="docs/image.png" alt="Scope app list with search and source filters" width="49%" />
  <img src="docs/app-details.png" alt="Expanded app details showing files and storage sizes" width="49%" />
</p>

## Install

Download the `.deb`, `.rpm` or AppImage from [Releases](https://github.com/khurrambhutto/scope/releases). For the v0.4.2 `.deb`, run:

```bash
sudo apt install ./scope_0.4.2_amd64.deb
```

On Fedora (beta), download the x86-64 RPM. From the download folder, run:

```bash
sudo dnf install ./scope-0.4.2.x86_64.rpm
```

For the portable AppImage:

```bash
chmod +x Scope-0.4.2-x86_64.AppImage
./Scope-0.4.2-x86_64.AppImage
```

Official `.deb` and `.rpm` builds support verified self-updates.

## Usage

Search or filter by source, select an app, then choose **Update** or **Uninstall**. Review the preview and confirm. Operations that need administrator access prompt for authentication.

Use **Updates** to see available updates and **Show all** to include packages hidden from the default app list. Protected packages remain locked.

APT and DNF apps with visible app-menu launchers appear even when installed automatically. They use the same update and uninstall previews as other apps from the same source. Uninstall previews warn when other apps or desktop features may depend on them.

Uninstall previews show app files, app data, and anything kept or unverified in one place. Reviewed app-data rules can select settings, profiles, caches and state for removal; exact-name associations and mixed-content folders require separate review. Uncheck user-data rows to retain them. Expanded app details show the same detected folders under **Review**, separately from the native removal estimate. Files inside selected folders move to Trash, including any personal content there, and remain recoverable until Trash is emptied. Shared or unverifiable data stays in place and appears in the result.

APT uninstall, including apps installed from `.deb` files, purges the package and its package configuration without autoremove. APT, DNF, Snap and Flatpak removal is checked before selected app-data cleanup starts. Flatpak profiles and saved permissions have separate choices. Snap recovery snapshots remain; normal Snap removal may create a new snapshot.

On Fedora, Scope checks RPM ownership and previews DNF5 changes. Removing an app keeps unused dependencies. If another package depends on the app and would also be removed, the preview lists it. Scope blocks transactions involving protected system packages and skips ambiguous installations of the same RPM name. Fedora Atomic Desktops do not expose DNF operations in Scope. Install local RPM files with DNF.

To install a downloaded `.deb` (Debian-based systems) or AppImage, choose **Open With → Scope**. A small installer window shows the app, then installs it with live progress; the full app list does not open or scan. When it finishes, **Open app** starts the new app and **Open Scope** opens the list. AppImages are added to your app menu and stored in `~/AppImages`.

## Supported sources

| Source | Uninstall | Update |
| --- | --- | --- |
| APT, DNF5, Snap, Flatpak | Yes | Yes |
| uv tools, pipx, Cargo | Yes | Yes |
| npm global, Bun global | Yes | Yes |
| AppImage in `~/AppImages` (installed by Scope or Gear Lever) | Yes | Yes, when the AppImage publishes update information |
| Verified extracted apps: AppDirs under `~/.local/opt`, Zed in `~/.local/zed.app`, Antigravity in `~/.local/share/Antigravity` | Yes, after ownership and launcher checks | No |
| Browser web app shortcuts (Chrome, Chromium, Brave, Edge, Vivaldi, Helium and others) | Removes the shortcut and its icons; the browser keeps the site | No |
| Other AppImages, unmanaged desktop launchers | Discovery only | Discovery only |
| Steam games | Read-only | Open in Steam |
| JetBrains Toolbox IDEs | Read-only | Open Toolbox |

Tool management supports verified installations in your home directory. Update availability depends on the package source and installation method. AppImage integration requires `squashfs-tools`; many AppImages also need `libfuse2t64` on Ubuntu or `fuse-libs` on Fedora to run.

App-data coverage is evidence-based, not a guarantee that every file an app ever created is known. Current reviewed identities include Paperling's retained `com.saqla.marklite` profile, Handy's app namespace, VS Code's configuration and Ruff's global cache. Other managed apps can offer exact package/command/launcher-name matches for review. Projects, shared manager caches, cloud data and other users' data are outside that cleanup coverage. A known running app or incomplete ownership check blocks selected cleanup. If Linux hides background-process metadata, the preview warns and leaves data unchecked; deliberate selections acknowledge only the displayed gaps, and changed process state requires a fresh preview. Background writers may recreate data; remaining paths stay visible after the app leaves the list.

The **Clean** tab finds known caches, Trash, old system logs, APT downloads and unused Flatpak runtimes. Tick what to remove, review the list and confirm. Trash starts selected. Uncheck it to keep its contents. Deletion is permanent and requires confirmation. Scope skips caches of running apps. Unknown cache folders, Docker data and older Snap versions are listed but never cleaned. Optional entries include verified npx execution caches, pnpm store pruning, interrupted Hugging Face downloads at least seven days old, and specific T3 Code, Claude, Codex and OpenCode desktop caches. Unused user runtimes require the system Python Flatpak bindings (`gir1.2-flatpak-1.0` on Ubuntu). If verification fails, check Scan warnings in the review view. The reviewed list is [`rules.json`](src/domain/clean/rules.json).

JetBrains Toolbox IDEs are discovered read-only from local Toolbox metadata. **Open Toolbox** starts the installed Toolbox launcher only when selected; IDE updates, uninstalls, and footprint measurement are unavailable in Scope.

## Build from source

Install Rust stable and your distribution’s build dependencies. On Ubuntu, run

```bash
sudo apt install build-essential pkg-config libfontconfig1-dev libx11-dev libx11-xcb-dev \
  libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev wayland-protocols
```

On Fedora, run

```bash
sudo dnf install gcc gcc-c++ pkgconf-pkg-config fontconfig-devel libX11-devel libxcb-devel \
  libxkbcommon-devel libxkbcommon-x11-devel wayland-devel wayland-protocols-devel squashfs-tools util-linux-script
```

Then build and launch Scope.

```bash
git clone https://github.com/khurrambhutto/scope.git
cd scope
cargo run
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for setup, checks, and pull request guidelines. [AGENTS.md](AGENTS.md) describes the architecture and safety rules. Report bugs through [Issues](https://github.com/khurrambhutto/scope/issues) and security vulnerabilities through [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
