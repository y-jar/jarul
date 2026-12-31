//! Persistent launcher state: favorites and per-app launch counts.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::paths;

/// On-disk shape of `favorites` (kept in `pins.toml` for compatibility with
/// versions that called favorites "pins").
#[derive(Serialize, Deserialize, Default)]
struct PinsFile {
    ids: Vec<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct UsageFile {
    counts: BTreeMap<String, u64>,
}

/// Persistent user state: favorites (ordered) and launch counts.
///
/// Writes are atomic (temp file + rename). A missing state directory makes
/// the state in-memory only.
pub struct State {
    pins: Vec<String>,
    usage: BTreeMap<String, u64>,
    state_dir: Option<PathBuf>,
}

/// Reads a TOML file, returning the default on any problem (reported on stderr
/// when the file exists but is malformed).
fn load_toml<T: for<'de> Deserialize<'de> + Default>(path: &PathBuf) -> T {
    match fs::read_to_string(path) {
        Ok(text) => match toml::from_str(&text) {
            Ok(value) => value,
            Err(err) => {
                eprintln!(
                    "jarul: could not parse {} ({err}); starting empty",
                    path.display()
                );
                T::default()
            }
        },
        Err(_) => T::default(),
    }
}

/// Writes `text` to a temp file then renames it over `path`, so a crash never
/// leaves a half-written state file.
fn write_atomic(path: &PathBuf, text: &str) {
    let Some(dir) = path.parent() else { return };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, text).is_err() {
        return;
    }
    let _ = fs::rename(&tmp, path);
}

impl State {
    pub fn load() -> State {
        let state_dir = paths::state_dir();
        let (pins, usage) = match &state_dir {
            Some(dir) => {
                let pins = load_toml::<PinsFile>(&dir.join("pins.toml")).ids;
                let usage = load_toml::<UsageFile>(&dir.join("usage.toml")).counts;
                (pins, usage)
            }
            None => (Vec::new(), BTreeMap::new()),
        };
        State {
            pins,
            usage,
            state_dir,
        }
    }

    /// In-memory state for deterministic render tests; never touches disk.
    #[cfg(test)]
    pub(crate) fn fixture(favorites: &[&str], usage: &[(&str, u64)]) -> State {
        State {
            pins: favorites.iter().map(|id| (*id).to_owned()).collect(),
            usage: usage
                .iter()
                .map(|(id, count)| ((*id).to_owned(), *count))
                .collect(),
            state_dir: None,
        }
    }

    /// Favorite ids in the order they were added.
    pub fn favorites(&self) -> &[String] {
        &self.pins
    }

    pub fn is_favorite(&self, id: &str) -> bool {
        self.pins.iter().any(|p| p == id)
    }

    /// Adds `id` to the end of the favorites (no-op if already present).
    pub fn favorite(&mut self, id: &str) {
        if !self.is_favorite(id) {
            self.pins.push(id.to_owned());
            self.save_pins();
        }
    }

    /// Removes `id` from the favorites.
    pub fn unfavorite(&mut self, id: &str) {
        if let Some(pos) = self.pins.iter().position(|p| p == id) {
            self.pins.remove(pos);
            self.save_pins();
        }
    }

    /// Removes every favorite.
    pub fn clear_favorites(&mut self) {
        if !self.pins.is_empty() {
            self.pins.clear();
            self.save_pins();
        }
    }

    /// Moves the favorite at index `from` to index `to`, reordering the list
    /// and saving. An out-of-range `from` is a no-op; `to` is clamped to the
    /// last position; `from == to` does nothing.
    pub fn move_favorite(&mut self, from: usize, to: usize) {
        if from >= self.pins.len() || from == to {
            return;
        }
        let to = to.min(self.pins.len() - 1);
        let id = self.pins.remove(from);
        self.pins.insert(to, id);
        self.save_pins();
    }

    /// How many times `id` has been launched.
    pub fn usage(&self, id: &str) -> u64 {
        self.usage.get(id).copied().unwrap_or(0)
    }

    /// Records one launch of `id`.
    pub fn bump(&mut self, id: &str) {
        *self.usage.entry(id.to_owned()).or_insert(0) += 1;
        self.save_usage();
    }

    fn save_pins(&self) {
        let Some(dir) = &self.state_dir else { return };
        let text = match toml::to_string(&PinsFile {
            ids: self.pins.clone(),
        }) {
            Ok(text) => text,
            Err(_) => return,
        };
        write_atomic(&dir.join("pins.toml"), &text);
    }

    fn save_usage(&self) {
        let Some(dir) = &self.state_dir else { return };
        let text = match toml::to_string(&UsageFile {
            counts: self.usage.clone(),
        }) {
            Ok(text) => text,
            Err(_) => return,
        };
        write_atomic(&dir.join("usage.toml"), &text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorite_order_is_append_preserving() {
        let mut state = State {
            pins: Vec::new(),
            usage: BTreeMap::new(),
            state_dir: None,
        };
        state.favorite("b");
        state.favorite("a");
        state.favorite("b");
        assert_eq!(state.favorites(), &["b".to_owned(), "a".to_owned()]);
        state.unfavorite("b");
        assert_eq!(state.favorites(), &["a".to_owned()]);
    }

    #[test]
    fn clear_favorites_empties_list() {
        let mut state = State {
            pins: vec!["a".to_owned()],
            usage: BTreeMap::new(),
            state_dir: None,
        };
        state.clear_favorites();
        assert!(state.favorites().is_empty());
    }

    #[test]
    fn move_favorite_reorders_and_clamps() {
        let mut state = State {
            pins: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
            usage: BTreeMap::new(),
            state_dir: None,
        };
        // Move first to last, then back.
        state.move_favorite(0, 2);
        assert_eq!(
            state.favorites(),
            &["b".to_owned(), "c".to_owned(), "a".to_owned()]
        );
        state.move_favorite(2, 0);
        assert_eq!(
            state.favorites(),
            &["a".to_owned(), "b".to_owned(), "c".to_owned()]
        );
        // Out-of-range `from` is a no-op.
        state.move_favorite(5, 0);
        assert_eq!(
            state.favorites(),
            &["a".to_owned(), "b".to_owned(), "c".to_owned()]
        );
        // `to` clamps to the last index.
        state.move_favorite(0, 99);
        assert_eq!(
            state.favorites(),
            &["b".to_owned(), "c".to_owned(), "a".to_owned()]
        );
    }

    #[test]
    fn usage_bump_counts() {
        let mut state = State {
            pins: Vec::new(),
            usage: BTreeMap::new(),
            state_dir: None,
        };
        assert_eq!(state.usage("x"), 0);
        state.bump("x");
        state.bump("x");
        assert_eq!(state.usage("x"), 2);
    }
}
