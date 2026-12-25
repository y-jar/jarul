use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Serialize, Deserialize, Default)]
struct PinsFile {
    ids: Vec<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct UsageFile {
    counts: BTreeMap<String, u64>,
}

pub struct State {
    pins: Vec<String>,
    usage: BTreeMap<String, u64>,
    state_dir: Option<PathBuf>,
}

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

    pub fn pins(&self) -> &[String] {
        &self.pins
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pins.iter().any(|p| p == id)
    }

    pub fn pin(&mut self, id: &str) {
        if !self.is_pinned(id) {
            self.pins.push(id.to_owned());
            self.save_pins();
        }
    }

    pub fn unpin(&mut self, id: &str) {
        if let Some(pos) = self.pins.iter().position(|p| p == id) {
            self.pins.remove(pos);
            self.save_pins();
        }
    }

    pub fn usage(&self, id: &str) -> u64 {
        self.usage.get(id).copied().unwrap_or(0)
    }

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
    fn pin_order_is_append_preserving() {
        let mut state = State {
            pins: Vec::new(),
            usage: BTreeMap::new(),
            state_dir: None,
        };
        state.pin("b");
        state.pin("a");
        state.pin("b");
        assert_eq!(state.pins(), &["b".to_owned(), "a".to_owned()]);
        state.unpin("b");
        assert_eq!(state.pins(), &["a".to_owned()]);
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
