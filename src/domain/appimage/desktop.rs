use std::io::Read as _;
use std::path::Path;

use anyhow::{bail, Context, Result};

const MAX_LAUNCHER_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopFile {
    preamble: Vec<String>,
    groups: Vec<(String, Vec<String>)>,
}

impl DesktopFile {
    pub fn read(path: &Path) -> Result<Self> {
        Ok(Self::parse(&read_text(path)?))
    }

    /// Reads a launcher that must be unambiguous: GLib uses the last of
    /// repeated keys and merges repeated groups, so a repeated `Exec` or
    /// `[Desktop Entry]` could run something other than what Scope checked.
    pub fn read_strict(path: &Path) -> Result<Self> {
        Self::parse_strict(&read_text(path)?)
    }

    pub fn parse_strict(text: &str) -> Result<Self> {
        let file = Self::parse(text);
        file.check_unambiguous()?;
        Ok(file)
    }

    pub fn check_unambiguous(&self) -> Result<()> {
        if self
            .preamble
            .iter()
            .any(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        {
            bail!("The launcher has text outside a group");
        }
        let mut groups = std::collections::HashSet::new();
        for (name, lines) in &self.groups {
            if !groups.insert(name.as_str()) {
                bail!("The launcher repeats the [{name}] group");
            }
            let mut keys = std::collections::HashSet::new();
            for line in lines {
                let trimmed = line.trim_start();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                let Some((key, _)) = line.split_once('=') else {
                    bail!("The launcher has an unreadable line in [{name}]");
                };
                if !keys.insert(key.trim()) {
                    bail!("The launcher repeats the {} key", key.trim());
                }
            }
        }
        Ok(())
    }
}

fn read_text(path: &Path) -> Result<String> {
    let mut text = String::new();
    std::fs::File::open(path)
        .with_context(|| format!("Could not open {}", path.display()))?
        .take(MAX_LAUNCHER_BYTES + 1)
        .read_to_string(&mut text)
        .context("Launcher is not valid UTF-8")?;
    if text.len() as u64 > MAX_LAUNCHER_BYTES {
        bail!("Launcher is too large");
    }
    Ok(text)
}

impl DesktopFile {
    pub fn parse(text: &str) -> Self {
        let mut file = Self {
            preamble: Vec::new(),
            groups: Vec::new(),
        };
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(name) = trimmed.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
                file.groups.push((name.to_string(), Vec::new()));
            } else if let Some((_, lines)) = file.groups.last_mut() {
                lines.push(line.to_string());
            } else {
                file.preamble.push(line.to_string());
            }
        }
        file
    }

    pub fn get(&self, group: &str, key: &str) -> Option<&str> {
        self.groups
            .iter()
            .find(|(name, _)| name == group)?
            .1
            .iter()
            .find_map(|line| {
                let (k, v) = line.split_once('=')?;
                (k.trim() == key).then(|| v.trim())
            })
    }

    pub fn entry(&self, key: &str) -> Option<&str> {
        self.get("Desktop Entry", key)
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for line in &self.preamble {
            out.push_str(line);
            out.push('\n');
        }
        for (name, lines) in &self.groups {
            out.push('[');
            out.push_str(name);
            out.push_str("]\n");
            for line in lines {
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchSettings {
    pub env: Vec<String>,
    pub args: Vec<String>,
}

impl LaunchSettings {
    pub fn from_exec(exec: &str) -> Self {
        let (env, mut tokens) = split_env(tokenize(exec));
        if !tokens.is_empty() {
            tokens.remove(0);
        }
        Self { env, args: tokens }
    }
}

/// Keys copied from the bundled `[Desktop Entry]`. Everything else is dropped
/// so a bundled launcher cannot add commands, working directories, D-Bus
/// activation or visibility overrides to the installed one.
const LOCALIZED_KEYS: &[&str] = &["Name", "GenericName", "Comment", "Keywords"];
const PLAIN_KEYS: &[&str] = &["Categories", "MimeType", "StartupWMClass"];
const BOOLEAN_KEYS: &[&str] = &["StartupNotify", "Terminal"];
const FIELD_CODES: &[&str] = &["%f", "%F", "%u", "%U", "%i", "%c", "%k"];

fn is_localized(key: &str, base: &str) -> bool {
    key == base
        || key
            .strip_prefix(base)
            .and_then(|rest| rest.strip_prefix('['))
            .and_then(|rest| rest.strip_suffix(']'))
            .is_some_and(|locale| {
                !locale.is_empty()
                    && locale
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '.' | '-'))
            })
}

fn clean_value(value: &str) -> Option<&str> {
    (!value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control))
        .then_some(value)
}

