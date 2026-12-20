use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

const ICON_SIZES: &[&str] = &[
    "scalable", "128x128", "64x64", "48x48", "32x32", "24x24", "22x22", "16x16", "256x256",
    "512x512",
];

const ICON_EXTENSIONS: &[&str] = &["svg", "png", "xpm"];

/// Lookups in preference order: app artwork, then full-colour category artwork
/// (Yaru ships settings apps' icons there), then a recolourable `-symbolic` SVG.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    Apps,
    Categories,
    Symbolic,
}

#[derive(Clone, Default)]
struct ThemeDirs {
    apps: Vec<PathBuf>,
    categories: Vec<PathBuf>,
    other: Vec<PathBuf>,
    parents: Vec<String>,
}

impl ThemeDirs {
    fn dirs(&self, pass: Pass) -> Vec<PathBuf> {
        match pass {
            Pass::Apps => self.apps.clone(),
            Pass::Categories => self.categories.clone(),
            Pass::Symbolic => [&self.apps, &self.categories, &self.other]
                .into_iter()
                .flatten()
                .cloned()
                .collect(),
        }
    }
}

/// Symbolic icons are monochrome by the icon naming spec; renderers tint them.
pub fn is_symbolic(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "svg")
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.ends_with("-symbolic"))
}

pub struct IconResolver {
    roots: Vec<PathBuf>,
    theme: Option<String>,
    detect_theme: bool,
    resolved: HashMap<String, Option<PathBuf>>,
    fallbacks: HashMap<String, Option<PathBuf>>,
    private: HashMap<(String, PathBuf), Option<PathBuf>>,
    themes: HashMap<PathBuf, ThemeDirs>,
    directory_entries: HashMap<PathBuf, Option<HashSet<OsString>>>,
}

impl Default for IconResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl IconResolver {
    pub fn new() -> Self {
        let mut resolver = Self::with_config(collect_base_dirs(), None);
        resolver.detect_theme = true;
        resolver
    }

    fn with_config(mut roots: Vec<PathBuf>, theme: Option<String>) -> Self {
        let mut seen = HashSet::new();
        roots.retain(|root| seen.insert(root.clone()));
        Self {
            roots,
            theme,
            detect_theme: false,
            resolved: HashMap::new(),
            fallbacks: HashMap::new(),
            private: HashMap::new(),
            themes: HashMap::new(),
            directory_entries: HashMap::new(),
        }
    }

    #[cfg(test)]
    fn resolve(&mut self, icon: &str) -> Option<PathBuf> {
        self.resolve_primary(icon)
            .or_else(|| self.resolve_fallback(icon))
    }

    fn resolve_primary(&mut self, icon: &str) -> Option<PathBuf> {
        if icon.is_empty() {
            return None;
        }
        if let Some(result) = self.resolved.get(icon) {
            return result.clone();
        }
        let result = if Path::new(icon).is_absolute() {
            resolve_absolute_icon(Path::new(icon))
        } else {
            self.detect_theme();
            let roots = self.roots.clone();
            self.search_roots(icon, &roots, Pass::Apps)
                .or_else(|| lookup_in_pixmaps(icon))
        };
        self.resolved.insert(icon.to_owned(), result.clone());
        result
    }

    /// Theme artwork outside the apps context, used only when no app icon exists.
    fn resolve_fallback(&mut self, icon: &str) -> Option<PathBuf> {
        if icon.is_empty() || Path::new(icon).is_absolute() {
            return None;
        }
        if let Some(result) = self.fallbacks.get(icon) {
            return result.clone();
        }
        self.detect_theme();
        let roots = self.roots.clone();
        let symbolic = if icon.ends_with("-symbolic") {
            icon.to_owned()
        } else {
            format!("{icon}-symbolic")
        };
        let result = self
            .search_roots(icon, &roots, Pass::Categories)
            .or_else(|| self.search_roots(&symbolic, &roots, Pass::Symbolic));
        self.fallbacks.insert(icon.to_owned(), result.clone());
        result
    }

