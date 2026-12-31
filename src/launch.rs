//! Starting the chosen application.
//!
//! Three details matter for apps to actually appear:
//!
//! * The child gets its own process group and null stdio, so it keeps running
//!   after the launcher exits and never writes into the launcher's streams.
//! * Entries with `Terminal=true` (btop, nvim, yazi, ...) need a terminal
//!   emulator wrapped around them; run bare they have nowhere to draw.
//! * The launcher closes right after a successful launch, so spawn errors are
//!   reported to the caller instead of being swallowed.

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use crate::entries::Entry;

/// Terminal emulators tried in order when `$TERMINAL` is unset, each with the
/// flag that means "run the rest of the command line".
const TERMINALS: &[(&str, &str)] = &[
    ("alacritty", "-e"),
    ("foot", "-e"),
    ("kitty", "-e"),
    ("wezterm", "start"),
    ("ghostty", "-e"),
    ("konsole", "-e"),
    ("gnome-terminal", "--"),
    ("xterm", "-e"),
];

/// Program and arguments that would be run for `entry`.
///
/// `terminal` is the terminal emulator to wrap terminal apps in, as
/// `(program, run-flag)`; it is only used when the entry asks for one.
pub fn command_line(entry: &Entry, terminal: Option<(&str, &str)>) -> Option<Vec<String>> {
    if entry.exec.is_empty() {
        return None;
    }
    if !entry.terminal {
        return Some(entry.exec.clone());
    }
    let (program, flag) = terminal?;
    let mut line = vec![program.to_owned(), flag.to_owned()];
    line.extend(entry.exec.iter().cloned());
    Some(line)
}

/// Finds a terminal emulator: `$TERMINAL` first, then the first installed one
/// from [`TERMINALS`].
fn find_terminal() -> Option<(String, String)> {
    if let Some(custom) = std::env::var_os("TERMINAL") {
        let custom = custom.to_string_lossy().into_owned();
        if !custom.is_empty() {
            return Some((custom, "-e".to_owned()));
        }
    }
    TERMINALS
        .iter()
        .find(|(program, _)| is_on_path(program))
        .map(|(program, flag)| ((*program).to_owned(), (*flag).to_owned()))
}

fn is_on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false)
}

/// Starts `entry` detached from the launcher.
pub fn launch(entry: &Entry) -> Result<(), String> {
    let terminal = if entry.terminal {
        find_terminal()
    } else {
        None
    };
    let terminal_ref = terminal.as_ref().map(|(p, f)| (p.as_str(), f.as_str()));
    let line = command_line(entry, terminal_ref).ok_or_else(|| {
        if entry.exec.is_empty() {
            "empty Exec line".to_owned()
        } else {
            "needs a terminal emulator (set $TERMINAL)".to_owned()
        }
    })?;

    let (program, args) = line.split_first().ok_or("empty command")?;
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// Spawns a shell command detached from the launcher, so it keeps running
/// after jarul exits. This backs `on_output = "none"` sub actions: the command
/// owns its own output, side effects and failure reporting, and jarul observes
/// nothing (it has already closed by the time the command does its work).
///
/// `selection` and `query` are handed to the command as environment variables
/// (`JARUL_SELECTION`, `JARUL_QUERY`), never interpolated into the command
/// line, so quoting stays the shell's problem.
pub fn spawn_shell(command: &str, selection: &str, query: &str) -> Result<(), String> {
    Command::new("sh")
        .arg("-c")
        .arg(command)
        .env("JARUL_SELECTION", selection)
        .env("JARUL_QUERY", query)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(|_| ())
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(exec: &[&str], terminal: bool) -> Entry {
        Entry {
            id: "x".to_owned(),
            name: "X".to_owned(),
            generic: None,
            comment: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            icon: None,
            exec: exec.iter().map(|s| (*s).to_owned()).collect(),
            terminal,
        }
    }

    #[test]
    fn plain_app_runs_as_is() {
        let line = command_line(&entry(&["blender", "-b"], false), None);
        assert_eq!(line, Some(vec!["blender".to_owned(), "-b".to_owned()]));
    }

    #[test]
    fn terminal_app_is_wrapped() {
        let line = command_line(&entry(&["btop"], true), Some(("alacritty", "-e")));
        assert_eq!(
            line,
            Some(vec![
                "alacritty".to_owned(),
                "-e".to_owned(),
                "btop".to_owned()
            ])
        );
    }

    #[test]
    fn terminal_app_without_terminal_fails() {
        assert_eq!(command_line(&entry(&["btop"], true), None), None);
    }

    #[test]
    fn empty_exec_fails() {
        assert_eq!(command_line(&entry(&[], false), None), None);
    }
}
