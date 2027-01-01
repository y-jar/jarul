//! User-authored submenus: `~/.config/jarul/subs/*.toml`.
//!
//! Each file is one menu; the filename without its extension is the menu's id,
//! used for ordering (alphabetical) and for `submenu` references. Menus are
//! read at startup and parsed leniently, mirroring [`crate::config`]: a
//! malformed file is reported on stderr and skipped, so the launcher always
//! starts. jarul never writes these files; they live in `.config/` (the user's),
//! unlike favorites which live in `.local/state/` (jarul's).
//!
//! # Schema
//!
//! ```toml
//! [menu]
//! title = "Network"      # required
//! # layout = "grid"      # optional, overrides the global layout
//! # columns = 4          # optional, 1..=16
//!
//! [[item]]
//! label = "Show time"    # required
//! # icon = "preferences-system-time"   # optional
//! # widget = "text"      # required for on_output = "widget"
//! action.type = "shell"        # launch | command | submenu | shell
//! action.command = "date"
//! action.on_output = "message" # shell only: none | message | view | widget | stream
//! action.timeout_ms = 5000     # shell only: per-run/total deadline; ignored under none
//! # action.refresh_ms = 2000   # widget only: re-run interval (>= 100)
//! ```
//!
//! Action fields use dotted keys (`action.type = ...`) rather than an `[action]`
//! table header: a bare `[action]` would be root-level in TOML and collide
//! across items, while dotted keys nest cleanly inside each `[[item]]`.
//!
//! # Shell action semantics
//!
//! The `on_output` modes behave differently, because of who is alive to
//! observe the command:
//!
//! * `none`: jarul spawns the command detached (`sh -c`) and exits. It captures
//!   nothing: no stdout, no exit code, no timeout, no one-at-a-time tracking.
//!   The command is fully responsible for its own output, side effects, and
//!   failure reporting. (`timeout_ms` set alongside `none` is warned about.)
//! * `message` / `view`: jarul stays open, runs the command on a background
//!   thread, and observes stdout (capped), the exit code (non-zero shows a
//!   failure), and `timeout_ms` (kills the command when it expires).
//! * `widget` (`widget = "text"`): a live text value in the item's tile. Runs
//!   only while visible in the open menu view; `refresh_ms` re-runs it on that
//!   interval (minimum 100 ms), and an omitted `timeout_ms` defaults to 5000 ms
//!   per run.
//! * `stream`: a long-running command whose stdout is shown live in the view
//!   panel (tail-capped) until Esc/Enter or optional `timeout_ms`.
//!
//! See `subs-design.md` for the full rationale.

use std::fs;
use std::path::PathBuf;

use crate::config::Layout;
use crate::paths;

/// How a `shell` action's result is surfaced. See the module docs for what each
/// mode does and does not observe.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputMode {
    /// Spawn detached and close; jarul observes nothing. Fire-and-forget.
    None,
    /// The first line of stdout (or the failure) in the message row.
    Message,
    /// Scrollable output in a panel after the command exits.
    View,
    /// Live text value on the item's tile; requires `widget = "text"`.
    Widget,
    /// Long-running command whose stdout updates a live view panel.
    Stream,
}

/// What a menu item does when activated.
#[derive(Clone, Debug)]
pub enum SubAction {
    /// Launch the desktop entry whose stable id is `id`.
    Launch { id: String },
    /// Run a built-in `:` command line such as `"columns 4"`, as if typed.
    Command { line: String },
    /// Drill into another menu by id.
    Submenu { menu: String },
    /// Cosmetic full-width divider; never selectable.
    Separator,
    /// Fuzzy-finder over newline-delimited output of `command`; selecting a
    /// line runs `select` as a detached shell command with JARUL_SELECTION and
    /// JARUL_QUERY.
    Search {
        command: String,
        prompt: String,
        select: String,
        timeout_ms: Option<u64>,
    },
    /// Ask for one line of text, then run `command` detached with
    /// JARUL_SELECTION set to the entered text and JARUL_QUERY to the
    /// pre-prompt query.
    Prompt { command: String, prompt: String },
    /// Run a shell command via `sh -c`. See the module docs for `on_output`.
    Shell {
        command: String,
        on_output: OutputMode,
        /// Deadline for `message`/`view`/`widget` runs or total `stream`
        /// lifetime; ignored under `none`.
        timeout_ms: Option<u64>,
        /// Widget re-run interval in milliseconds (>= 100); widget only.
        refresh_ms: Option<u64>,
    },
}