    fn detect_theme(&mut self) {
        if self.detect_theme {
            self.theme = detect_icon_theme(&self.roots);
            self.detect_theme = false;
        }
    }

    pub fn resolve_for_app(&mut self, icon: &str, executable: Option<&Path>) -> Option<PathBuf> {
        if let Some(found) = self.resolve_primary(icon) {
            return Some(found);
        }
        let Some(executable) = executable else {
            return self.resolve_fallback(icon);
        };
        let key = (icon.to_owned(), executable.to_path_buf());
        let result = match self.private.get(&key) {
            Some(result) => result.clone(),
            None => {
                let executable =
                    fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
                let mut result = None;
                for prefix in executable.ancestors().take(8) {
                    let roots = [prefix.join("share/icons")];
                    result = self
                        .search_roots(icon, &roots, Pass::Apps)
                        .or_else(|| lookup_in_pixmaps_at(icon, &prefix.join("share/pixmaps")));
                    if result.is_some() {
                        break;
                    }
                }
                self.private.insert(key, result.clone());
                result
            }
        };
        result.or_else(|| self.resolve_fallback(icon))
    }

    fn search_roots(&mut self, icon: &str, roots: &[PathBuf], pass: Pass) -> Option<PathBuf> {
        let mut names = Vec::new();
        if let Some(theme) = &self.theme {
            names.push(theme.clone());
        }
        // GTK's default theme supplies symbolic icons that themes such as Yaru omit.
        for fallback in ["hicolor", "Adwaita"] {
            if (fallback == "hicolor" || pass == Pass::Symbolic)
                && !names.iter().any(|name| name == fallback)
            {
                names.push(fallback.into());
            }
        }
        for name in names {
            for root in roots {
                if let Some(found) =
                    self.lookup(&root.join(&name), icon, roots, pass, &mut HashSet::new())
                {
                    return Some(found);
                }
            }
        }
        None
    }

    fn lookup(
        &mut self,
        root: &Path,
        icon: &str,
        roots: &[PathBuf],
        pass: Pass,
        visited: &mut HashSet<PathBuf>,
    ) -> Option<PathBuf> {
        if !visited.insert(root.to_path_buf()) {
            return None;
        }
        let theme = self
            .themes
            .entry(root.to_path_buf())
            .or_insert_with(|| theme_dirs(root))
            .clone();
        let extensions: &[&str] = if pass == Pass::Symbolic {
            &["svg"]
        } else {
            ICON_EXTENSIONS
        };
        for dir in theme.dirs(pass) {
            let names = self
                .directory_entries
                .entry(dir.clone())
                .or_insert_with(|| directory_names(&dir));
            for ext in extensions {
                let filename = format!("{icon}.{ext}");
                if names
                    .as_ref()
                    .is_some_and(|names| !names.contains(std::ffi::OsStr::new(&filename)))
                {
                    continue;
                }
                let path = dir.join(filename);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        for parent in theme.parents {
            for base in roots {
                if let Some(found) = self.lookup(&base.join(&parent), icon, roots, pass, visited) {
                    return Some(found);
                }
            }
        }
        None
    }
}

fn theme_dirs(root: &Path) -> ThemeDirs {
    if !root.is_dir() {
        return ThemeDirs::default();
    }
    let mut theme = ThemeDirs::default();
    for size in ICON_SIZES {
        for context in ["apps", "", "categories"] {
            let dir = root.join(size).join(context);
            if dir.is_dir() {
                if context == "categories" {
                    theme.categories.push(dir);
                } else {
                    theme.apps.push(dir);
                }
            }
        }
    }
    let content = fs::read_to_string(root.join("index.theme")).unwrap_or_default();
    let (declared, parents) = theme_metadata(&content);
    theme.parents = parents;
    for (name, context) in declared {
        let path = Path::new(&name);
        if !path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            continue;
        }
        let dir = root.join(path);
        let dirs = match context {
            DirContext::Applications => &mut theme.apps,
            DirContext::Categories => &mut theme.categories,
            DirContext::Other => &mut theme.other,
        };
        if !dirs.contains(&dir) && dir.is_dir() {
            dirs.push(dir);
        }
    }
    theme
}

fn directory_names(path: &Path) -> Option<HashSet<OsString>> {
    let mut names = HashSet::new();
    for (index, entry) in fs::read_dir(path).ok()?.enumerate() {
        if index >= 25_000 {
            return None;
        }
        names.insert(entry.ok()?.file_name());
    }
    Some(names)
}

fn resolve_absolute_icon(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }

    for ext in ICON_EXTENSIONS {
        let mut p = path.to_path_buf();
        p.set_extension(ext);
        if p.is_file() {
            return Some(p);
        }
    }

    None
}

fn collect_base_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Some(data_home) = env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(data_home).join("icons"));
    } else if let Some(home) = env::var_os("HOME") {
        dirs.push(PathBuf::from(&home).join(".local/share/icons"));
    }
    if let Some(home) = env::var_os("HOME") {
        dirs.push(PathBuf::from(&home).join(".icons"));
    }

    let data_dirs = env::var_os("XDG_DATA_DIRS")
        .map(|value| env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_else(|| {
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        });
    for data_dir in data_dirs {
        dirs.push(data_dir.join("icons"));
    }

    dirs
}

fn detect_icon_theme(base_dirs: &[PathBuf]) -> Option<String> {
    if let Ok(output) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .output()
    {
        if output.status.success() {
            let value = String::from_utf8_lossy(&output.stdout)
                .trim()
                .trim_matches('\'')
                .to_string();
            if !value.is_empty() && base_dirs.iter().any(|dir| dir.join(&value).is_dir()) {
                return Some(value);
            }
        }
    }

    if let Ok(home) = env::var("HOME") {
        let settings_ini = PathBuf::from(&home).join(".config/gtk-3.0/settings.ini");
        if let Ok(content) = fs::read_to_string(&settings_ini) {
            for line in content.lines() {
                if let Some(value) = line.strip_prefix("gtk-icon-theme-name=") {
                    let value = value.trim();
                    if !value.is_empty() {
                        return Some(value.to_string());
                    }
                }
            }
        }
    }

    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirContext {
    Applications,
    Categories,
    Other,
}

fn theme_metadata(content: &str) -> (Vec<(String, DirContext)>, Vec<String>) {
    let mut section = "";
    let mut declared = Vec::new();
    let mut parents = Vec::new();
    let mut contexts = HashMap::new();
    for line in content.lines().map(str::trim) {
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|name| name.strip_suffix(']'))
        {
            section = name;
        } else if let Some((key, value)) = line.split_once('=') {
            match (section, key.trim()) {
                ("Icon Theme", "Directories" | "ScaledDirectories") => {
                    declared.extend(value.split(',').map(str::trim))
                }
                ("Icon Theme", "Inherits") => parents.extend(
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                ),
                (_, "Context") => {
                    contexts.insert(section, value.trim());
                }
                _ => {}
            }
        }
    }
    let declared = declared
        .into_iter()
        .filter(|name| !name.is_empty())
        .map(|name| {
            let context = match contexts.get(name) {
                None | Some(&"Applications") => DirContext::Applications,
                Some(&"Categories") => DirContext::Categories,
                Some(_) => DirContext::Other,
            };
            (name.to_string(), context)
        })
        .collect();
    (declared, parents)
}

fn lookup_in_pixmaps(icon_name: &str) -> Option<PathBuf> {
    lookup_in_pixmaps_at(icon_name, Path::new("/usr/share/pixmaps"))
}

fn lookup_in_pixmaps_at(icon_name: &str, pixmaps: &Path) -> Option<PathBuf> {
    for ext in ICON_EXTENSIONS {
        let path = pixmaps.join(format!("{icon_name}.{ext}"));
        if path.is_file() {
            return Some(path);
        }
    }

    let path = pixmaps.join(icon_name);
    if path.is_file() {
        return Some(path);
    }

    None
}

