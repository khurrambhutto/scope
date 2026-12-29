# Scope

Linux desktop app that unifies installed packages and apps across APT, Snap, Flatpak, AppImage, locally discovered Steam games and JetBrains Toolbox IDEs, and verified user tools from uv, pipx, Cargo, npm, and Bun into one list with preview-first uninstall and update for supported package-manager sources. Product story and install steps are in [README.md](README.md). Primary target is Ubuntu (`.deb` first).

## Design principles

- Cut taglines, helper text, and secondary labels. If a screen needs them to make sense, fix the layout.
- Always choose the approach that improves user experience (UX), developer experience (DX), and agent experience (AX) together, while preserving existing behavior and safety guarantees.

## Stack

- GPUI shell via the `gpui-kit 0.7` facade (Zed's GPUI snapshot, no webview). Rust binary in `src/`, `Cargo.toml` at root.
- `tokio` for async process execution with per-command timeouts. DTOs are `serde` in Rust.
- History: the domain was vendored from the old Tauri backend (`src-tauri/`, React in `src/`). Tauri is archived on tag `tauri-final`, the GTK and Qt versions on tag `gtk-qt-final`.

## Commands

```bash
cargo run
cargo check
cargo test
cargo test operations::   # one module
cargo clippy
```

## Repository map

```
src/                      GPUI app
  main.rs                 composition and wiring only
  instance.rs             single process: binds a $XDG_RUNTIME_DIR socket first;
                          later launches forward opened files (or an empty
                          request for the main window) to it
  backend/scan_cache.rs   background cache reads and ordered atomic writes
  backend.rs              thin orchestration: scan + persistent cache,
                          plan preview/apply with streamed logs,
                          scope-icon:// URL decoding
  domain/                 backend domain (vendored from old src-tauri/src/)
    scanner/              per-source inventory and update checks (apt.rs, snap.rs, flatpak.rs,
                          appimage.rs, steam.rs, jetbrains_toolbox.rs); pipeline.rs publishes
                          the enriched inventory before the final update results
    desktop_entries/      .desktop discovery and parsing
    install_launch.rs     finds the launcher a finished install added and opens
                          it with `gio launch` after an explicit click
    icons/                icon theme resolution and scope-icon:// URLs
    operations/           preview/apply flows, local .deb install, APT simulation, PlanStore;
                          deb_archive.rs holds private verified .deb copies per plan;
                          apt_progress.rs turns APT status lines into progress;
                          uninstall_disclosures/ reads systemd units, Snap data and
                          shell startup lines for read-only preview notices
    safety/               deny-lists for packages and paths; clean_paths.rs guards
                          every folder the Clean tab may empty
    system/               command execution, timeouts, pkexec, Trash (trash.rs),
                          failure summaries (failure.rs)
    app_data/             source-neutral reviewed cleanup: identities/rules, fresh
                          ownership claims, bounded discovery, typed native actions,
                          selected item IDs and per-item outcomes; catalog/ holds
                          the reviewed known-apps list
    extracted_app.rs      verified extracted apps: reviewed layouts (layout.rs:
                          AppDirs in ~/.local/opt, Zed, Antigravity), ~/.local/bin
                          links into the root (links.rs); preview, no-follow
                          ownership/mount checks and Trash removal
    web_app/              Chromium-browser web app shortcuts: detection, dedicated
                          hicolor icons, verified Trash removal
    app_bundle/           read-only app folder recognition for Desktop rows and
                          bundled versions (package.json, app.asar, product-info.json)
    appimage/             Gear Lever-compatible AppImage install/update/uninstall:
                          ELF/.upd_info reading, bounded SquashFS listing and
                          reads (squashfs.rs), allowlisted launcher rewriting,
                          icon validation (icon.rs), staging and replacement
                          identity, stale staging sweep, managed discovery,
                          update checks, opt-in app data found by name
    snap_details/         read-only Snap revisions, snapshots and bounded data sizes
    package_details/      shared footprint DTOs, bounded measurement, and per-source inspection
    tool_managers/        uv/pipx/Cargo/npm/Bun receipts, rooted identity, update checks,
                          ownership validation, and shared preview/apply commands;
                          notes.rs scopes installation notes to update/uninstall
    package.rs            InstalledPackage plus source/scope enums
    export.rs             read-only installed apps export: CSV/JSON/text by extension
    clean/                Clean tab: rules.json (reviewed cache list), rules.rs
                          (XDG bases, wildcards), folder.rs (verified permanent
                          removal), snapshot.rs (reviewed entries), selection.rs
                          (mixed stores), trash.rs, flatpak.rs, native.rs (uv, pnpm, journal, APT
                          commands), processes.rs, report.rs (never cleaned)
    disk_usage/           read-only Disk tab scan: mountinfo filtering, parallel
                          allocated-size walk, directory arena, path categories
  theme.rs                palette and formatting helpers
  ui/                     screen state and composition
    app_view.rs           header, filters, virtualized list, inline detail, dialogs
    filters.rs            search, view toggle, selects, rescan
    row.rs / detail.rs    list row + inline detail panel
    detail_transition.rs  measured inline detail expansion and collapse
    package_details.rs    shared lazy type/path/size breakdown and loading rows
    package_detail_state.rs inspection cancellation, request identity and short cache
    dialog.rs             uninstall/update preview and confirmation
    windows.rs            window registry: main window and one installer per file
    installer.rs          standalone .deb/AppImage installer window
    install_preview.rs    installer app card
    operation_footer.rs   inline footer progress and dismissible results
    settings.rs           app information, project links, self-update confirmation
    export.rs             installed apps export through the system save dialog
    updater.rs            self-update notice and lifecycle
    title_bar.rs          client-side title bar
    resize_zones.rs       invisible window edge/corner bands that start resizing
    text_input.rs         search field
    widgets.rs            banners, empty/loading states
    disk/                 Disk tab: view.rs scan, zoom and selection state;
                          render.rs page and header; panel.rs focus card and
                          list; geometry.rs ring layout and hit testing;
                          motion.rs zoom and intro tweens; rings.rs painting
    clean/                Clean tab: view.rs scan, choices and apply; render.rs
                          list, header and confirmation; overview.rs scan summary
    package_list_model.rs scan replacement and stable-key list behavior
    operation_controller.rs per-window preview identity and apply request
    operation_gate.rs     process-wide apply/self-update exclusivity
assets/                   SVG icons (filter, refresh, window controls), title-bar
                          logo chip, app icon tile (scope-icon.svg, scope.png)
docs/                     GitHub Pages site
design/                   website design dossier and rules (design/CLAUDE.md)
```

## Module rules

- Feature logic lives in domain modules. `main.rs` and `app_view.rs` only compose and wire.
- `backend.rs` is a thin wrapper: look up state, delegate to `domain/scanner/` / `domain/operations/` / `domain/safety/`, return DTOs.
- Scans publish cached rows, fresh installed inventory, then final update results. Source inventory must not wait for update services. Enrich installed rows once, then patch update results by stable key. Failed update checks retain inventory and report unavailable state, including failures after partial results. Keep cache reads, serialization, and atomic writes off the UI thread; persist only complete, accepted scans in acceptance order. Preserve footprint inspections when only update state changes.
- Keep filtered row indices over the shared scan. Reuse the search index for update-only results. Failed inventory or enrichment workers retain the previous scan. Incomplete inventories must never replace the cache.
- A feature that fits no existing module gets a new small module instead of growing a file past a few hundred lines.
- Keep screens operational and app-like, never marketing pages.
- Uninstall/update previews use a modal. Applying and results appear at the bottom only while an operation is active or has a dismissible result, so browsing stays available; only one package operation may apply at a time across all windows. There is no idle footer. The app count appears in the search bar only, and Show all sits to its right in the filter bar.
- Keep routine source warnings behind the Scan warnings button next to Rescan. Show it only when a warning is available. A failed worker that stops the scan still shows a dismissible error. Dismiss individual warnings without changing package error details or safety checks. A changed warning or a new scan makes it available again. Dialogs retain their close buttons and required preview warnings. Running operations stay visible until they finish.
- Package applies and self-updates are mutually exclusive across every window through `ui/operation_gate.rs`. Rescan the main window, when it is open, after every package apply result from any window, including failures that may have changed the system; installer windows never scan. An installer that observes another window's apply prepares a fresh preview before offering Install. A closed result stream releases the operation and shows an error instead of leaving progress running. A window cannot close while its apply runs: its close button is inert and compositor close requests are refused.
- Uninstall uses one shared preview that lists only choices and unexpected effects: selectable app data, other APT packages removed/installed/upgraded, uninstall-scoped tool installation notes, and disclosures (`CleanupPlan.disclosures`). Disclosures cover systemd units an APT package ships or whose `ExecStart` runs a package file, the existing Snap data directories (`~/snap/<name>`, `/var/snap/<name>`) that `snap remove` deletes, shell startup lines and XDG autostart entries that still run a removed command, and running processes. Disclosures are informational and never block uninstall. Kept/unknown data and discovery diagnostics (`CleanupPlan.warnings`) stay in the plan, not the modal; that data is retained. Other app files that always leave with the app (package files, Snap revisions, AppImage launchers and icons) stay in the inline details and the backend plan, not the modal. The modal's action reads Uninstall. `OperationPlan.cleanup` is the authority; apply accepts only eligible opaque item IDs from that stored plan. Reviewed exclusive rule-based data may default selected; weak name associations, portable homes, mixed profiles, Flatpak `~/.var/app/<exact id>` data and Flatpak permissions require separate selection. User data is a bulk selection control; individual rows select exact stored items. Clearing the choices retains the data. Never authorize new discoveries during apply.
- Uninstall disclosures in `operations/uninstall_disclosures/` are read-only and bounded. Shell startup files (`~/.bashrc`, `~/.bash_profile`, `~/.bash_aliases`, `~/.profile`, `~/.zshrc`, `~/.zprofile`, `~/.zshenv`, `$XDG_CONFIG_HOME/fish/config.fish`) are read through symlinks (dotfile managers link them) as regular files up to 1 MiB, opened non-blocking, and never edited. The package's own commands (verified tool executables, APT files directly in bin directories, `/snap/bin/<name>[.<app>]`, the Flatpak export, the managed AppImage file) match only as whole command words on non-comment lines, and a name another PATH directory still provides is skipped. Check up to 256 entries in `$XDG_CONFIG_HOME/autostart` for regular `*.desktop` files up to 64 KiB. Skip hidden entries and match the Exec or TryExec program. Systemd detection reads dpkg file lists, prerm/postrm text and unit files in `/etc/systemd/system` (with `*.wants`/`*.requires` links) and `/lib`/`/usr/lib/systemd/system`; it never calls `systemctl`. A unit outside the file list counts as removed only when the package's scripts name it; otherwise the preview says it may remain. Snap's snapshot setting is root-only, so its line says Snap normally keeps a recovery snapshot.
- `domain/app_data/catalog/` is the reviewed known-apps list: browsers, code editors and AI coding apps, remote-desktop and VPN clients, other apps and tools, and home-folder names from xdg-ninja (MIT, credited in `THIRD-PARTY-NOTICES.md`). Each rule names lowercase aliases, the install types that write host folders (strict Snaps and Flatpaks never qualify), exact places under HOME or an XDG base with a data/cache/state kind, running commands, and a primary source or an observed install. Never take entries from GPL sources such as Mole. Reviewed caches may default selected for APT, AppImage and verified extracted apps; data from sensitive rules (browsers, mail, chat, editors, AI apps, remote access) always needs its own selection. A rule replaces the exact-name search unless it only adds places (xdg-ninja rules). A Snap the catalog knows gets no name search. Never list a vendor folder shared with a CLI, other channels or other apps (`~/.mozilla`, `~/.cursor`, `~/.gemini`, `~/.claude`, `~/.codex`, `BraveSoftware`) or project checkouts such as `~/.t3/worktrees`; list only the app's own subfolders. A path any other installed package's rule names is retained.
- `domain/app_data/` checks native inventories and hidden/visible launcher claims independently of list filters. Incomplete claims, changed HOME/XDG context and linked/foreign-owned/mounted data retain data. A known running writer blocks selected cleanup before uninstall. Disclose a running managed AppImage or snap even without data choices; Scope runs `snap remove` without `--terminate` and never blocks native removal for it. If Linux hides individual process metadata, record PID/start-time gaps in the preview and leave data unchecked; explicit selections acknowledge only those displayed gaps. New gaps, PID reuse, unbounded inspection or missing app identity require a new preview or retain data. Verify native APT/Snap/scoped Flatpak removal before cleanup; tools keep their rooted postchecks. Preserve structured item outcomes and warnings after rescan, including partial native failure. A successful uninstall result reads `<app> was uninstalled`; it lists only selected data that failed to move to Trash, never retained or unverified data.
- Verify app-data trees on blocking workers (500,000 descendants, eight seconds per walk, within the remaining discovery budget at preview). Owned nested sockets and FIFOs may move with a folder; devices and special top-level paths remain ineligible. Selected data moves through `system::trash::trash_checked`: private sibling staging, reviewed identity verification, no-overwrite moves, original-path Trash records, and restore or an explicit retained recovery path on failure. Never let temporary-directory teardown delete staged user data. Saved Flatpak permissions are a typed, separately selected current-user native action; they are not filesystem paths. Shared runtimes, package-manager caches and cloud/other-user data are not per-app cleanup targets.
- Extracted file removal also requires a process review bound to the stored installation. Its preview explicitly discloses that confirming Uninstall accepts the displayed individual process gaps for app files; fresh gaps and known running apps stop removal. Installation footprint inspection itself verifies ownership without requiring the app to be closed.
- Update confirmation uses the same compact layout for every source: package, current version, target version, and size, plus Flatpak scope when applicable. Path-based targets (AppImages, extracted apps, web app shortcuts) show the app name instead of the path in every confirmation, and an unmeasured size is omitted from uninstall confirmations. Source-specific paths, commands, resolution details, and effects stay in the backend plan rather than the update modal. Protection errors remain visible.
- Opening a .deb or AppImage shows only a compact installer window, never the main window or a scan; a running Scope opens one installer window per file (an already open file is brought forward). The card shows icon/name, file size, version, developer site, description, and Install, with placeholders while the preview is prepared. Use local metadata and HTTP(S) homepage links; missing metadata stays explicit or omitted; Debian descriptions are reflowed into paragraphs. Keep commands and internal paths in the backend plan. Show replacement notices, AppImage limitations, and additional APT installs/upgrades/removals. Scroll long content while keeping the footer visible. Installing shows a labelled progress bar from APT status lines or copy progress. Success offers Open app (when a visible launcher was found) and Open Scope; failures offer Try again (a fresh preview) and Open Scope. "Already installed" offers only Open Scope.
- Open app resolves the launcher only after a successful install: for .deb, a regular, non-symlinked, visible `*.desktop` that `dpkg-query -L` lists directly in `/usr/share/applications`, preferring the package's name; for AppImage, the plan's launcher. It runs `gio launch <absolute launcher>` only on click, with closed stdin and a timeout; Scope never runs `Exec` itself.
- The title-bar hamburger opens Settings with app/version information, project links, issue reporting, installed apps export, and an explicit update check. Self-updates from Settings or the update notice require confirmation before installation. Unsupported installations link to a download. Check failures show a retry action in Settings only. Available updates, installation progress and installation failures remain visible in the main window.
- Installed apps export is read-only. It writes rows that pass the list classification (all rows with Show all), ignoring search and source filters, to a path chosen in the system save dialog. The extension picks CSV (default), JSON or plain text. Records hold name, source, package ID, version, Flatpak scope and kind; path-based IDs keep only the file name. CSV cells defuse spreadsheet formulas. Write off the UI thread through a sibling temporary file.
- The brand mark is a single-colour pure red (`#e10600`) telescope with a white lens glint; `docs/scope-mark.svg` is its source of truth. `assets/scope-logo.svg` places it on a white disc for the title bar and site header, and `assets/scope-icon.svg` places it on a warm white tile for the installed app icon, README, favicon, and `assets/scope.png`. Public copy names the product "Scope for Linux" in titles, headings, metadata, and package descriptions; "Scope" alone is fine in running text.
- UI colors come from `theme.rs`: one matte red hue (OKLCH 29.48, chroma ≤ 0.145) plus neutrals tinted by it; the brand red `#e10600` is logo-only. Hover outlines and focus rings stay neutral (`border_hover`); red marks selection and filled actions. Primary and danger share the hue, so Uninstall also carries a Semibold label and trash icon. Kit-owned controls use `theme::init`; actions share the pill button in `ui/widgets.rs`. Keep source colors confined to app icons and source indicators, including the row's source dot.
- Package sources are exhaustive contracts: a `PackageSource` addition updates scanner registration, source availability/cache defaults, desktop ownership lookup, listing/filter/theme matches, safety, operation targets, probes, and update/uninstall handlers. Read-only sources must reject both operations in every route. All sources use the shared pill dropdown in `ui/filters.rs` and `ui/widgets.rs`. Its Others option groups Steam, Desktop, user tools, and JetBrains Toolbox apps; AppImage also retains its individual filter.
- Use bundled Work Sans for all UI text, including paths and commands. Regular, Medium, Semibold, and Bold fonts and their OFL license live in `assets/fonts/`; `theme::init` registers them. Breakdown labels are semibold, paths are quieter, and sizes align right. Confirmation metadata shares the breakdown's label width, row padding, and spacing tokens in `theme.rs`.
- List app names use Work Sans Medium. Row metadata lists version, size and source, leaving unknown fields out (a row with nothing known reads only its source); the Updates view shows `current → target`, omitting the raw target when a display version replaces the raw current version. Once inline details finish, the row size shows the same Removes estimate (`+` when partial) for that stable key and raw version, across rescans. Expanded removable rows show an estimated `Removes ~<size>` summary beside Uninstall, excluding retained, unverified, and informational items. Partial estimates carry `+`; unavailable measurements stay explicit. Omit the generic classic-Snap coverage note from the breakdown, while retaining actual inspection warnings and incomplete-size notes.
- Expanded details append source-neutral detected user data after the native footprint. Use User data for XDG configuration/profile roots, Cache for cache roots, and App state for state roots; never imply configuration folders contain only preferences. Data rows belong under Review until the fresh modal authorizes selection. Keep native removal and optional review byte totals separate, deduplicate overlapping/native paths, and share the compact label/path/size row with the modal. Preserve actual retained-path reasons in inline details; do not repeat per-row discovery explanations. Detected data rows replace the source's generic User data placeholder, and APT adds no user-data placeholder. Section headings render only above rows; size labels stay on one line.
- Every source uses the same inline details panel, immediate source-appropriate placeholders, streaming measurements, 30-second cache, and measured-height easing. Expired complete details stay visible during refresh. Request identity includes the stable package key and raw version; Flatpak user/system keys remain distinct. Share a two-inspection worker limit, preserve cancellation and reduced motion, and keep Snap uninstall previews on fresh complete inspection.
- Inspect only attributable installed footprints. APT measures dpkg-listed files individually, groups them by location, and marks conffiles removed by purge; never walk their shared parent directories or guess home-directory data. Flatpak resolves the deployment with the DTO's explicit scope, excludes shared runtimes, and lists existing current-user `~/.var/app/<id>` data under Review. The uninstall preview offers exactly `~/.var/app/<id>` (never `~/.var` or `~/.var/app`) unchecked for user and system installs, through the same identity, ownership, link, mount and running-app checks as other data; an install of the same ID in the other scope retains it. AppImage reports its file and existing exact `.home`/`.config` portable sidecars; for Scope/Gear Lever integrations the file, every launcher that runs it, and its `~/AppImages/.icons` entries are removed and the sidecars are kept; app data found by name is offered only in the uninstall preview. Desktop reports its launcher and, when the executable lies in a recognised app folder (Electron `resources/app.asar` or `resources/app`, `product-info.json`, AppDir, Chromium runtime, or a `bin`/`libexec`/`share/applications` bundle) under HOME or `/opt` and outside shared folders such as `~/.local/bin`, that folder measured with the shared bounds; otherwise its executable with "Size unknown", never a wrapper's few bytes. Verified extracted apps report the root, launcher set and `~/.local/bin` command links; web app shortcuts report the launcher and icons as removed and the site data as kept in the browser. Unverified local-source rows remain informational and cannot uninstall/update. Unattributable data stays explicitly unknown; no inspection launches apps, elevates privileges, or changes package-manager state.

- The Disk tab is read-only. It measures allocated size (`st_blocks`), counts hard links once, never follows symlinks, and skips virtual, network, FUSE and other-device mounts using `/proc/self/mountinfo` (Btrfs subvolumes of the same device stay in, because their `st_dev` differs). Header totals come from `statvfs`, never from summed folders. Unreadable folders stay explicit; scanning never elevates. Scans run off the UI thread, stream depth-limited snapshots, and stop on cancellation.
- Sort Disk snapshots outside the arena lock, compute category totals in the worker, and deliver only the latest snapshot. Preserve requested focus and selection paths through partial scans. Virtualize folder rows and use the walker's subtree sizes for ring layout.
- The Clean tab deletes permanently, and only from `domain/clean/rules.json`, Flatpak and Snap per-app cache folders, Trash, and the fixed commands in `clean/native.rs`. Everything else in `~/.cache` over 100 MiB, Docker, and older Snap revisions appear under Not cleaned with no action except opening the folder.
- Each clean rule names exact places under HOME or an XDG base (one `*` per component), direct children to keep, the programs that use it, whether it is ticked by default, its cost, and HTTPS primary sources for both the path and its disposability. Never take entries from GPL cleaners such as Mole or BleachBit. Add only entries whose path and disposability are both proven; a folder that merely exists on one machine is not proof. List only processes that own the cache, never interpreters, compilers or the desktop shell, which would block it forever. Tick a rule by default only when everything in it is rebuilt or downloaded again without loss. Trash starts selected and requires a permanent deletion warning in confirmation. Logs, APT downloads, unused runtimes and Flatpak/Snap app caches always start unticked. To add a rule, edit `rules.json`; tests reject overlaps, protected paths, missing sources and unreviewed commands.
- Clean plans use the generic `PlanStore` (same TTL and single use). A scan records each folder's device and inode; apply reopens it through real folders only, requires the same identity, refuses mounts, foreign owners and `safety/clean_paths.rs` matches, moves children into a private `.scope-clean-*` folder inside it, and deletes that without following links. The rule's folder itself stays. Trash deletes only the entries the scan reviewed. Running programs are checked at scan, confirmation and before each item; an unreadable process list blocks items that name programs.
- Sandbox cleanup requires a known installed ID and a reviewed Gecko cache2 location. Keep unrecognized children, nested directories inside entry stores, and all other sandbox caches. Never authorize removal from a cache root by exclusion.
- Bind file removal to the reviewed names and descendant metadata. Skip changes, preserve interrupted staging and report inspection failures. Keep mixed stores opt-in. Require npx receipts, exact Chromium cache leaves or stale incomplete downloads with a matching Hugging Face lock. Never delete a whole model hub, pnpm store, npm root or browser profile.
- Clean sizes count allocated blocks, and hard-linked files only when every link is inside the folder, so shared uv and Bun files are never promised as freed. Tool-pruned caches read `Up to`, and results report measured differences.

## GPUI notes

- Run `cargo run`. Linux needs GPUI's system deps; notably `libfontconfig1-dev` for font discovery and `libxkbcommon-x11-dev`, because GPUI links `-lxkbcommon-x11` on Linux even in Wayland-only builds.
- Depend on `gpui-kit` alone (it brings the pinned `gpui-pre` snapshot); never list `gpui` separately. Import UI types via `use gpui_kit::*` / `gpui_kit::prelude::*`. Call `gpui_kit::init` once at startup for the theme; open every window (main and installers, through `ui/windows.rs`) with plain `cx.open_window` (no Base `Root`) to stay borderless — kit's `Root` draws a 1px `WindowBorder` frame on Linux. Overlay components (dropdowns, popovers, toasts) need `Root` and are out until the frame question is revisited.
- The crate pins `[lints]` in its `Cargo.toml` (`unsafe_code = "forbid"`, deny `dbg_macro`/`todo`/`unimplemented`).

## Product rules

Scanner and list filters are deliberate product choices:

- The default list shows user-relevant apps and tools, not OS internals; `Show all` is the explicit inventory override.
- APT includes manually installed packages (`apt-mark showmanual`) and installed packages that own visible app-menu launchers, including automatically installed desktop apps. Reuse the scan's desktop index and resolve exact launcher ownership through dpkg. Keep automatic-install provenance in cached rows and show one short dependency warning in their uninstall confirmation. Automatically installed GUI apps remain visible even when protected; protected actions stay blocked. Libraries, development-library packages, metapackages, service-only packages, CLI-only admin/database components, and unclassified packages stay hidden unless Show all is enabled.
- Preserve dpkg's `${binary:Package}` identity across inventory, commands and ownership claims. Match bare APT names only to native or architecture-independent packages. Use `LC_ALL=C` for machine-parsed APT output and share one dpkg file-list cache per scan. Split oversized manual inventory queries into smaller batches and publish only after all batches succeed.
- The main list omits protected APT/Snap packages except automatically installed APT apps with visible GUI launchers. Detected AppImages and user-local desktop apps remain visible; uninstall is enabled only for AppImages integrated into `~/AppImages` by Scope or Gear Lever. Safety checks still run independently at preview and apply time.
- The filter bar's `Show all` toggle bypasses app/tool classification and reveals every row returned by package scanners plus discovered user-local desktop apps. It never bypasses `safety/`; protected rows have a disabled uninstall action. APT includes manual packages and installed owners of visible desktop launchers; Snap/Flatpak runtimes remain excluded at scan time.
- Snap hides runtimes and bases (`core*`, `snapd`, `bare`, `gtk-*`, `gnome-*`, `*-gtk3`). A matching visible `.desktop` entry classifies a snap as GUI/CLI according to its `Terminal` flag; a `/snap/bin/<snap-name>` command can classify it as CLI.
- Flatpak scans user and system as separate installs. Keys are `flatpak:user:<id>` and `flatpak:system:<id>`, and the DTO's `install_scope` is the single source of truth for which scope every later command uses. Never re-guess scope at preview or apply time.
- Missing Flatpak scope is an error at preview, probe, and apply. Never default it to system scope.
- uv, pipx, Cargo, npm, and Bun scans represent whole tool installations, not one row per exposed command. Stable keys include source, root hash, and manager package/environment name. Capture an absolute manager executable and explicit roots/environment in `ToolInstallation`; retain proxy basenames for Cargo and mise. Preview and apply use that context, not a fresh PATH or root guess. Manage only verified user-owned roots inside HOME, without pkexec.
- npm and Bun scan only global installations for the currently selected manager, never project dependencies or a home-directory local `node_modules`. npm uses native global JSON inventory and its explicit prefix; Bun reads the configured global manifest and installed package manifests, never `bun pm ls -g`. Record npm's Node runtime and Bun's global package/bin directories. Scoped package names have source-specific validation; executable names remain strict. Reject conflicting/missing launchers, linked package directories, system-owned roots, and manager packages. Registry update checks use native npm `outdated` JSON and Bun `info <name>@<requirement> version --json`; preserve Bun constraints and trust, while recording native npm global range loss in installation notes. Detected Git/local/alias sources have unavailable registry updates. Revalidate global roots, runtime, settings, shared receipts, installed versions, and command ownership before apply. Inspect only the package's own directory; shared dependencies and caches stay unattributed.
- uv scans persistent tool receipts, excluding uvx caches and project environments. Update checks use read-only `uv pip compile --no-build` with stored requirements, constraints, overrides, and options; apply uses native `uv tool upgrade`, preserving installation constraints. An unavailable resolution is not an up-to-date result.
- pipx scans JSON metadata and retains suffixed environment identities and pip options. Updates upgrade the main package without requesting injected-package upgrades; dependency resolution and shared packaging maintenance still follow pipx behavior. Installation notes record version-constraint removal; uninstall previews list injected packages removed with the environment. Explicit pins block updates, not uninstall.
- Cargo scans tracked binary crates, cross-checking `.crates2.json` build settings against `.crates.toml` ownership. Never infer installs from `cargo --list` or update them with `cargo update`. Rebuilds retain origin, version range, selected binaries, features, profile, and target, and never force overwrite. Git revisions are included in raw `version`, with the package release in `display_version`, so unchanged release labels still invalidate stale plans and details. Update discovery supports crates.io and tracked Git branches; fixed revisions remain fixed.
- Git/local Python sources, local Cargo sources, and custom Cargo registries have explicit unavailable-update notes until their release checks are supported. Incomplete/untracked receipts and global pipx installs are not managed. Keep failed/unknown update checks distinct from up to date; bound source update checks to 30 seconds with two query workers. Re-probe after tool operations before reporting a changed version.
- Tool inspection measures dedicated uv/pipx environments, npm/Bun package directories, or individually owned Cargo binaries. Tool measurements stream partial byte totals with a 15-second/250,000-entry bound, share the two-inspection worker limit, and retain cancellation. Commands already counted in a package/environment show Included above; retained shared data shows Not measured; unattributable dependencies and personal data show Unattributed. Actual read failures show Unavailable. Keep hard-linked storage caveats explicit and retain partial `+` estimates. Never walk shared bin directories, caches, interpreters, toolchains, or guessed personal data. Verify exposed command ownership, reject conflicting/symlinked environments, and deduplicate every owned launcher by executable path. Tool uninstall plans keep the rooted command and removal effects, and the preview shows installation notes; sensitive pip options are redacted. Each `ToolNote` applies to update, uninstall or both, and previews show only the notes for their operation; cached plain-string notes load as both.
- The optional `appimage::live_tests` tests install, update, and remove a real AppImage only when HOME is a temporary directory.
- The optional `tool_managers::live_tests::disposable` tests install, update, and remove fixtures only in private temporary roots. Ordinary `cargo test` remains hermetic. User tool updates have a 30-minute command timeout; timeout stops the operation's unprivileged build process group.
- AppImage scans `/opt`, `/usr/local/bin`, `~/Applications`, `~/apps`, `~/AppImages`, `~/Downloads`, `~/.local/bin` for ELF+`AI` magic files. A managed installation requires a user-owned regular type 2 file directly in a non-symlinked `~/AppImages` and a user-owned application launcher whose parsed `Exec` directly names it and that has no repeated groups or keys. An optional `TryExec` must agree; apps such as ZCode can rewrite launchers and drop it. Preserve Gear Lever interoperability. `safety::check_appimage` allows only direct, visible children of `~/AppImages` (never the running `$APPIMAGE`); `check_target` requires the scanned `AppImageInstallation`. Preview and apply re-run `managed::verify`: file identity, direct launcher targets, ownership, and the complete launcher/icon set. Changed sets require a rescan. Symlinked launchers and icon directories are excluded. Everything else stays discovery-only.
- Installed AppImage versions prefer the bundled root launcher's `X-AppImage-Version`, then the installed launcher and filename. `appimage::metadata` reads with `unsquashfs -cat`, two workers, a five-second per-file timeout, a 30-second scan budget, and bounded output. Cache successful reads only while file size and mtime agree. Reject ambiguous root launchers when reading installed versions. Never execute an AppImage to obtain metadata or substitute a digest or update tag for its installed version.
- Opening a `.deb` with Scope previews an APT install in an installer window. `operations::deb_install` reads metadata with `dpkg-deb`, accepts native/all and dpkg foreign architectures (foreign packages use `name:arch`), rejects protected targets, reinstalls and downgrades, and copies and hashes the archive once (O_NOFOLLOW, regular files only, off the async executor) into a private copy held for its plan ID (plan TTL, single-use, replaced by a newer preview of the same file; it falls back to `$XDG_CACHE_HOME/scope` when the temp dir lacks space; directory 0711, file 0444 so APT's sandbox can read it). Revalidation never copies; apply re-hashes the private copy against the plan digest, rechecks installed state, and requires the same `LC_ALL=C` APT simulation including action versions; reject protected indirect removals or upgrades. Install with `pkexec env DEBIAN_FRONTEND=noninteractive apt-get -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold -o DPkg::Lock::Timeout=300 -o APT::Status-Fd=1 install -y [--no-remove] -- <verified private copy>` (`--no-remove` when the simulation removes nothing), retain the original, verify the installed version, and rescan. Unmet dependencies name the missing packages; failure summaries prefer `E:`/`dpkg: error` lines. The package becomes a normal manually installed APT row. Updates use configured APT repositories or repositories the package itself sets up; Scope adds no repository or signing key and promises no updates for repository-less packages.
- Opening an AppImage with Scope (`MimeType=application/vnd.appimage;application/x-iso9660-appimage;`, `Exec=… %f`) previews an install: never execute the file; read the ELF runtime for `.upd_info` and the SquashFS offset (`hsqs` required; DwarFS and unknown payloads are rejected with a clear message), list the image once with a bounded `unsquashfs -lln`, resolve in-image symlinks over that listing (bounded hops, no absolute targets, never above the root), and read only the chosen launcher and icon with size-bounded `unsquashfs -cat`; nothing is extracted to disk. Prefer root launchers (AppRun target, then file name), then `usr/share/applications`. Reject repeated launcher keys/groups. Icons must be PNG ≤ 2048×2048 or self-contained SVG ≤ 1 MiB. Type 1 and wrong-architecture AppImages are rejected. Preview hashes SHA-256 once. Apply renames the opened file into a private `.scope-install-*` directory in `~/AppImages` when on the same filesystem (otherwise copies and hashes in one pass), verifies the preview SHA-256 in that single read, reads metadata from the staged copy, chmods through the open handle, and seeds the update-check digest cache. It names the file Gear Lever's way (`<lowercased_name>.appimage`, then `_<version>`/`_<n>`) and writes `~/AppImages/.icons/<stem>.<ext>` and `<applications>/<stem>.desktop` from an allowlist of bundled keys (Name/GenericName/Comment/Keywords with locales, Categories, MimeType, StartupWMClass, StartupNotify, Terminal, and the action groups `Actions` lists) with Scope's own `TryExec`, a quoted `Exec` prefixed by `env DESKTOPINTEGRATION=1`, `Icon`, action `Exec`s, `X-AppImage-Version`, and `X-AppImage-Name`. A failed install returns a moved original; a copied original goes to Trash only if its device/inode/size/mtime/owner match the preview, and failure is a warning. An integrated app is replaced in place only when it shares embedded update information, or the same name plus the same `StartupWMClass` or bundled launcher file name, keeping its launcher's environment and arguments; otherwise it installs side by side. Clear numeric downgrades are blocked and the replaced file goes to Trash; an identical file is reported as already installed. Install notes warn about `libfuse2t64` only for dynamic runtimes (`fusermount3`/`/dev/fuse` for static ones), and that Electron apps with `chrome-sandbox` may not start while Ubuntu restricts unprivileged user namespaces; Scope never adds `--no-sandbox`. Install preview sweeps day-old Scope staging entries in `~/AppImages`, `.icons` and the applications directory, moving backups and moved originals to Trash.
- Fresh AppImage installs preserve the bundled launcher's environment as well as its arguments, escaped per the desktop-entry specification. Stage the icon, launcher, and hashed executable before committing; commit the executable last and restore completed replacements if a commit fails. Keep originals in private backups until success, and retain a backup with an explicit recovery path if rollback fails. Never overwrite an unrelated icon on a fresh install.
- AppImage updates use only embedded update information (no user-entered sources): `gh-releases-zsync` and HTTPS `zsync`. Scans check with two workers in a 30-second budget, comparing the installed file's digest with the zsync SHA-1 or GitHub asset SHA-256. A release without a digest, unsupported transports (`pling`), and non-HTTPS URLs are unavailable checks, never up to date. Apply downloads over HTTPS into a hidden `~/AppImages/.scope-update-*` directory, requires the published digest, and replaces the file atomically.
- AppImage data discovery contributes to the shared uninstall preview through `domain/app_data/`. Exact legacy application IDs use reviewed rules; exact name/launcher associations and portable `.home`/`.config` sidecars require separate review. Shared/generic folders and other claimants are retained. Fresh ownership and reviewed filesystem identity, rather than a fresh filename match alone, authorize apply. Inline footprint details never authorize cleanup.
- Visible launchers in the user's applications directory that no APT/Snap/Flatpak/AppImage scanner owns appear as `Desktop` apps. They remain discovery-only unless the scan captured a verified extracted app or a browser web app shortcut. A verified extracted app matches a reviewed layout in `extracted_app/layout.rs`: a dedicated AppDir directly under `~/.local/opt` (regular AppRun, usr tree, root launcher naming the app), Zed in `~/.local/zed<channel>.app` (launcher runs `bin/zed`; `libexec/zed-editor` and `share/applications/<app id>.desktop` naming the app, as Zed's install script writes them), or Antigravity in `~/.local/share/Antigravity` (launcher runs `antigravity` or `antigravity-bin`; an ELF binary and `resources/app.asar` whose `package.json` names Antigravity). Every layout also needs a user-owned root on the home filesystem without links into other trees, mounts or foreign files, and a complete direct launcher set. Owned links directly in `~/.local/bin` whose absolute, literal target lies inside the root leave with it; scripts, relative links and other links stay. That explicit extracted target can uninstall through Trash, but never update. Desktop versions come from `X-AppImage-Version` or bounded bundled metadata (`resources/app/package.json`, the `package.json` inside `resources/app.asar`, `product-info.json`); Zed bundles none, so its version stays blank. Scanning never launches it. APT package file lists associate `.desktop` launchers and icons with package IDs when their names differ.
- A web app shortcut is an owned regular launcher directly in the user's applications directory whose Exec passes `--app-id=<32 letters a–p>` or `--app=<http(s) URL>` to a known Chromium-based browser program (Chrome, Chromium, Brave, Edge, Vivaldi, Opera, Thorium, Helium, or their Flatpak IDs), or, for an unknown program, follows the `crx_<id>` / `<browser>-<id>-<profile>.desktop` convention. Its source label reads `Web app · <browser>` (or `Web app`). Uninstall moves only the launcher and its dedicated icons to Trash through `trash_checked`: owned regular `<Icon>.{png,svg,xpm}` files in the user's hicolor `*/apps` folders, where the icon name contains the app ID (or equals the launcher name for `--app=`) and no other launcher uses it. Preview and apply rediscover the shortcut and require identical file identities. The modal discloses that the browser still lists the web app; there is no app-data cleanup and never an update.
- Steam reads installed manifests from native Steam aliases/XDG roots and Flatpak Steam roots, including every reachable `libraryfolders.vdf` library. It uses binary `appinfo` `common.type`: `game`/`demo` are `Game`, `application` is `Gui`, and `tool` or missing/unknown metadata stays out of the default list until **Show all**. Exact Steam desktop launchers are owned by Steam to prevent duplicate Desktop rows. Steam derives update state locally from a valid, nonzero numeric manifest `StateFlags`: `UpdateRequired` is mask `0x2` (decimal 2, bit offset 1); with that mask, paused takes precedence, then running, downloading, staging, or committing means in progress, while started alone remains pending. Missing, malformed, or zero flags are `Unknown`; valid flags without `UpdateRequired` are `NoUpdateRecorded`, not confirmation that a game is up to date. Do not infer a target build or fabricate `update_version`. `steam_update_status` must retain its serde default so cached packages without that field remain unknown. It refreshes only on a normal scan or rescan and never checks Steam online. Steam details use the shared inline panel, with informational unknown game-file and user-data sizes; Scope does not inspect Steam footprints. Steam remains read-only: Scope never updates or uninstalls it, and **Open in Steam** opens `steam://nav/games/details/<appid>`.
- JetBrains Toolbox discovers IDEs read-only from bounded `product-info.json` and channel metadata under XDG and HOME defaults, including legacy and custom roots. Stable keys use canonical installation roots; raw versions include release and build while display versions use the release. Exact installation executable paths own matching desktop launchers, preventing duplicate Desktop rows. Toolbox is filtered under Others; every operation gate rejects it. **Open Toolbox** resolves a valid installed `jetbrains-toolbox.desktop` manager launcher in the user/system XDG applications directories and invokes `gio launch` with its absolute desktop-file path only after the explicit row click. Scanning never launches Toolbox; launch failures surface through the app error banner, and no elevation or mutation occurs. Inline details report unknown IDE files and user data without measurement.

Enrichment is a layer on top of package data, not a replacement: visible `.desktop` entries supply display names, categories, and icons for GUI apps. CLI tools use a source-colored initials icon; packages with no reliable app/tool classification stay out of the main list.

Flatpak apps that report no version display their branch through `display_version`. A missing version (including AppImage's raw `unknown` placeholder, kept for revalidation) is left out of rows and reads Unknown in confirmations.

Snap version labels may use `display_version` from installed app metadata. VS Code reads a bounded `package.json` from the exact scanned revision, falling back to Snap's version when unavailable. Keep `version` unchanged for operation plans, probes, and revalidation; never launch apps to discover their version or invent release numbers for Git-based Snap versions.

Snap update candidates use the `Version` column from `snap refresh --list`, while the installed `version` remains unchanged.

Commands that previews display and apply runs:

| Source | Uninstall | Update |
| --- | --- | --- |
| APT | `pkexec env DEBIAN_FRONTEND=noninteractive apt-get -o APT::Get::AutomaticRemove=false -o DPkg::Lock::Timeout=300 purge -y -- <pkg>` | `pkexec env DEBIAN_FRONTEND=noninteractive apt -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold -o DPkg::Lock::Timeout=300 install -y <pkg>` |
| Snap | `pkexec snap remove <pkg>` | `pkexec snap refresh <pkg>` |
| Flatpak user | `flatpak uninstall -y --user <id>` | `flatpak update -y --user <id>` |
| Flatpak system | `pkexec flatpak uninstall -y --system <id>` | `pkexec flatpak update -y --system <id>` |
| uv tool | `uv tool uninstall <pkg>` in the recorded tool/bin roots | `uv tool upgrade <pkg>` in those roots |
| pipx user | `pipx uninstall <environment>` in the recorded home/bin/man roots | `pipx upgrade <environment>` with recorded pip options |
| Cargo user | `cargo uninstall --root <root> <pkg>` | `cargo install --root <root>` with the original source and build settings |
| npm global user | `npm uninstall --global --prefix <prefix> <pkg>` with the recorded Node runtime | `npm update --global --prefix <prefix> <pkg>` |
| Bun global user | `bun remove --global <pkg>` in the recorded global/bin roots | `bun update --global <pkg>` in those roots |
| AppImage in `~/AppImages` (Scope/Gear Lever) | Trash the AppImage, launchers, icons and selected reviewed app data | `curl -fSL --proto =https <published URL>`, verify digest, replace in place |
| Verified extracted app (AppDir in `~/.local/opt`, Zed, Antigravity) | Trash the verified root, launchers, `~/.local/bin` links into the root and selected reviewed app data | none |
| Browser web app shortcut | Trash the launcher and its dedicated hicolor icons | none — the browser updates it |
| AppImage elsewhere | none — discovery only | none — discovery only |
| Steam | none — read-only | none — use Open in Steam |
| JetBrains Toolbox | none — read-only | none — Open Toolbox launches the manager only on click |

Commands the Clean tab runs (other entries are deleted as files):

| Item | Command |
| --- | --- |
| uv cache | `uv cache prune --cache-dir <reviewed root> --no-config` |
| pnpm store | `pnpm store path` and `pnpm store prune` with `--store-dir <reviewed root>` and isolated configuration |
| System logs | `pkexec journalctl --vacuum-time=2weeks` |
| APT downloads | `pkexec apt-get -o Dir::Cache::archives=/var/cache/apt/archives/ clean` |
| Unused Flatpak runtimes | Verify user refs and commits with libflatpak before `flatpak uninstall --user --runtime --no-related --noninteractive -y <reviewed refs>` |

Snap removal details use compact type/path/size rows grouped by removal effect inside the expanded app row. Removed rows have no tick marks or "Ready to remove" heading. Inline details ease their measured height when opening and closing, including after lazy Snap inspection finishes, and respect reduced-motion settings. Other markers describe effects and are not file-selection controls. Snap details have no size-column header or empty heading row. Confirmation metadata and Snap details share label-column widths, row padding, and spacing, without per-row dividers. Omit the empty recovery-snapshot message and the generic backup and size footnotes; keep inspection warnings and incomplete-size notes. Snap removal details are informational. Load them lazily from the local snapd API, measure only managed data directories with bounded workers, and refresh them at uninstall preview. Show incomplete or unavailable sizes explicitly. Never sum them into guaranteed freed space, treat paths as deletion targets, or enable purge/snapshot deletion. Normal `snap remove` may create a recovery snapshot; existing snapshots remain.

Icon contract: icons load only from `scope-icon://localhost/<path>` URLs produced by `icons::icon_url`, decoded by `backend::icon_path` into on-disk paths GPUI renders directly. When a theme has no app-context icon, resolution falls back to Categories-context artwork and then a `<name>-symbolic` SVG (theme chain, hicolor, Adwaita); rows tint `-symbolic` SVGs with the neutral text colour. Icon resolution belongs to each scan's desktop index: cache theme metadata, positive and negative lookups, and app-private prefixes only for that scan. Deduplicate search roots while preserving precedence. A new scan must observe installed, removed, and changed icons and theme metadata. Desktop discovery respects locale fallback, executable permissions, hidden overrides, and bounded traversal; matching reuses scan-local ownership and executable indexes.

## Safety

Always:

- Refuse effective UID 0 before single-instance startup.
- Preview first for every destructive action. Preview builds an `OperationPlan`; apply accepts only a `plan_id` from `PlanStore` (5-minute TTL, single-use).
- Revalidate before executing (`operations::probe` plus the operation's `revalidate`): package present, version unchanged for updates, deny-list still clear. Fail closed when state cannot be verified.
- Command timeouts cover process exit and output collection. Keep the dedicated process-group identity until both finish, so timeout cleanup also stops descendants after their parent exits.
- Scope cannot signal elevated commands: on timeout, report failure but keep draining their output until EOF so APT/dpkg never die of SIGPIPE.
- Reject truncated or unreadable command output before parsing inventory, ownership or transactions.
- Background commands use closed stdin so inherited terminal job control cannot stop package operations. Authentication stays with Polkit.
- Simulate every APT transaction with `LC_ALL=C`, reject indirect protected removals and purges, store its fingerprint in the plan, and require the same simulation immediately before apply. For any simulated removal or purge, verify the passwd login shell’s dpkg owners and reject their removal, including indirect removal. Repeat on re-simulation; upgrades alone need no shell lookup. Normal APT uninstall purges package configuration with autoremove disabled; personal data is handled only by the separately reviewed cleanup plan. Include `Purg` actions in protection checks and transaction fingerprints.
- Escalate with `pkexec` through `system::run_elevated`. Scope never handles passwords.
- Delete files through Trash, except the reviewed caches and Trash entries the Clean tab confirms (`gio trash`, manual `~/.local/share/Trash` fallback). Manual Trash records use local time. Require real user-owned, non-world-writable Trash, files and info directories; create them with mode 0700.
- Install self-updates only after verifying a minisign-signed SHA-256 manifest. Keep downloads in a private temporary directory.

Never:

- Pass frontend-provided strings to `sh -c` or any shell. Typed `Command` argv only.
- Edit dpkg/apt databases directly. Always go through package-manager commands.
- Bypass `safety/`. The deny-list runs at preview and again at revalidation.
- Remove or update a package the deny-list protects (critical APT packages (including Ubuntu desktop metapackages and the Ubuntu session), kernel images, `lib*` heuristics, Snap runtimes, AppImage paths outside `~/AppImages`).

Ask first:

- Any broad privileged command, arbitrary file deletion, or capability outside the phase fence below.

## Phase fence

Done: unified package view, uninstall (preview + apply, all sources), update (preview + apply for APT/Snap/Flatpak, verified user uv/pipx/Cargo/npm/Bun installs, and Scope/Gear Lever AppImages), AppImage and .deb install from an opened file, self-updater.

The read-only Disk tab is in progress: a scan of HOME and the root filesystem drawn as rings, with Open folder and Open in Apps. It never deletes or moves data.

The Clean tab is in progress: preview-first permanent cleaning of the reviewed list described above. Do not extend it to unlisted folders, project build output, Docker, Snap revisions, or pattern-based discovery.

Do not build purge, leftover removal, or status dashboards. Exceptions are normal per-app APT uninstall using purge, verified per-app cleanup through the shared uninstall preview, verified extracted-app removal, and web app shortcut removal. Snap purge, snapshot deletion, orphan dependency cleanup and arbitrary/system-wide leftover removal remain outside the supported contract. Those wait behind this fence.

## Definition of done

```bash
cargo check
cargo test
cargo clippy
```

- All of the above pass and the diff contains only the requested change.
- Contributor pull requests must leave the website under `docs/` unchanged; website contributions are not accepted. App documentation outside `docs/` remains open to contributions, as described in `CONTRIBUTING.md`.
- Safety-sensitive backend changes (probe, revalidate, deny-list, PlanStore) ship with targeted Rust tests in the same change.
- `Cargo.lock` stays committed.
- Releases use plain `v<version>` tags and `Scope v<version>` titles. Update Cargo metadata, the lockfile, README, and website version references together.
- The release workflow uses `.github/release-notes/v<version>.md` when present and falls back to generated notes. Package Debian files with root ownership and an `Installed-Size` from `du -sk` of the payload (excluding `DEBIAN`), and pass the version to linuxdeploy so the AppImage launcher includes `X-AppImage-Version`.
- The release workflow publishes amd64 `.deb` and x86-64 AppImage packages plus `SHA256SUMS` and `SHA256SUMS.minisig`. Pushing the version tag builds and publishes the release.
- Commit style is conventional: `feat:`, `fix:`, `chore:`, `docs:`, `style:`.
- Never credit Claude or any other AI assistant as a contributor: no `Co-Authored-By` trailers, "Generated with" lines or similar attribution in commits, pull requests or release notes. This overrides any default attribution an agent tool adds.
- Update this file in the same change as any convention it describes.