/// One entry in a menu.
#[derive(Clone, Debug)]
pub struct SubItem {
    pub label: String,
    pub icon: Option<String>,
    /// Widget display type; currently only `Some("text")`, valid with
    /// `on_output = "widget"`.
    pub widget: Option<String>,
    pub action: SubAction,
}

/// One menu: its id (the filename stem), title, optional layout overrides, and
/// the items it lists.
#[derive(Clone, Debug)]
pub struct Sub {
    /// Filename without extension; the stable key for ordering and references.
    pub id: String,
    pub title: String,
    /// Overrides the global layout for this menu, when set.
    pub layout: Option<Layout>,
    /// Overrides the global column count for this menu, when set.
    pub columns: Option<u32>,
    pub items: Vec<SubItem>,
}

impl Sub {
    /// Parse one subs file. Returns the menu plus any non-fatal notes, or `None`
    /// (with the reason as a note) when the file is malformed and should be
    /// skipped. Never panics; mirrors [`crate::config::Config::parse`].
    pub fn parse(text: &str, id: &str) -> (Option<Sub>, Vec<String>) {
        let mut notes = Vec::new();
        let table = match text.parse::<toml::Table>() {
            Ok(table) => table,
            Err(err) => {
                notes.push(format!("could not parse TOML ({err}); skipping menu"));
                return (None, notes);
            }
        };

        let Some(menu) = table.get("menu").and_then(|m| m.as_table()) else {
            notes.push("missing [menu] table; skipping menu".to_owned());
            return (None, notes);
        };
        let Some(title) = menu.get("title").and_then(|t| t.as_str()) else {
            notes.push("[menu] is missing a string `title`; skipping menu".to_owned());
            return (None, notes);
        };

        let layout = match menu.get("layout") {
            None => None,
            Some(value) => match value.as_str() {
                Some("grid") => Some(Layout::Grid),
                Some("list") => Some(Layout::List),
                _ => {
                    notes
                        .push("`[menu] layout` must be \"grid\" or \"list\"; skipping menu".into());
                    return (None, notes);
                }
            },
        };

        let columns = match menu.get("columns") {
            None => None,
            Some(value) => match value.as_integer() {
                Some(n) if (1..=16).contains(&n) => Some(n as u32),
                _ => {
                    notes.push(
                        "`[menu] columns` must be an integer in 1..=16; skipping menu".into(),
                    );
                    return (None, notes);
                }
            },
        };

        let mut items = Vec::new();
        match table.get("item") {
            // No `item` key at all: a valid menu with no items.
            None => {}
            // Present but not a list of tables: a config mistake worth a note.
            Some(value) => {
                let Some(raw_items) = value.as_array() else {
                    notes
                        .push("`item` must be a list of [[item]] tables; skipping menu".to_owned());
                    return (None, notes);
                };
                for (index, raw) in raw_items.iter().enumerate() {
                    let Some(item) = raw.as_table() else {
                        notes.push(format!("item #{index} is not a table; skipping menu"));
                        return (None, notes);
                    };
                    match parse_item(item) {
                        Ok(item) => items.push(item),
                        Err(reason) => {
                            notes.push(format!("item #{index}: {reason}; skipping menu"));
                            return (None, notes);
                        }
                    }
                }
            }
        }

        // A timeout under `none` is meaningless (jarul exits after spawning, so
        // nothing enforces the deadline); flag it but keep the menu.
        for item in &items {
            if let SubAction::Shell {
                on_output: OutputMode::None,
                timeout_ms: Some(_),
                ..
            } = &item.action
            {
                notes.push(format!(
                    "item `{}`: timeout_ms is ignored when on_output = \"none\"",
                    item.label
                ));
            }
        }

        let sub = Sub {
            id: id.to_owned(),
            title: title.to_owned(),
            layout,
            columns,
            items,
        };
        (Some(sub), notes)
    }
}

