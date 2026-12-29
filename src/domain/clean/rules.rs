//! The reviewed list of known cache folders. `rules.json` is the list; every
//! entry names exact places and the primary sources that say it is disposable.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::Group;
use crate::domain::safety::clean_paths::check_clean_folder;

const MAX_MATCHES: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Base {
    Home,
    Config,
    Data,
    Cache,
    State,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Place {
    pub base: Base,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    pub id: String,
    pub group: Group,
    pub label: String,
    pub places: Vec<Place>,
    /// Direct children that stay.
    #[serde(default)]
    pub keep: Vec<String>,
    /// Programs that use the cache; the rule waits while one runs.
    #[serde(default)]
    pub processes: Vec<String>,
    pub default: bool,
    /// What cleaning costs, shown for rules that are not ticked by default.
    pub cost: String,
    /// The tool's own cleanup command, for caches that must not be deleted as files.
    #[serde(default)]
    pub command: Option<Vec<String>>,
    #[serde(default)]
    pub selection: Option<super::selection::Selection>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub evidence: Vec<String>,
}

pub(super) fn all() -> &'static [Rule] {
    static RULES: std::sync::OnceLock<Vec<Rule>> = std::sync::OnceLock::new();
    RULES.get_or_init(|| {
        serde_json::from_str(include_str!("rules.json")).expect("the bundled clean rules parse")
    })
}

/// HOME and the XDG base folders in effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Bases {
    pub home: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    pub state: PathBuf,
}

impl Bases {
    pub fn current() -> anyhow::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| anyhow::anyhow!("Clean needs a HOME folder."))?;
        let root =
            |name: &str, fallback: &str| crate::domain::system::xdg_base_dir(&home, name, fallback);
        Ok(Self {
            config: root("XDG_CONFIG_HOME", ".config"),
            data: root("XDG_DATA_HOME", ".local/share"),
            cache: root("XDG_CACHE_HOME", ".cache"),
            state: root("XDG_STATE_HOME", ".local/state"),
            home,
        })
    }

    #[cfg(test)]
    pub fn under(home: &Path) -> Self {
        Self {
            home: home.into(),
            config: home.join(".config"),
            data: home.join(".local/share"),
            cache: home.join(".cache"),
            state: home.join(".local/state"),
        }
    }

    fn xdg(&self) -> [&PathBuf; 4] {
        [&self.config, &self.data, &self.cache, &self.state]
    }

    /// `None` when the base is redirected out of HOME or shares a folder with
    /// another base, where a cache rule could name real data.
    pub fn root(&self, base: Base) -> Option<&Path> {
        let root = match base {
            Base::Home => return Some(&self.home),
            Base::Config => &self.config,
            Base::Data => &self.data,
            Base::Cache => &self.cache,
            Base::State => &self.state,
        };
        let overlaps = self
            .xdg()
            .into_iter()
            .filter(|other| other.starts_with(root) || root.starts_with(other))
            .count();
        (root.starts_with(&self.home) && root != &self.home && overlaps == 1)
            .then_some(root.as_path())
    }

    pub fn allows(&self, path: &Path) -> bool {
        !check_clean_folder(path, &self.home, &self.xdg()).protected
    }
}

/// The existing real folders a place names.
pub(super) fn expand(place: &Place, bases: &Bases) -> Vec<PathBuf> {
    let Some(root) = bases.root(place.base) else {
        return Vec::new();
    };
    let mut found = vec![root.to_path_buf()];
    for part in place.path.split('/') {
        found = found
            .into_iter()
            .flat_map(|parent| matching(&parent, part))
            .take(MAX_MATCHES)
            .collect();
    }
    found.retain(|path| bases.allows(path));
    found.sort();
    found
}

fn matching(parent: &Path, part: &str) -> Vec<PathBuf> {
    let Some((prefix, suffix)) = part.split_once('*') else {
        let path = parent.join(part);
        return if is_real_folder(&path) {
            vec![path]
        } else {
            Vec::new()
        };
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                name.len() >= prefix.len() + suffix.len()
                    && name.starts_with(prefix)
                    && name.ends_with(suffix)
            })
        })
        .map(|entry| entry.path())
        .filter(|path| is_real_folder(path))
        .collect()
}