pub fn icon_url(path: &Path) -> String {
    let encoded = percent_encode_path(&path.to_string_lossy());
    format!("scope-icon://localhost{encoded}")
}

fn percent_encode_path(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_resolves_to_none() {
        assert!(IconResolver::new().resolve("").is_none());
    }

    #[test]
    fn absolute_missing_path_is_none() {
        assert!(IconResolver::new()
            .resolve("/this/does/not/exist/anywhere.png")
            .is_none());
    }

    #[test]
    fn app_icon_resolution_falls_back_to_the_executable_install_prefix() {
        let name = format!("scope-private-icon-{}", std::process::id());
        let prefix = std::env::temp_dir().join(format!("scope-icon-test-{}", std::process::id()));
        let executable = prefix.join("usr/bin/editor");
        let icon = prefix
            .join("usr/share/icons/hicolor/scalable/apps")
            .join(format!("{name}.svg"));
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::create_dir_all(icon.parent().unwrap()).unwrap();
        fs::write(&executable, "test executable").unwrap();
        fs::write(&icon, "<svg/>").unwrap();

        assert_eq!(
            IconResolver::new().resolve_for_app(&name, Some(&executable)),
            Some(icon)
        );

        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn fresh_resolvers_observe_icon_and_inheritance_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let active = root.join("active");
        let parent = root.join("parent");
        let dir = parent.join("custom/apps");
        fs::create_dir_all(&active).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            active.join("index.theme"),
            "[Icon Theme]\nInherits=parent\n",
        )
        .unwrap();
        fs::write(
            parent.join("index.theme"),
            "[Icon Theme]\nDirectories=custom/apps\n",
        )
        .unwrap();
        let config =
            || IconResolver::with_config(vec![root.into(), root.into()], Some("active".into()));
        let icon = dir.join("sample.png");
        let mut old_scan = config();
        assert_eq!(old_scan.resolve("sample"), None);
        fs::write(&icon, "first").unwrap();
        assert_eq!(old_scan.resolve("sample"), None);
        assert_eq!(config().resolve("sample"), Some(icon.clone()));
        fs::remove_file(&icon).unwrap();
        let replacement = dir.join("sample.svg");
        fs::write(&replacement, "second").unwrap();
        assert_eq!(config().resolve("sample"), Some(replacement));
        fs::write(active.join("index.theme"), "[Icon Theme]\nInherits=other\n").unwrap();
        assert_eq!(config().resolve("sample"), None);
    }

    #[test]
    fn theme_directories_keep_application_context_and_skip_unrelated_artwork() {
        let (dirs, parents) = theme_metadata("[Icon Theme]\nDirectories=custom/apps,custom/status,legacy,custom/categories\nScaledDirectories=custom/hires\nInherits=parent,hicolor\n[custom/apps]\nContext=Applications\n[custom/status]\nContext=Status\n[custom/categories]\nContext=Categories\n[custom/hires]\nContext=Applications\n");
        let named = |context| {
            dirs.iter()
                .filter(|(_, c)| *c == context)
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            named(DirContext::Applications),
            vec!["custom/apps", "legacy", "custom/hires"]
        );
        assert_eq!(named(DirContext::Categories), vec!["custom/categories"]);
        assert_eq!(named(DirContext::Other), vec!["custom/status"]);
        assert_eq!(parents, vec!["parent", "hicolor"]);
    }

    #[test]
    fn missing_app_icons_fall_back_to_category_then_symbolic_artwork() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let theme = root.join("Theme");
        for dir in ["48x48/apps", "48x48/categories", "scalable/status"] {
            fs::create_dir_all(theme.join(dir)).unwrap();
        }
        fs::write(
            theme.join("index.theme"),
            "[Icon Theme]\nDirectories=48x48/apps,48x48/categories,scalable/status\n[48x48/apps]\nContext=Applications\n[48x48/categories]\nContext=Categories\n[scalable/status]\nContext=Status\n",
        )
        .unwrap();
        let symbolic = theme.join("scalable/status/scope-test-network-symbolic.svg");
        fs::write(&symbolic, "<svg/>").unwrap();
        // A full-colour status image is unrelated artwork, never an app icon.
        fs::write(
            theme.join("scalable/status/scope-test-network.svg"),
            "<svg/>",
        )
        .unwrap();
        fs::write(
            theme.join("scalable/status/scope-test-locale-symbolic.png"),
            "png",
        )
        .unwrap();
        let config = || IconResolver::with_config(vec![root.into()], Some("Theme".into()));
        assert_eq!(
            config().resolve("scope-test-network"),
            Some(symbolic.clone())
        );
        assert!(is_symbolic(&symbolic));
        assert_eq!(config().resolve("scope-test-locale"), None);

        let category = theme.join("48x48/categories/scope-test-network.png");
        fs::write(&category, "png").unwrap();
        assert_eq!(
            config().resolve("scope-test-network"),
            Some(category.clone())
        );
        assert!(!is_symbolic(&category));

        let app = theme.join("48x48/apps/scope-test-network.png");
        fs::write(&app, "png").unwrap();
        assert_eq!(config().resolve("scope-test-network"), Some(app));
    }

    #[test]
    fn private_app_icons_win_over_theme_fallbacks() {
        let temp = tempfile::tempdir().unwrap();
        let theme = temp.path().join("icons/hicolor/scalable/status");
        fs::create_dir_all(&theme).unwrap();
        fs::write(theme.join("scope-test-editor-symbolic.svg"), "<svg/>").unwrap();
        let executable = temp.path().join("opt/editor/bin/editor");
        let private = temp
            .path()
            .join("opt/editor/share/pixmaps/scope-test-editor.png");
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::create_dir_all(private.parent().unwrap()).unwrap();
        fs::write(&executable, "bin").unwrap();
        fs::write(&private, "png").unwrap();
        fs::write(
            temp.path().join("icons/hicolor/index.theme"),
            "[Icon Theme]\nDirectories=scalable/status\n[scalable/status]\nContext=Status\n",
        )
        .unwrap();
        let mut resolver = IconResolver::with_config(vec![temp.path().join("icons")], None);
        assert_eq!(
            resolver.resolve_for_app("scope-test-editor", Some(&executable)),
            Some(private)
        );
        assert_eq!(
            resolver.resolve_for_app("scope-test-editor", None),
            Some(theme.join("scope-test-editor-symbolic.svg"))
        );
    }

    #[test]
    fn private_cache_distinguishes_executable_prefixes() {
        let temp = tempfile::tempdir().unwrap();
        let mut resolver = IconResolver::with_config(vec![], None);
        let first = temp.path().join("one/bin/app");
        let second = temp.path().join("two/bin/app");
        let icon = temp.path().join("two/share/pixmaps/private.png");
        fs::create_dir_all(icon.parent().unwrap()).unwrap();
        fs::write(&icon, "icon").unwrap();
        assert_eq!(resolver.resolve_for_app("private", Some(&first)), None);
        assert_eq!(
            resolver.resolve_for_app("private", Some(&second)),
            Some(icon)
        );
    }

    #[test]
    fn url_encodes_spaces_and_keeps_slashes() {
        let url = icon_url(Path::new("/usr/share/icons/a b/firefox.svg"));
        assert_eq!(
            url,
            "scope-icon://localhost/usr/share/icons/a%20b/firefox.svg"
        );
    }

    #[test]
    fn cyclic_theme_inheritance_terminates() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("index.theme"), "[Icon Theme]\nInherits=b\n").unwrap();
        fs::write(b.join("index.theme"), "[Icon Theme]\nInherits=a\n").unwrap();
        assert!(
            IconResolver::with_config(vec![root.path().to_path_buf()], Some("a".into()))
                .resolve("missing")
                .is_none()
        );
    }
}