/// Parse one `[[item]]` table; `Err` carries a human-readable reason.
fn parse_item(item: &toml::Table) -> Result<SubItem, String> {
    if let Some(value) = item.get("separator") {
        let separator = value
            .as_bool()
            .ok_or_else(|| "`separator` must be a boolean".to_owned())?;
        if separator {
            return Ok(SubItem {
                label: String::new(),
                icon: None,
                widget: None,
                action: SubAction::Separator,
            });
        }
    }
    let label = required_str(item, "label")?;
    let icon = optional_str(item, "icon")?;
    let widget = optional_str(item, "widget")?;
    let action = match item.get("action").and_then(|a| a.as_table()) {
        Some(action) => parse_action(action)?,
        None => return Err("missing action; each item needs an action.type field".to_owned()),
    };
    match &action {
        SubAction::Shell {
            on_output: OutputMode::Widget,
            ..
        } => match widget.as_deref() {
            Some("text") => {}
            Some(other) => {
                return Err(format!(
                    "unsupported widget `{other}` (only \"text\" is supported)"
                ))
            }
            None => return Err("on_output = \"widget\" requires widget = \"text\"".to_owned()),
        },
        _ => {
            if widget.is_some() {
                return Err("`widget` is only valid with on_output = \"widget\"".to_owned());
            }
        }
    }
    let has_refresh = item
        .get("action")
        .and_then(|value| value.as_table())
        .is_some_and(|action| action.contains_key("refresh_ms"));
    if has_refresh
        && !matches!(
            &action,
            SubAction::Shell {
                on_output: OutputMode::Widget,
                ..
            }
        )
    {
        return Err("`refresh_ms` is only valid with on_output = \"widget\"".to_owned());
    }
    Ok(SubItem {
        label,
        icon,
        widget,
        action,
    })
}

/// Parse an `[action]` table; `Err` carries a human-readable reason.
fn parse_action(action: &toml::Table) -> Result<SubAction, String> {
    let kind = required_str(action, "type")?;
    match kind.as_str() {
        "launch" => Ok(SubAction::Launch {
            id: required_str(action, "id")?,
        }),
        "command" => Ok(SubAction::Command {
            line: required_str(action, "command")?,
        }),
        "submenu" => Ok(SubAction::Submenu {
            menu: required_str(action, "menu")?,
        }),
        "prompt" => {
            let command = required_str(action, "command")?;
            let prompt = optional_str(action, "prompt")?.unwrap_or_else(|| "Enter text".to_owned());
            Ok(SubAction::Prompt { command, prompt })
        }
        "search" => {
            let command = required_str(action, "command")?;
            let prompt =
                optional_str(action, "prompt")?.unwrap_or_else(|| "Search files".to_owned());
            let select = required_str(action, "select")?;
            let timeout_ms = match action.get("timeout_ms") {
                None => None,
                Some(value) => match value.as_integer() {
                    Some(n) if n >= 0 => Some(n as u64),
                    _ => return Err("`timeout_ms` must be a non-negative integer".into()),
                },
            };
            Ok(SubAction::Search {
                command,
                prompt,
                select,
                timeout_ms,
            })
        }
        "shell" => {
            let command = required_str(action, "command")?;
            let on_output = match action.get("on_output") {
                None => OutputMode::None,
                Some(value) => match value.as_str() {
                    Some("none") => OutputMode::None,
                    Some("message") => OutputMode::Message,
                    Some("view") => OutputMode::View,
                    Some("widget") => OutputMode::Widget,
                    Some("stream") => OutputMode::Stream,
                    _ => {
                        return Err(
                            "`on_output` must be \"none\", \"message\", \"view\", \"widget\", or \"stream\""
                                .into(),
                        )
                    }
                },
            };
            let timeout_ms = match action.get("timeout_ms") {
                None => None,
                Some(value) => match value.as_integer() {
                    Some(n) if n >= 0 => Some(n as u64),
                    _ => return Err("`timeout_ms` must be a non-negative integer".into()),
                },
            };
            let refresh_ms = match action.get("refresh_ms") {
                None => None,
                Some(value) => match value.as_integer() {
                    Some(n) if n >= 100 => Some(n as u64),
                    Some(_) => return Err("`refresh_ms` must be at least 100 ms".into()),
                    None => return Err("`refresh_ms` must be an integer".into()),
                },
            };
            Ok(SubAction::Shell {
                command,
                on_output,
                timeout_ms,
                refresh_ms,
            })
        }
        other => Err(format!(
            "unknown action type `{other}` (expected launch, command, submenu, or shell)"
        )),
    }
}

