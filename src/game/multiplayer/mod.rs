//! Local multiplayer identity and session discovery.

mod discovery;
mod protocol;

pub(super) use discovery::{Discovery, Host};
pub(super) use protocol::LocalGame;

use serde::{Deserialize, Serialize};

#[derive(Default)]
pub(super) struct LocalMultiplayer {
    pub(super) host: Option<Host>,
    pub(super) discovery: Option<Discovery>,
}

/// A local multiplayer display name supported by the game's UI font.
#[derive(Clone, Debug, Deserialize, Hash, PartialEq, Eq, Serialize)]
#[serde(from = "String")]
pub struct PlayerName(String);

impl PlayerName {
    pub(super) const MAX_BYTES: usize = 24;

    /// Accepts a nonempty name with up to 24 printable ASCII characters.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let name = text.trim_matches(' ');
        (!name.is_empty() && name.len() <= Self::MAX_BYTES && name.chars().all(display_character))
            .then(|| Self(name.to_owned()))
    }

    pub(super) fn append_input(draft: &mut String, text: &str) {
        draft.extend(
            text.chars()
                .filter(|ch| display_character(*ch))
                .take(Self::MAX_BYTES.saturating_sub(draft.len())),
        );
    }

    /// The text shown to other players.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for PlayerName {
    fn default() -> Self {
        Self("Player".into())
    }
}

impl From<String> for PlayerName {
    fn from(value: String) -> Self {
        Self::parse(&value).unwrap_or_default()
    }
}

// The game's UI font only has printable ASCII glyphs.
const fn display_character(ch: char) -> bool {
    ch.is_ascii_graphic() || ch == ' '
}

#[cfg(test)]
#[path = "../tests/multiplayer.rs"]
mod tests;
