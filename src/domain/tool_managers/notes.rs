//! Installation notes shown in tool previews. Each note names the operation it
//! describes, so an uninstall preview never repeats update-only build caveats.

use serde::{Deserialize, Serialize};

use crate::domain::operations::Operation;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
enum NoteScope {
    /// Cached rows written before notes were scoped hold plain strings.
    #[default]
    Both,
    Uninstall,
    Update,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Stored")]
pub struct ToolNote {
    text: String,
    applies: NoteScope,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Legacy(String),
    Scoped {
        text: String,
        #[serde(default)]
        applies: NoteScope,
    },
}

impl From<Stored> for ToolNote {
    fn from(stored: Stored) -> Self {
        match stored {
            Stored::Legacy(text) => Self::new(NoteScope::Both, text),
            Stored::Scoped { text, applies } => Self::new(applies, text),
        }
    }
}

impl ToolNote {
    fn new(applies: NoteScope, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            applies,
        }
    }
    pub fn both(text: impl Into<String>) -> Self {
        Self::new(NoteScope::Both, text)
    }
    pub fn uninstall(text: impl Into<String>) -> Self {
        Self::new(NoteScope::Uninstall, text)
    }
    pub fn update(text: impl Into<String>) -> Self {
        Self::new(NoteScope::Update, text)
    }
    pub fn applies_to(&self, operation: Operation) -> bool {
        matches!(
            (self.applies, operation),
            (NoteScope::Both, _)
                | (NoteScope::Uninstall, Operation::Uninstall)
                | (NoteScope::Update, Operation::Update)
        )
    }
}

impl super::ToolInstallation {
    /// Notes for one operation's preview, in recorded order.
    pub fn notes_for(&self, operation: Operation) -> impl Iterator<Item = &str> {
        self.notes
            .iter()
            .filter(move |note| note.applies_to(operation))
            .map(|note| note.text.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_filtered_by_operation() {
        let notes = [
            ToolNote::uninstall("removes binaries"),
            ToolNote::update("compiles source"),
            ToolNote::both("keeps caches"),
        ];
        let shown = |operation| {
            notes
                .iter()
                .filter(|note| note.applies_to(operation))
                .map(|note| note.text.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shown(Operation::Uninstall),
            ["removes binaries", "keeps caches"]
        );
        assert_eq!(
            shown(Operation::Update),
            ["compiles source", "keeps caches"]
        );
        assert!(shown(Operation::Install)
            .iter()
            .all(|text| *text == "keeps caches"));
    }

    #[test]
    fn cached_plain_string_notes_still_load_and_round_trip() {
        let legacy: Vec<ToolNote> = serde_json::from_str(
            r#"["old note", {"text": "scoped", "applies": "Update"}, {"text": "bare"}]"#,
        )
        .unwrap();
        assert_eq!(legacy[0], ToolNote::both("old note"));
        assert_eq!(legacy[1], ToolNote::update("scoped"));
        assert_eq!(legacy[2], ToolNote::both("bare"));
        let json = serde_json::to_string(&legacy).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<ToolNote>>(&json).unwrap(),
            legacy
        );
    }
}