/// A string field that must be present.
fn required_str(table: &toml::Table, key: &str) -> Result<String, String> {
    table
        .get(key)
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("`{key}` is missing or not a string"))
}

/// A string field that may be absent, but must be a string when present.
fn optional_str(table: &toml::Table, key: &str) -> Result<Option<String>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .map(str::to_owned)
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a string when present")),
    }
}

/// Check that every `submenu` reference names a menu that loaded. Returns
/// warnings; the menus are kept regardless (what a dangling reference does at
/// activation time is a UI concern, handled in Phase B).
pub fn validate(menus: &[Sub]) -> Vec<String> {
    let loaded: Vec<&str> = menus.iter().map(|m| m.id.as_str()).collect();
    let mut warnings = Vec::new();
    for menu in menus {
        for item in &menu.items {
            if let SubAction::Submenu { menu: target } = &item.action {
                if !loaded.contains(&target.as_str()) {
                    warnings.push(format!(
                        "menu `{}`: item `{}` references submenu `{target}`, which did not load",
                        menu.id, item.label
                    ));
                }
            }
        }
    }
    warnings
}

/// Read every `~/.config/jarul/subs/*.toml` in filename order. A missing
/// directory is not an error (there are simply no menus); a malformed file is
/// reported on stderr and skipped.
pub fn load() -> Vec<Sub> {
    let Some(dir) = paths::subs_dir() else {
        return Vec::new();
    };
    let directory = match fs::read_dir(&dir) {
        Ok(directory) => directory,
        // A missing subs/ directory is the normal "no subs configured" case;
        // anything else (permissions, I/O) is worth saying out loud.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            eprintln!("jarul: could not read {}: {err}", dir.display());
            return Vec::new();
        }
    };

    let mut files: Vec<PathBuf> = directory
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("toml"))
        .collect();
    files.sort();

    let mut menus = Vec::new();
    for path in files {
        let Some(id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("jarul: could not read {}: {err}; skipping", path.display());
                continue;
            }
        };
        let (menu, notes) = Sub::parse(&text, &id);
        for note in notes {
            eprintln!("jarul: {}: {note}", path.display());
        }
        if let Some(menu) = menu {
            menus.push(menu);
        }
    }

    for warning in validate(&menus) {
        eprintln!("jarul: {warning}");
    }
    menus
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Layout;

    #[test]
    fn valid_menu_parses_every_action_type() {
        let text = r#"
[menu]
title = "Network"
layout = "grid"
columns = 4

[[item]]
label = "Restart wifi"
icon = "network-wireless"
action.type = "shell"
action.command = "nmcli radio wifi off"
action.on_output = "none"

[[item]]
label = "Show time"
action.type = "shell"
action.command = "date"
action.on_output = "message"
action.timeout_ms = 5000

[[item]]
label = "Firefox"
action.type = "launch"
action.id = "firefox"

[[item]]
label = "Columns"
action.type = "command"
action.command = "columns 4"

[[item]]
label = "More"
action.type = "submenu"
action.menu = "net-advanced"
"#;
        let (sub, notes) = Sub::parse(text, "net");
        assert!(notes.is_empty(), "{notes:?}");
        let sub = sub.expect("a valid menu must parse");
        assert_eq!(sub.id, "net");
        assert_eq!(sub.title, "Network");
        assert_eq!(sub.layout, Some(Layout::Grid));
        assert_eq!(sub.columns, Some(4));
        assert_eq!(sub.items.len(), 5);

        assert_eq!(sub.items[0].label, "Restart wifi");
        assert_eq!(sub.items[0].icon.as_deref(), Some("network-wireless"));
        assert!(matches!(
            &sub.items[0].action,
            SubAction::Shell {
                on_output: OutputMode::None,
                timeout_ms: None,
                ..
            }
        ));
        assert!(matches!(
            &sub.items[1].action,
            SubAction::Shell {
                on_output: OutputMode::Message,
                timeout_ms: Some(5000),
                ..
            }
        ));
        assert!(matches!(
            &sub.items[2].action,
            SubAction::Launch { id } if id == "firefox"
        ));
        assert!(matches!(
            &sub.items[3].action,
            SubAction::Command { line } if line == "columns 4"
        ));
        assert!(matches!(
            &sub.items[4].action,
            SubAction::Submenu { menu } if menu == "net-advanced"
        ));
    }

    #[test]
    fn on_output_defaults_to_none_when_omitted() {
        let text = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\naction.type = \"shell\"\naction.command = \"true\"\n";
        let (sub, notes) = Sub::parse(text, "x");
        assert!(notes.is_empty(), "{notes:?}");
        let sub = sub.unwrap();
        assert!(matches!(
            &sub.items[0].action,
            SubAction::Shell {
                on_output: OutputMode::None,
                ..
            }
        ));
    }

    #[test]
    fn timeout_under_none_is_a_note_not_an_error() {
        let text = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"Fire\"\naction.type = \"shell\"\naction.command = \"true\"\naction.on_output = \"none\"\naction.timeout_ms = 8000\n";
        let (sub, notes) = Sub::parse(text, "x");
        assert!(
            sub.is_some(),
            "a meaningless timeout must not skip the menu"
        );
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("timeout_ms"), "{notes:?}");
    }

    #[test]
    fn empty_menu_is_valid() {
        let (sub, notes) = Sub::parse("[menu]\ntitle = \"Empty\"\n", "empty");
        assert!(notes.is_empty(), "{notes:?}");
        let sub = sub.unwrap();
        assert_eq!(sub.title, "Empty");
        assert!(sub.items.is_empty());
        assert_eq!(sub.layout, None);
        assert_eq!(sub.columns, None);
    }

    #[test]
    fn broken_toml_is_skipped() {
        let (sub, notes) = Sub::parse("[menu\ntitle =", "bad");
        assert!(sub.is_none());
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("could not parse"), "{notes:?}");
    }

    #[test]
    fn missing_menu_or_title_is_skipped() {
        let (sub, _) = Sub::parse("[[item]]\nlabel = \"a\"\n", "x");
        assert!(sub.is_none(), "no [menu] table must skip");
        let (sub, notes) = Sub::parse("[menu]\nfoo = 1\n", "x");
        assert!(sub.is_none(), "no title must skip");
        assert!(notes[0].contains("title"), "{notes:?}");
    }

    #[test]
    fn bad_item_is_skipped_with_a_reason() {
        let (sub, notes) = Sub::parse("[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\n", "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("action.type"), "{notes:?}");

        let text = "[menu]\ntitle = \"X\"\n[[item]]\naction.type = \"launch\"\naction.id = \"x\"\n";
        let (sub, notes) = Sub::parse(text, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("label"), "{notes:?}");
    }

    #[test]
    fn wrong_typed_item_key_is_reported_not_silently_empty() {
        // A root-level `item` that is not a list of tables (e.g. a stray
        // `item = "oops"` instead of `[[item]]`) must surface as a note, not a
        // silently-empty menu. `item` lives at the document root, beside `[menu]`.
        let (sub, notes) = Sub::parse("item = \"oops\"\n[menu]\ntitle = \"X\"\n", "x");
        assert!(sub.is_none());
        assert!(notes.iter().any(|n| n.contains("[[item]]")), "{notes:?}");
    }

    #[test]
    fn unknown_action_type_is_skipped() {
        let text = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\naction.type = \"run\"\naction.command = \"x\"\n";
        let (sub, notes) = Sub::parse(text, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("unknown action type"), "{notes:?}");
    }

    #[test]
    fn invalid_enum_values_are_skipped() {
        let text = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\naction.type = \"shell\"\naction.command = \"x\"\naction.on_output = \"wat\"\n";
        let (sub, notes) = Sub::parse(text, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("on_output"), "{notes:?}");

        let (sub, notes) = Sub::parse("[menu]\ntitle = \"X\"\nlayout = \"wat\"\n", "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("layout"), "{notes:?}");
    }

    #[test]
    fn widget_and_stream_modes_parse() {
        let text = r#"
[menu]
title = "Live"

[[item]]
label = "Disk"
widget = "text"
action.type = "shell"
action.command = "df -h /"
action.on_output = "widget"
action.refresh_ms = 2000

[[item]]
label = "Memory"
action.type = "shell"
action.command = "top -b"
action.on_output = "stream"
action.timeout_ms = 10000
"#;
        let (sub, notes) = Sub::parse(text, "live");
        assert!(notes.is_empty(), "{notes:?}");
        let sub = sub.expect("valid menu");
        assert_eq!(sub.items[0].widget.as_deref(), Some("text"));
        match &sub.items[0].action {
            SubAction::Shell {
                on_output,
                refresh_ms,
                ..
            } => {
                assert_eq!(*on_output, OutputMode::Widget);
                assert_eq!(*refresh_ms, Some(2000));
            }
            other => panic!("unexpected action {other:?}"),
        }
        assert!(matches!(
            &sub.items[1].action,
            SubAction::Shell {
                on_output: OutputMode::Stream,
                refresh_ms: None,
                ..
            }
        ));
    }

    #[test]
    fn widget_configuration_errors_are_reported() {
        let missing = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\naction.type = \"shell\"\naction.command = \"x\"\naction.on_output = \"widget\"\n";
        let (sub, notes) = Sub::parse(missing, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("requires widget"), "{notes:?}");

        let unsupported = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\nwidget = \"bar\"\naction.type = \"shell\"\naction.command = \"x\"\naction.on_output = \"widget\"\n";
        let (sub, notes) = Sub::parse(unsupported, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("unsupported widget"), "{notes:?}");

        let misplaced = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\nwidget = \"text\"\naction.type = \"shell\"\naction.command = \"x\"\naction.on_output = \"message\"\n";
        let (sub, notes) = Sub::parse(misplaced, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("only valid"), "{notes:?}");

        let too_fast = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\nwidget = \"text\"\naction.type = \"shell\"\naction.command = \"x\"\naction.on_output = \"widget\"\naction.refresh_ms = 99\n";
        let (sub, notes) = Sub::parse(too_fast, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("at least 100"), "{notes:?}");

        let misplaced_refresh = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\naction.type = \"shell\"\naction.command = \"x\"\naction.on_output = \"view\"\naction.refresh_ms = 2000\n";
        let (sub, notes) = Sub::parse(misplaced_refresh, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("refresh_ms"), "{notes:?}");
    }

    #[test]
    fn separator_item_parses_without_label_or_action() {
        let text = "[menu]\ntitle = \"X\"\n[[item]]\nseparator = true\n";
        let (sub, notes) = Sub::parse(text, "x");
        assert!(notes.is_empty(), "{notes:?}");
        let sub = sub.expect("valid menu");
        assert_eq!(sub.items.len(), 1);
        assert!(matches!(sub.items[0].action, SubAction::Separator));

        let (sub, notes) = Sub::parse(
            "[menu]\ntitle = \"X\"\n[[item]]\nseparator = \"yes\"\n",
            "x",
        );
        assert!(sub.is_none());
        assert!(notes[0].contains("separator"), "{notes:?}");
    }

    #[test]
    fn search_action_parses_and_requires_command_and_select() {
        let text = r#"
[menu]
title = "Find"

[[item]]
label = "Files"
icon = "system-search"
action.type = "search"
action.command = "fd --type f . ~"
action.select = "xdg-open \"$JARUL_SELECTION\""
action.timeout_ms = 5000
"#;
        let (sub, notes) = Sub::parse(text, "find");
        assert!(notes.is_empty(), "{notes:?}");
        let sub = sub.expect("valid menu");
        match &sub.items[0].action {
            SubAction::Search {
                command,
                prompt,
                select,
                timeout_ms,
            } => {
                assert_eq!(command, "fd --type f . ~");
                assert_eq!(prompt, "Search files");
                assert!(select.contains("JARUL_SELECTION"));
                assert_eq!(*timeout_ms, Some(5000));
            }
            other => panic!("unexpected action {other:?}"),
        }

        let missing_select = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\naction.type = \"search\"\naction.command = \"fd .\"\n";
        let (sub, notes) = Sub::parse(missing_select, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("select"), "{notes:?}");

        let custom_prompt = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"a\"\naction.type = \"search\"\naction.command = \"fd .\"\naction.prompt = \"Find stuff\"\naction.select = \"true\"\n";
        let (sub, _) = Sub::parse(custom_prompt, "x");
        match &sub.unwrap().items[0].action {
            SubAction::Search { prompt, .. } => assert_eq!(prompt, "Find stuff"),
            other => panic!("unexpected action {other:?}"),
        }
    }

    #[test]
    fn prompt_action_parses_with_default_and_custom_prompt() {
        let text = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"Notify\"\naction.type = \"prompt\"\naction.command = \"notify-send hi \\\"$JARUL_SELECTION\\\"\"\n";
        let (sub, notes) = Sub::parse(text, "x");
        assert!(notes.is_empty(), "{notes:?}");
        match &sub.unwrap().items[0].action {
            SubAction::Prompt { command, prompt } => {
                assert!(command.contains("JARUL_SELECTION"));
                assert_eq!(prompt, "Enter text");
            }
            other => panic!("unexpected action {other:?}"),
        }

        let custom = "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"Notify\"\naction.type = \"prompt\"\naction.prompt = \"Message\"\naction.command = \"true\"\n";
        let (sub, _) = Sub::parse(custom, "x");
        match &sub.unwrap().items[0].action {
            SubAction::Prompt { prompt, .. } => assert_eq!(prompt, "Message"),
            other => panic!("unexpected action {other:?}"),
        }

        let missing =
            "[menu]\ntitle = \"X\"\n[[item]]\nlabel = \"Notify\"\naction.type = \"prompt\"\n";
        let (sub, notes) = Sub::parse(missing, "x");
        assert!(sub.is_none());
        assert!(notes[0].contains("command"), "{notes:?}");
    }

    #[test]
    fn dangling_submenu_reference_is_reported() {
        let menus = vec![
            menu_with("net", vec![submenu_item("More", "ghost")]),
            menu_with("real", vec![]),
        ];
        let warnings = validate(&menus);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("ghost"), "{warnings:?}");
    }

    #[test]
    fn resolved_submenu_reference_is_silent() {
        let menus = vec![
            menu_with("net", vec![submenu_item("More", "real")]),
            menu_with("real", vec![]),
        ];
        assert!(validate(&menus).is_empty());
    }

    fn menu_with(id: &str, items: Vec<SubItem>) -> Sub {
        Sub {
            id: id.to_owned(),
            title: id.to_owned(),
            layout: None,
            columns: None,
            items,
        }
    }

    fn submenu_item(label: &str, target: &str) -> SubItem {
        SubItem {
            label: label.to_owned(),
            icon: None,
            widget: None,
            action: SubAction::Submenu {
                menu: target.to_owned(),
            },
        }
    }
}
