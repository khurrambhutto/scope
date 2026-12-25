//! Read-only check for shell startup files that still run a removed command,
//! such as `eval "$(zoxide init bash)"`. Scope never edits these files.
//!
//! Startup files are read through symlinks because dotfile managers commonly
//! link them; reading is side-effect free. Only regular files up to
//! [`MAX_BYTES`] are read, opened non-blocking so a FIFO cannot stall preview.

use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_COMMANDS: usize = 512;
const SHOWN_LINES: usize = 5;
const SHOWN_NAMES: usize = 3;

/// Home-relative startup files of bash, zsh and POSIX login shells.
const HOME_FILES: &[&str] = &[
    ".bashrc",
    ".bash_profile",
    ".bash_aliases",
    ".profile",
    ".zshrc",
    ".zprofile",
    ".zshenv",
];

/// Names that are shell syntax or builtins rather than a package's command.
const SHELL_WORDS: &[&str] = &[
    "alias", "bg", "builtin", "case", "cd", "command", "do", "done", "echo", "elif", "else", "end",
    "esac", "eval", "exec", "exit", "export", "fg", "fi", "for", "function", "if", "in", "jobs",
    "local", "read", "return", "set", "shift", "source", "test", "then", "trap", "type", "unset",
    "until", "while",
];

pub(super) struct Files {
    pub home: PathBuf,
    pub config: PathBuf,
}

impl Files {
    fn startup_files(&self) -> Vec<PathBuf> {
        HOME_FILES
            .iter()
            .map(|name| self.home.join(name))
            .chain(std::iter::once(self.config.join("fish/config.fish")))
            .collect()
    }

    fn display(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(relative) => format!("~/{}", relative.display()),
            Err(_) => path.display().to_string(),
        }
    }
}

/// One disclosure per startup file that still names one of `commands`.
/// `commands` are the package's own executables; a name another directory in
/// `search` still provides is skipped because the line keeps working.
pub(super) fn disclosures(files: &Files, commands: &[PathBuf], search: &[PathBuf]) -> Vec<String> {
    let names = command_names(commands, search);
    if names.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for path in files.startup_files() {
        let Some(text) = super::read_bounded(&path, MAX_BYTES) else {
            continue;
        };
        if let Some(message) = scan(&files.display(&path), &text, &names) {
            found.push(message);
        }
    }
    found
}

pub(super) fn command_names(commands: &[PathBuf], search: &[PathBuf]) -> Vec<String> {
    let own: Vec<PathBuf> = commands
        .iter()
        .flat_map(|path| [path.clone(), canonical(path)])
        .collect();
    let mut names: Vec<String> = Vec::new();
    for path in commands.iter().take(MAX_COMMANDS) {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !valid_name(name) || names.iter().any(|known| known == name) {
            continue;
        }
        let provided_elsewhere = search.iter().any(|dir| {
            let candidate = dir.join(name);
            candidate.is_file()
                && !own.contains(&candidate)
                && !own.contains(&canonical(&candidate))
        });
        if !provided_elsewhere {
            names.push(name.into());
        }
    }
    names
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn valid_name(name: &str) -> bool {
    name.len() >= 2
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-@".contains(&byte))
        && name.bytes().any(|byte| byte.is_ascii_alphabetic())
        && !SHELL_WORDS.contains(&name)
}

fn scan(display: &str, text: &str, names: &[String]) -> Option<String> {
    let mut lines = Vec::new();
    let mut matched: Vec<&str> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let code = strip_comment(line);
        let mut hit = false;
        for name in names {
            if mentions(code, name) {
                hit = true;
                if !matched.contains(&name.as_str()) {
                    matched.push(name);
                }
            }
        }
        if hit {
            lines.push(index + 1);
        }
    }
    if lines.is_empty() {
        return None;
    }
    let (place, those) = if lines.len() == 1 {
        (format!("line {}", lines[0]), "that line")
    } else {
        let shown: Vec<String> = lines
            .iter()
            .take(SHOWN_LINES)
            .map(usize::to_string)
            .collect();
        (
            format!("lines {}", list(&shown, lines.len())),
            "those lines",
        )
    };
    let shown: Vec<String> = matched
        .iter()
        .take(SHOWN_NAMES)
        .map(|name| name.to_string())
        .collect();
    Some(format!(
        "{display} still runs {} ({place}). Remove {those} after uninstalling.",
        list(&shown, matched.len())
    ))
}

/// "a", "a and b", "a, b and c", or "a, b and 3 more" when `total` exceeds the shown items.
fn list(shown: &[String], total: usize) -> String {
    let hidden = total.saturating_sub(shown.len());
    match (shown, hidden) {
        ([], _) => String::new(),
        ([only], 0) => only.clone(),
        (items, 0) => format!(
            "{} and {}",
            items[..items.len() - 1].join(", "),
            items[items.len() - 1]
        ),
        (items, more) => format!("{} and {more} more", items.join(", ")),
    }
}

