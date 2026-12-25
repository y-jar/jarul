//! Discovery of installed applications from `.desktop` files.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use freedesktop_desktop_entry::DesktopEntry;

/// One launchable application, already filtered (no hidden or non-app entries).
#[derive(Clone, Debug)]
pub struct Entry {
    /// Desktop file id, the stable key for favorites and usage counts.
    pub id: String,
    pub name: String,
    pub generic: Option<String>,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub categories: Vec<String>,
    pub icon: Option<String>,
    /// Program and arguments with field codes (`%u` etc.) already removed.
    pub exec: Vec<String>,
    /// The program needs a terminal window (`Terminal=true`).
    pub terminal: bool,
}

fn locale() -> String {
    env::var("LANG").unwrap_or_else(|_| "C".to_owned())
}

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    let home = env::var_os("HOME");
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(dir) = data_home {
        dirs.push(dir);
    }

    let data_dirs = env::var_os("XDG_DATA_DIRS")
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    dirs.extend(
        data_dirs
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
    );

    dirs
}

/// All `.desktop` files under `<dir>/applications`, recursively.
fn walk_applications(dir: &Path) -> Vec<PathBuf> {
    let root = dir.join("applications");
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(current) = stack.pop() {
        let Ok(read) = fs::read_dir(&current) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("desktop") {
                out.push(path);
            }
        }
    }
    out
}

/// Scans every XDG data dir for applications. The first file seen for an id
/// wins (user dirs shadow system ones). Sorted by name.
pub fn discover() -> Vec<Entry> {
    let locale = locale();
    let locales = [locale];
    let mut entries = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for dir in data_dirs() {
        for path in walk_applications(&dir) {
            let Ok(entry) = DesktopEntry::from_path(&path, Some(&locales)) else {
                continue;
            };

            if entry.no_display() || entry.hidden() {
                continue;
            }

            match entry.type_() {
                None | Some("Application") => {}
                Some(_) => continue,
            }

            if !seen.insert(entry.id().to_owned()) {
                continue;
            }

            let name = entry
                .name(&locales)
                .map(|c| c.into_owned())
                .unwrap_or_else(|| entry.id().to_owned());
            let generic = entry.generic_name(&locales).map(|c| c.into_owned());
            let comment = entry.comment(&locales).map(|c| c.into_owned());
            let keywords = entry
                .keywords(&locales)
                .map(|kws| kws.into_iter().map(|c| c.into_owned()).collect())
                .unwrap_or_default();
            let categories = entry
                .categories()
                .map(|cats| cats.into_iter().map(str::to_owned).collect())
                .unwrap_or_default();
            let icon = entry.icon().map(str::to_owned);

            let exec = match entry.parse_exec() {
                Ok(exec) => exec,
                Err(_) => continue,
            };

            entries.push(Entry {
                id: entry.id().to_owned(),
                name,
                generic,
                comment,
                keywords,
                categories,
                icon,
                exec,
                terminal: entry.terminal(),
            });
        }
    }

    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}
