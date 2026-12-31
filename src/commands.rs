//! Search-bar commands: type `:` followed by a command name.
//!
//! To add a command:
//! 1. Add a variant to [`Command`].
//! 2. Add a row to [`COMMANDS`] (name, aliases, usage, summary). The help
//!    screen and the live suggestion list are generated from that table.
//! 3. Map the name to the variant in [`build`].
//! 4. Handle the variant in `App::run_command` (`src/app.rs`).

use crate::config::Layout;

/// Character that switches the search bar into command mode.
pub const PREFIX: char = ':';

/// Documentation row for one command.
pub struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    /// Example invocation shown in help, without the prefix.
    pub usage: &'static str,
    pub summary: &'static str,
}

/// Every command, in the order shown in help.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "help",
        aliases: &["h", "?"],
        usage: "help",
        summary: "show key bindings and commands",
    },
    CommandSpec {
        name: "layout",
        aliases: &[],
        usage: "layout grid|list",
        summary: "switch between grid and list (this session only)",
    },
    CommandSpec {
        name: "columns",
        aliases: &["cols"],
        usage: "columns 1..16",
        summary: "set tiles per grid row (this session only)",
    },
    CommandSpec {
        name: "clear-favorites",
        aliases: &[],
        usage: "clear-favorites",
        summary: "remove every favorite",
    },
    CommandSpec {
        name: "reorder",
        aliases: &[],
        usage: "reorder",
        summary: "drag favorites (or h/l) into a new order",
    },
    CommandSpec {
        name: "menu",
        aliases: &[],
        usage: "menu",
        summary: "open the subs menus",
    },
    CommandSpec {
        name: "quit",
        aliases: &["q"],
        usage: "quit",
        summary: "close the launcher",
    },
];

/// A parsed, validated command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Help,
    SetLayout(Layout),
    SetColumns(u32),
    ClearFavorites,
    Reorder,
    /// Open the user-authored subs menus (`:menu`).
    Menu,
    Quit,
}

/// Why a command line could not be run; the message is shown to the user.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CommandError(pub String);

/// Whether the search text is a command line.
pub fn is_command(input: &str) -> bool {
    input.starts_with(PREFIX)
}

/// Parses a full command line such as `:layout list`.
///
/// Returns `None` when `input` is not a command line at all.
pub fn parse(input: &str) -> Option<Result<Command, CommandError>> {
    let body = input.strip_prefix(PREFIX)?;
    let mut words = body.split_whitespace();
    let name = words.next().unwrap_or("");
    let argument = words.next();
    Some(build(name, argument))
}

fn build(name: &str, argument: Option<&str>) -> Result<Command, CommandError> {
    let spec = COMMANDS
        .iter()
        .find(|spec| spec.name == name || spec.aliases.contains(&name));
    let Some(spec) = spec else {
        return Err(CommandError(if name.is_empty() {
            "type a command, or :help".to_owned()
        } else {
            format!("unknown command `{name}` (try :help)")
        }));
    };

    let usage_error = || CommandError(format!("usage: {}{}", PREFIX, spec.usage));

    match spec.name {
        "help" => Ok(Command::Help),
        "layout" => match argument {
            Some("grid") => Ok(Command::SetLayout(Layout::Grid)),
            Some("list") => Ok(Command::SetLayout(Layout::List)),
            _ => Err(usage_error()),
        },
        "columns" => match argument.and_then(|text| text.parse::<u32>().ok()) {
            Some(n) if (1..=16).contains(&n) => Ok(Command::SetColumns(n)),
            _ => Err(usage_error()),
        },
        "clear-favorites" => Ok(Command::ClearFavorites),
        "reorder" => Ok(Command::Reorder),
        "menu" => Ok(Command::Menu),
        "quit" => Ok(Command::Quit),
        other => unreachable!("command `{other}` is in COMMANDS but not handled in build()"),
    }
}

/// The text to put in the search box when `spec` is picked from the menu:
/// the command name, plus a trailing space when it takes an argument.
pub fn completion(spec: &CommandSpec) -> String {
    let takes_argument = spec.usage.contains(' ');
    format!(
        "{PREFIX}{}{}",
        spec.name,
        if takes_argument { " " } else { "" }
    )
}

/// Whether the first word typed is already a complete command name or alias.
pub fn names_a_command(input: &str) -> bool {
    let typed = input
        .strip_prefix(PREFIX)
        .and_then(|body| body.split_whitespace().next())
        .unwrap_or("");
    COMMANDS
        .iter()
        .any(|spec| spec.name == typed || spec.aliases.contains(&typed))
}

/// Commands whose name starts with what has been typed so far, for the live
/// suggestion list. `input` includes the prefix.
pub fn suggestions(input: &str) -> Vec<&'static CommandSpec> {
    let typed = input
        .strip_prefix(PREFIX)
        .and_then(|body| body.split_whitespace().next())
        .unwrap_or("");
    COMMANDS
        .iter()
        .filter(|spec| {
            spec.name.starts_with(typed) || spec.aliases.iter().any(|a| a.starts_with(typed))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_not_a_command() {
        assert_eq!(parse("firefox"), None);
        assert!(!is_command("firefox"));
    }

    #[test]
    fn help_and_aliases_parse() {
        assert_eq!(parse(":help"), Some(Ok(Command::Help)));
        assert_eq!(parse(":?"), Some(Ok(Command::Help)));
        assert_eq!(parse(":h"), Some(Ok(Command::Help)));
    }

    #[test]
    fn layout_requires_valid_argument() {
        assert_eq!(
            parse(":layout list"),
            Some(Ok(Command::SetLayout(Layout::List)))
        );
        assert!(matches!(parse(":layout"), Some(Err(_))));
        assert!(matches!(parse(":layout wat"), Some(Err(_))));
    }

    #[test]
    fn columns_are_range_checked() {
        assert_eq!(parse(":cols 4"), Some(Ok(Command::SetColumns(4))));
        assert!(matches!(parse(":columns 0"), Some(Err(_))));
        assert!(matches!(parse(":columns 99"), Some(Err(_))));
    }

    #[test]
    fn unknown_and_empty_commands_error() {
        assert!(matches!(parse(":nope"), Some(Err(_))));
        assert!(matches!(parse(":"), Some(Err(_))));
    }

    #[test]
    fn every_listed_command_is_buildable() {
        // Guards the unreachable!() in build(): each table row must be handled.
        for spec in COMMANDS {
            let line = format!(":{}", spec.name);
            let _ = parse(&line);
        }
    }

    #[test]
    fn completion_adds_space_only_for_commands_with_arguments() {
        let layout = COMMANDS.iter().find(|c| c.name == "layout").unwrap();
        let quit = COMMANDS.iter().find(|c| c.name == "quit").unwrap();
        assert_eq!(completion(layout), ":layout ");
        assert_eq!(completion(quit), ":quit");
    }

    #[test]
    fn names_a_command_detects_complete_names() {
        assert!(names_a_command(":layout list"));
        assert!(names_a_command(":q"));
        assert!(!names_a_command(":la"));
        assert!(!names_a_command(":"));
    }

    #[test]
    fn suggestions_filter_by_prefix() {
        assert_eq!(suggestions(":").len(), COMMANDS.len());
        let names: Vec<_> = suggestions(":la").iter().map(|s| s.name).collect();
        assert_eq!(names, vec!["layout"]);
    }
}