pub(super) fn is_real_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|found| found.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// The shape of a rule path without asking the disk: `*` stands for a name.
    fn sample(place: &Place, bases: &Bases) -> PathBuf {
        bases
            .root(place.base)
            .unwrap()
            .join(place.path.replace('*', "x"))
    }

    #[test]
    fn every_bundled_rule_is_complete_and_allowed() {
        let bases = Bases::under(Path::new("/home/tester"));
        let mut ids = HashSet::new();
        for rule in all() {
            assert!(ids.insert(&rule.id), "{} repeats", rule.id);
            assert!(!rule.places.is_empty(), "{} names no place", rule.id);
            assert!(
                !rule.label.is_empty() && !rule.cost.is_empty(),
                "{}",
                rule.id
            );
            assert!(
                !rule.evidence.is_empty()
                    && rule.evidence.iter().all(|url| url.starts_with("https://")),
                "{} needs primary sources",
                rule.id
            );
            if let Some(command) = &rule.command {
                assert!(
                    super::super::native::is_known_tool_command(command),
                    "{} runs an unreviewed command",
                    rule.id
                );
            }
            if rule.selection.is_some() || rule.command.is_some() {
                assert!(!rule.default && rule.keep.is_empty());
                assert!(rule.selection.is_none() || rule.command.is_none());
            }
            for place in &rule.places {
                use super::super::selection::Selection;
                match place.path.as_str() {
                    ".npm/_npx" => assert!(matches!(rule.selection, Some(Selection::Npx))),
                    p if p.starts_with("huggingface/") => {
                        assert!(matches!(rule.selection, Some(Selection::Incomplete)))
                    }
                    "pnpm/store" | "uv" => assert!(rule.command.is_some()),
                    _ => {}
                }
                for part in place.path.split('/') {
                    assert!(
                        !part.is_empty()
                            && part != "."
                            && part != ".."
                            && part.matches('*').count() <= 1,
                        "{}: {}",
                        rule.id,
                        place.path
                    );
                }
                assert!(
                    bases.allows(&sample(place, &bases)),
                    "{}: {} is protected",
                    rule.id,
                    place.path
                );
            }
        }
    }

    #[test]
    fn bundled_rules_never_overlap() {
        let bases = Bases::under(Path::new("/home/tester"));
        let mut seen: Vec<(PathBuf, &str)> = Vec::new();
        for rule in all() {
            if rule.selection.is_some() || rule.command.is_some() {
                assert!(!rule.default && rule.keep.is_empty());
                assert!(rule.selection.is_none() || rule.command.is_none());
            }
            for place in &rule.places {
                use super::super::selection::Selection;
                match place.path.as_str() {
                    ".npm/_npx" => assert!(matches!(rule.selection, Some(Selection::Npx))),
                    p if p.starts_with("huggingface/") => {
                        assert!(matches!(rule.selection, Some(Selection::Incomplete)))
                    }
                    "pnpm/store" | "uv" => assert!(rule.command.is_some()),
                    _ => {}
                }
                let path = sample(place, &bases);
                for (other, id) in &seen {
                    assert!(
                        !path.starts_with(other) && !other.starts_with(&path),
                        "{} and {id} overlap at {}",
                        rule.id,
                        path.display()
                    );
                }
                seen.push((path, &rule.id));
            }
        }
    }

    #[test]
    fn wildcards_match_one_real_folder_name() {
        let home = tempfile::tempdir().unwrap();
        let bases = Bases::under(home.path());
        for name in ["a.default/cache2", "b.default/cache2", "other/cache2"] {
            std::fs::create_dir_all(bases.cache.join("fox").join(name)).unwrap();
        }
        std::os::unix::fs::symlink(
            bases.cache.join("fox/other"),
            bases.cache.join("fox/c.default"),
        )
        .unwrap();
        let place = Place {
            base: Base::Cache,
            path: "fox/*.default/cache2".into(),
        };
        assert_eq!(
            expand(&place, &bases),
            [
                bases.cache.join("fox/a.default/cache2"),
                bases.cache.join("fox/b.default/cache2")
            ]
        );
    }

    #[test]
    fn redirected_or_shared_bases_disable_their_rules() {
        let home = Path::new("/home/tester");
        let mut bases = Bases::under(home);
        assert!(bases.root(Base::Cache).is_some());
        bases.cache = "/mnt/cache".into();
        assert!(bases.root(Base::Cache).is_none());
        bases.cache = bases.config.clone();
        assert!(bases.root(Base::Cache).is_none());
        assert!(bases.root(Base::Config).is_none());
        bases.cache = home.into();
        assert!(bases.root(Base::Cache).is_none());
    }
}