/// The code part of a line: a `#` that starts a word outside quotes begins a
/// comment in bash, zsh, sh and fish.
fn strip_comment(line: &str) -> &str {
    let (mut single, mut double, mut escaped) = (false, false, false);
    let mut previous_blank = true;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' && !single {
            escaped = true;
        } else if ch == '\'' && !double {
            single = !single;
        } else if ch == '"' && !single {
            double = !double;
        } else if ch == '#' && !single && !double && previous_blank {
            return &line[..index];
        }
        previous_blank = ch.is_whitespace();
    }
    line
}

/// Whether `name` appears as a whole command word: not part of a longer name,
/// variable (`$name`), dotted file (`.name`), or directory (`name/`).
fn mentions(code: &str, name: &str) -> bool {
    let part = |byte: u8| byte.is_ascii_alphanumeric() || b"._+-@".contains(&byte);
    let bytes = code.as_bytes();
    code.match_indices(name).any(|(start, _)| {
        let end = start + name.len();
        let before = start.checked_sub(1).map(|index| bytes[index]);
        let after = bytes.get(end).copied();
        before.is_none_or(|byte| !part(byte) && byte != b'$')
            && after.is_none_or(|byte| !part(byte) && byte != b'/')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn whole_command_words_match_but_longer_names_paths_and_variables_do_not() {
        for line in [
            r#"eval "$(zoxide init bash)""#,
            "zoxide init fish | source",
            "alias cd=zoxide",
            r#"eval "$(/home/u/.cargo/bin/zoxide init bash)""#,
            "if command -v zoxide >/dev/null; then",
        ] {
            assert!(mentions(strip_comment(line), "zoxide"), "{line}");
        }
        for line in [
            "export ZOXIDE_DATA=1",
            "source ~/.zoxide.sh",
            "export PATH=$HOME/zoxide/bin:$PATH",
            "echo $zoxide",
            "zoxide-helper run",
            "my_zoxide run",
            "# eval \"$(zoxide init bash)\"",
            "   # zoxide",
            "export X=1 # added for zoxide",
        ] {
            assert!(!mentions(strip_comment(line), "zoxide"), "{line}");
        }
        assert_eq!(
            strip_comment(r##"echo "#x" '#y' \#z # note"##),
            r##"echo "#x" '#y' \#z "##
        );
    }

    #[test]
    fn short_names_need_word_boundaries() {
        assert!(!mentions("alias ll='ls -la'", "la"));
        assert!(mentions("alias ll='ls -la' && la", "la"));
        assert!(!valid_name("x"));
        assert!(!valid_name("eval"));
        assert!(!valid_name("42"));
        assert!(valid_name("fd"));
    }

    #[test]
    fn one_line_per_file_names_commands_and_line_numbers() {
        let text = "# comment\nexport A=1\neval \"$(zoxide init bash)\"\n";
        assert_eq!(
            scan("~/.bashrc", text, &names(&["zoxide"])).as_deref(),
            Some("~/.bashrc still runs zoxide (line 3). Remove that line after uninstalling.")
        );
        let text = "eval \"$(mise activate bash)\"\nalias z=zoxide\n\nmise x -- node\n";
        assert_eq!(
            scan("~/.zshrc", text, &names(&["zoxide", "mise"])).as_deref(),
            Some("~/.zshrc still runs mise and zoxide (lines 1, 2 and 4). Remove those lines after uninstalling.")
        );
        assert_eq!(
            scan("~/.profile", "export EDITOR=vi\n", &names(&["zoxide"])),
            None
        );
        let many: String = (0..8).map(|_| "tool\n").collect();
        assert!(scan("~/.bashrc", &many, &names(&["tool"]))
            .unwrap()
            .contains("(lines 1, 2, 3, 4, 5 and 3 more)"));
    }

    #[test]
    fn reads_startup_files_through_links_and_skips_other_providers() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let dotfiles = temp.path().join("dotfiles");
        let own = temp.path().join("cargo/bin");
        let other = temp.path().join("usr/bin");
        for dir in [&home, &dotfiles, &own, &other, &home.join(".config/fish")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            dotfiles.join("bashrc"),
            "eval \"$(zoxide init bash)\"\nfd .\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(dotfiles.join("bashrc"), home.join(".bashrc")).unwrap();
        std::fs::write(
            home.join(".config/fish/config.fish"),
            "zoxide init fish | source\n",
        )
        .unwrap();
        std::fs::write(home.join(".zshrc"), vec![b'z'; MAX_BYTES as usize + 1]).unwrap();
        for name in ["zoxide", "fd"] {
            std::fs::write(own.join(name), "").unwrap();
        }
        std::fs::write(other.join("fd"), "").unwrap();
        let files = Files {
            home: home.clone(),
            config: home.join(".config"),
        };
        let found = disclosures(
            &files,
            &[own.join("zoxide"), own.join("fd")],
            &[own.clone(), other],
        );
        assert_eq!(
            found,
            [
                "~/.bashrc still runs zoxide (line 1). Remove that line after uninstalling.",
                "~/.config/fish/config.fish still runs zoxide (line 1). Remove that line after uninstalling.",
            ]
        );
        assert!(disclosures(&files, &[], &[own]).is_empty());
    }
}