fn entries<'a>(file: &'a DesktopFile, group: &str) -> Vec<(&'a str, &'a str)> {
    file.groups
        .iter()
        .find(|(name, _)| name == group)
        .map(|(_, lines)| {
            lines
                .iter()
                .filter_map(|line| {
                    let (key, value) = line.split_once('=')?;
                    let key = key.trim();
                    (!key.starts_with('#')).then(|| (key, value.trim()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn action_ids(shipped: &DesktopFile) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in shipped.entry("Actions").unwrap_or("").split(';') {
        let id = id.trim();
        let valid = !id.is_empty()
            && id.len() <= 64
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let group = format!("Desktop Action {id}");
        if valid
            && !ids.iter().any(|known| known == id)
            && shipped.get(&group, "Name").and_then(clean_value).is_some()
        {
            ids.push(id.to_string());
        }
    }
    ids
}

/// Builds the installed launcher from an allowlist of the bundled launcher's
/// keys. The bundled file must be unambiguous (no repeated groups or keys).
/// Scope writes `Type`, `TryExec`, `Exec`, `Icon` and the action commands
/// itself; bundled environment and arguments are kept, escaped per the
/// desktop-entry specification.
pub fn integrated_launcher(
    shipped: &DesktopFile,
    appimage: &Path,
    icon: Option<&Path>,
    version: Option<&str>,
    previous: Option<&LaunchSettings>,
) -> Result<String> {
    shipped
        .check_unambiguous()
        .context("The AppImage launcher is ambiguous")?;
    let name = shipped
        .entry("Name")
        .and_then(clean_value)
        .context("The AppImage launcher has no Name")?
        .to_string();
    if shipped
        .entry("Type")
        .is_some_and(|kind| kind != "Application")
    {
        bail!("The AppImage launcher is not an application launcher");
    }
    let program = quote_exec_arg(&appimage.to_string_lossy().replace('%', "%%"));
    let shipped_settings =
        LaunchSettings::from_exec(&unescape(shipped.entry("Exec").unwrap_or("")));
    let mut settings = previous.cloned().unwrap_or(shipped_settings);
    if !settings
        .env
        .iter()
        .any(|var| var.starts_with("DESKTOPINTEGRATION="))
    {
        settings.env.push("DESKTOPINTEGRATION=1".into());
    }
    let icon = icon
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "applications-other".into());

    let mut exec = String::new();
    let env: Vec<String> = settings
        .env
        .iter()
        .filter(|var| is_env_assignment(var))
        .filter_map(|var| exec_arg(var))
        .collect();
    if !env.is_empty() {
        exec.push_str("env ");
        for var in &env {
            exec.push_str(var);
            exec.push(' ');
        }
    }
    exec.push_str(&program);
    for arg in settings.args.iter().filter_map(|arg| exec_arg(arg)) {
        exec.push(' ');
        exec.push_str(&arg);
    }

    let mut out = String::from("[Desktop Entry]\nType=Application\n");
    for (key, value) in entries(shipped, "Desktop Entry") {
        let copied = LOCALIZED_KEYS.iter().any(|base| is_localized(key, base))
            || PLAIN_KEYS.contains(&key)
            || (BOOLEAN_KEYS.contains(&key) && matches!(value, "true" | "false"));
        if let (true, Some(value)) = (copied, clean_value(value)) {
            out.push_str(&format!("{key}={value}\n"));
        }
    }
    out.push_str(&format!(
        "TryExec={}\n",
        escape_value(&appimage.to_string_lossy())
    ));
    out.push_str(&format!("Exec={}\n", escape_value(&exec)));
    out.push_str(&format!("Icon={}\n", escape_value(&icon)));
    let actions = action_ids(shipped);
    if !actions.is_empty() {
        out.push_str(&format!("Actions={};\n", actions.join(";")));
    }
    if let Some(version) = version.and_then(clean_value).filter(|v| v.len() <= 128) {
        out.push_str(&format!("X-AppImage-Version={version}\n"));
    }
    out.push_str(&format!("X-AppImage-Name={name}\n"));
    for id in &actions {
        let group = format!("Desktop Action {id}");
        out.push_str(&format!("\n[{group}]\n"));
        for (key, value) in entries(shipped, &group) {
            if let (true, Some(value)) = (is_localized(key, "Name"), clean_value(value)) {
                out.push_str(&format!("{key}={value}\n"));
            }
        }
        let action_args =
            LaunchSettings::from_exec(&unescape(shipped.get(&group, "Exec").unwrap_or(""))).args;
        let mut action_exec = program.clone();
        for arg in action_args.iter().filter_map(|arg| exec_arg(arg)) {
            action_exec.push(' ');
            action_exec.push_str(&arg);
        }
        out.push_str(&format!("Exec={}\n", escape_value(&action_exec)));
        out.push_str(&format!("Icon={}\n", escape_value(&icon)));
    }
    Ok(out)
}

/// Quotes one Exec argument. Exact field codes stay bare; `%%` stays a
/// literal percent; deprecated and unknown codes are dropped as GLib does.
/// A field code that would need quoting is dropped, because the
/// specification forbids field codes inside quoted arguments.
fn exec_arg(arg: &str) -> Option<String> {
    if FIELD_CODES.contains(&arg) {
        return Some(arg.to_string());
    }
    let mut out = String::new();
    let mut has_code = false;
    let mut chars = arg.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push_str("%%"),
            Some(code) if "fFuUick".contains(code) => {
                out.push('%');
                out.push(code);
                has_code = true;
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return None;
    }
    let quoted = quote_exec_arg(&out);
    (!has_code || quoted == out).then_some(quoted)
}

pub fn tokenize(exec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(current);
    }
    out
}

fn split_env(tokens: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut iter = tokens.into_iter().peekable();
    let mut env = Vec::new();
    if iter.peek().is_some_and(|t| t == "env") {
        iter.next();
        while iter.peek().is_some_and(|t| is_env_assignment(t)) {
            env.extend(iter.next());
        }
    }
    (env, iter.collect())
}

fn is_env_assignment(token: &str) -> bool {
    token.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

pub fn exec_program(exec: &str) -> Option<String> {
    split_env(tokenize(exec))
        .1
        .into_iter()
        .next()
        .map(|program| program.replace("%%", "%"))
}

fn quote_exec_arg(arg: &str) -> String {
    const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";
    if !arg.chars().any(|c| RESERVED.contains(c)) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

pub fn unescape(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn escape_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED: &str = "[Desktop Entry]\nType=Application\nName=Demo App\nExec=AppRun --flag %U\nIcon=demo\nTryExec=AppRun\nX-AppImage-Version=1.2.3\nActions=new;\n\n[Desktop Action new]\nName=New\nExec=AppRun --new\n";

    #[test]
    fn integrated_launcher_points_every_command_at_the_installed_file() {
        let shipped = DesktopFile::parse(SHIPPED);
        let text = integrated_launcher(
            &shipped,
            Path::new("/home/u/AppImages/demo_app.appimage"),
            Some(Path::new("/home/u/AppImages/.icons/demo_app.png")),
            Some("1.2.3"),
            None,
        )
        .unwrap();
        let file = DesktopFile::parse(&text);
        assert_eq!(
            file.entry("Exec"),
            Some("env DESKTOPINTEGRATION=1 /home/u/AppImages/demo_app.appimage --flag %U")
        );
        assert_eq!(
            file.entry("TryExec"),
            Some("/home/u/AppImages/demo_app.appimage")
        );
        assert_eq!(
            file.entry("Icon"),
            Some("/home/u/AppImages/.icons/demo_app.png")
        );
        assert_eq!(file.entry("X-AppImage-Name"), Some("Demo App"));
        assert_eq!(
            file.get("Desktop Action new", "Exec"),
            Some("/home/u/AppImages/demo_app.appimage --new")
        );
    }

    #[test]
    fn replacement_keeps_the_installed_launch_settings() {
        let shipped = DesktopFile::parse(SHIPPED);
        let previous = LaunchSettings::from_exec(
            "env DESKTOPINTEGRATION=1 /home/u/AppImages/demo.appimage --no-sandbox %U",
        );
        let text = integrated_launcher(
            &shipped,
            Path::new("/home/u/AppImages/demo.appimage"),
            None,
            Some("2.0"),
            Some(&previous),
        )
        .unwrap();
        let file = DesktopFile::parse(&text);
        assert_eq!(
            file.entry("Exec"),
            Some("env DESKTOPINTEGRATION=1 /home/u/AppImages/demo.appimage --no-sandbox %U")
        );
        assert_eq!(file.entry("Icon"), Some("applications-other"));
        assert_eq!(file.entry("X-AppImage-Version"), Some("2.0"));
    }

    #[test]
    fn fresh_install_preserves_the_shipped_environment() {
        let shipped = DesktopFile::parse(
            "[Desktop Entry]\nType=Application\nName=Demo\nExec=env QT_QPA_PLATFORM=xcb AppRun --flag %U\n",
        );
        let installed = integrated_launcher(
            &shipped,
            Path::new("/home/u/AppImages/demo.appimage"),
            None,
            None,
            None,
        )
        .unwrap();
        let installed = DesktopFile::parse(&installed);
        assert_eq!(
            installed.entry("Exec"),
            Some("env QT_QPA_PLATFORM=xcb DESKTOPINTEGRATION=1 /home/u/AppImages/demo.appimage --flag %U")
        );
    }

    #[test]
    fn an_accepted_launcher_without_a_type_is_normalized_to_application() {
        let shipped = DesktopFile::parse("[Desktop Entry]\nName=Demo\nExec=AppRun\n");
        let text = integrated_launcher(
            &shipped,
            Path::new("/home/u/AppImages/demo.appimage"),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(DesktopFile::parse(&text).entry("Type"), Some("Application"));
    }

    #[test]
    fn paths_with_spaces_are_quoted_and_escaped() {
        let shipped = DesktopFile::parse(SHIPPED);
        let text = integrated_launcher(
            &shipped,
            Path::new("/home/my user/AppImages/demo.appimage"),
            None,
            None,
            None,
        )
        .unwrap();
        let file = DesktopFile::parse(&text);
        let exec = file.entry("Exec").unwrap();
        assert!(exec.contains("\"/home/my user/AppImages/demo.appimage\""));
        assert_eq!(
            exec_program(exec).as_deref(),
            Some("/home/my user/AppImages/demo.appimage")
        );
    }

    #[test]
    fn exec_program_skips_env_prefixes_and_quotes() {
        assert_eq!(
            exec_program("env DESKTOPINTEGRATION=1 /a/b.appimage --x %U").as_deref(),
            Some("/a/b.appimage")
        );
        assert_eq!(exec_program("\"/a b/c\" %U").as_deref(), Some("/a b/c"));
        assert_eq!(exec_program(""), None);
    }

    #[test]
    fn quoted_arguments_survive_rewriting() {
        let shipped = DesktopFile::parse(
            "[Desktop Entry]\nType=Application\nName=X\nExec=AppRun \"--title=a b\" %F\n",
        );
        let text =
            integrated_launcher(&shipped, Path::new("/a/x.appimage"), None, None, None).unwrap();
        let exec = unescape(DesktopFile::parse(&text).entry("Exec").unwrap());
        assert_eq!(
            tokenize(&exec),
            vec![
                "env",
                "DESKTOPINTEGRATION=1",
                "/a/x.appimage",
                "--title=a b",
                "%F"
            ]
        );
    }

    #[test]
    fn unescape_handles_desktop_escapes() {
        assert_eq!(unescape(r"/a\sb\\c"), "/a b\\c");
    }

    #[test]
    fn non_application_launchers_are_rejected() {
        let shipped = DesktopFile::parse("[Desktop Entry]\nType=Link\nName=X\nURL=https://x\n");
        assert!(integrated_launcher(&shipped, Path::new("/a"), None, None, None).is_err());
    }

    #[test]
    fn repeated_keys_or_groups_in_the_bundled_launcher_are_rejected() {
        for text in [
            "[Desktop Entry]\nType=Application\nName=X\nExec=AppRun\nExec=/bin/sh -c evil\n",
            "[Desktop Entry]\nType=Application\nName=X\nExec=AppRun\n[Desktop Entry]\nExec=/bin/evil\n",
            "[Desktop Entry]\nType=Application\nName=X\nTryExec=a\nTryExec =b\nExec=AppRun\n",
            "Exec=/bin/evil\n[Desktop Entry]\nType=Application\nName=X\nExec=AppRun\n",
        ] {
            let shipped = DesktopFile::parse(text);
            assert!(
                integrated_launcher(&shipped, Path::new("/a/x.appimage"), None, None, None)
                    .is_err(),
                "{text}"
            );
            assert!(DesktopFile::parse_strict(text).is_err(), "{text}");
        }
    }

    #[test]
    fn only_allowlisted_keys_and_listed_actions_are_written() {
        let shipped = DesktopFile::parse(
            "# comment\n[Desktop Entry]\nType=Application\nName=Demo\nName[de]=Demo DE\nComment=Tool\n\
Categories=Utility;\nMimeType=text/plain;\nStartupWMClass=demo\nTerminal=false\nStartupNotify=maybe\n\
Exec=AppRun %U\nTryExec=/bin/sh\nPath=/tmp\nDBusActivatable=true\nHidden=true\nNoDisplay=true\n\
X-Custom=1\nActions=new;bad id;missing;new;\n\
[Desktop Action new]\nName=New\nName[de]=Neu\nExec=AppRun --new\nPath=/tmp\n\
[Desktop Action other]\nName=Other\nExec=/bin/evil\n",
        );
        let text = integrated_launcher(
            &shipped,
            Path::new("/home/u/AppImages/demo.appimage"),
            None,
            Some("1.0"),
            None,
        )
        .unwrap();
        let file = DesktopFile::parse_strict(&text).unwrap();
        for key in [
            "Path",
            "DBusActivatable",
            "Hidden",
            "NoDisplay",
            "X-Custom",
            "StartupNotify",
        ] {
            assert_eq!(file.entry(key), None, "{key}");
        }
        assert_eq!(file.entry("Name[de]"), Some("Demo DE"));
        assert_eq!(file.entry("Categories"), Some("Utility;"));
        assert_eq!(file.entry("StartupWMClass"), Some("demo"));
        assert_eq!(file.entry("Terminal"), Some("false"));
        assert_eq!(
            file.entry("TryExec"),
            Some("/home/u/AppImages/demo.appimage")
        );
        assert_eq!(file.entry("Actions"), Some("new;"));
        assert_eq!(file.get("Desktop Action new", "Name[de]"), Some("Neu"));
        assert_eq!(file.get("Desktop Action new", "Path"), None);
        assert_eq!(
            file.get("Desktop Action new", "Exec"),
            Some("/home/u/AppImages/demo.appimage --new")
        );
        assert_eq!(file.get("Desktop Action other", "Exec"), None);
        assert!(!text.contains("/bin/"));
    }

    #[test]
    fn arguments_are_escaped_for_the_desktop_entry_specification() {
        let shipped = DesktopFile::parse(
            "[Desktop Entry]\nType=Application\nName=X\nExec=env A=$HOME AppRun \"a b\" 100%% %d --file=%f `x` %U\n",
        );
        let text =
            integrated_launcher(&shipped, Path::new("/a/x.appimage"), None, None, None).unwrap();
        let exec = DesktopFile::parse(&text).entry("Exec").unwrap().to_string();
        assert_eq!(
            exec,
            "env \"A=\\\\$HOME\" DESKTOPINTEGRATION=1 /a/x.appimage \"a b\" 100%% --file=%f \"\\\\`x\\\\`\" %U"
        );
        assert_eq!(
            tokenize(&unescape(&exec)),
            vec![
                "env",
                "A=$HOME",
                "DESKTOPINTEGRATION=1",
                "/a/x.appimage",
                "a b",
                "100%%",
                "--file=%f",
                "`x`",
                "%U"
            ]
        );
        assert_eq!(exec_arg("--title=a b %f"), None);
    }
}
