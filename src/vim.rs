//! Modal (vim-style) key handling as a small, UI-independent state machine.
//!
//! The search box is the main input, so plain letters must reach it while the
//! user is typing. Modal mode solves the conflict:
//!
//! * **Insert** (default): keys go to the search box. `Esc` enters Normal.
//! * **Normal**: keys are commands (`hjkl`, `gg`, `G`, `f`, `i`, `/`, `:`,
//!   `?`). `Esc` closes the launcher.
//!
//! When vim bindings are disabled the machine stays in Insert forever and
//! `Esc` always closes.

use crate::nav::Move;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Insert,
    Normal,
}

/// What the UI should do in response to a key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Nothing to do (key ignored or half of a chord such as the first `g`).
    None,
    Move(Move),
    /// Favorite or unfavorite the selected entry.
    ToggleFavorite,
    /// Return to typing. `clear` empties the search box first (the `/` key).
    EnterInsert {
        clear: bool,
    },
    /// Return to typing with the search box pre-filled with `:`.
    EnterCommand,
    /// Enter favorites reorder mode (the `x p` chord, normal mode only).
    EnterReorderMode,
    ShowHelp,
    Close,
}

#[derive(Debug)]
pub struct Vim {
    enabled: bool,
    mode: Mode,
    /// First key of a pending two-key chord: `g` (for `gg`) or `x` (for `x p`).
    pending: Option<char>,
}

impl Vim {
    pub fn new(enabled: bool) -> Vim {
        Vim {
            enabled,
            mode: Mode::Insert,
            pending: None,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Handles `Esc`: Insert becomes Normal; Normal (or vim off) closes.
    pub fn on_escape(&mut self) -> Action {
        self.pending = None;
        if self.enabled && self.mode == Mode::Insert {
            self.mode = Mode::Normal;
            Action::None
        } else {
            Action::Close
        }
    }

    /// Switches to Insert mode (used after the UI acts on [`Action::EnterInsert`]
    /// or when the user clicks the search box).
    pub fn enter_insert(&mut self) {
        self.mode = Mode::Insert;
        self.pending = None;
    }

    /// Handles one typed character. Only meaningful in Normal mode; in Insert
    /// mode the search box consumes text itself, so this returns `None`.
    pub fn on_char(&mut self, ch: char) -> Action {
        if !self.enabled || self.mode != Mode::Normal {
            return Action::None;
        }

        if let Some(first) = self.pending.take() {
            match (first, ch) {
                ('g', 'g') => return Action::Move(Move::First),
                ('x', 'p') => return Action::EnterReorderMode,
                // Not a recognized continuation: cancel the chord and fall
                // through so `ch` is handled normally (e.g. `x j` moves down).
                _ => {}
            }
        }

        let action = match ch {
            'j' => Action::Move(Move::Down),
            'k' => Action::Move(Move::Up),
            'h' => Action::Move(Move::Left),
            'l' => Action::Move(Move::Right),
            'G' => Action::Move(Move::Last),
            'f' => Action::ToggleFavorite,
            'i' | 'a' => Action::EnterInsert { clear: false },
            '/' => Action::EnterInsert { clear: true },
            ':' => Action::EnterCommand,
            '?' => Action::ShowHelp,
            'q' => Action::Close,
            'g' => {
                self.pending = Some('g');
                Action::None
            }
            'x' => {
                self.pending = Some('x');
                Action::None
            }
            _ => Action::None,
        };

        match action {
            Action::EnterInsert { .. } | Action::EnterCommand => self.mode = Mode::Insert,
            _ => {}
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normal() -> Vim {
        let mut vim = Vim::new(true);
        vim.on_escape();
        vim
    }

    #[test]
    fn disabled_vim_closes_on_escape_and_ignores_chars() {
        let mut vim = Vim::new(false);
        assert_eq!(vim.on_char('j'), Action::None);
        assert_eq!(vim.on_escape(), Action::Close);
        assert_eq!(vim.mode(), Mode::Insert);
    }

    #[test]
    fn escape_goes_normal_then_closes() {
        let mut vim = Vim::new(true);
        assert_eq!(vim.on_escape(), Action::None);
        assert_eq!(vim.mode(), Mode::Normal);
        assert_eq!(vim.on_escape(), Action::Close);
    }

    #[test]
    fn insert_mode_ignores_chars() {
        let mut vim = Vim::new(true);
        assert_eq!(vim.on_char('j'), Action::None);
    }

    #[test]
    fn hjkl_move() {
        let mut vim = normal();
        assert_eq!(vim.on_char('j'), Action::Move(Move::Down));
        assert_eq!(vim.on_char('k'), Action::Move(Move::Up));
        assert_eq!(vim.on_char('h'), Action::Move(Move::Left));
        assert_eq!(vim.on_char('l'), Action::Move(Move::Right));
    }

    #[test]
    fn gg_goes_first_and_single_g_does_nothing() {
        let mut vim = normal();
        assert_eq!(vim.on_char('g'), Action::None);
        assert_eq!(vim.on_char('g'), Action::Move(Move::First));
        assert_eq!(vim.on_char('G'), Action::Move(Move::Last));
    }

    #[test]
    fn g_then_other_key_cancels_chord() {
        let mut vim = normal();
        vim.on_char('g');
        assert_eq!(vim.on_char('j'), Action::Move(Move::Down));
        assert_eq!(vim.on_char('g'), Action::None);
    }

    #[test]
    fn f_toggles_favorite() {
        assert_eq!(normal().on_char('f'), Action::ToggleFavorite);
    }

    #[test]
    fn x_p_enters_reorder_mode_and_stays_normal() {
        let mut vim = normal();
        assert_eq!(vim.on_char('x'), Action::None);
        assert_eq!(vim.on_char('p'), Action::EnterReorderMode);
        // Reorder mode is a normal-mode sub-state; vim stays in Normal.
        assert_eq!(vim.mode(), Mode::Normal);
    }

    #[test]
    fn x_then_other_key_cancels_chord() {
        let mut vim = normal();
        vim.on_char('x');
        assert_eq!(vim.on_char('j'), Action::Move(Move::Down));
    }

    #[test]
    fn slash_and_colon_and_i_return_to_insert() {
        let mut vim = normal();
        assert_eq!(vim.on_char('/'), Action::EnterInsert { clear: true });
        assert_eq!(vim.mode(), Mode::Insert);

        let mut vim = normal();
        assert_eq!(vim.on_char(':'), Action::EnterCommand);
        assert_eq!(vim.mode(), Mode::Insert);

        let mut vim = normal();
        assert_eq!(vim.on_char('i'), Action::EnterInsert { clear: false });
    }

    #[test]
    fn question_mark_shows_help_and_stays_normal() {
        let mut vim = normal();
        assert_eq!(vim.on_char('?'), Action::ShowHelp);
        assert_eq!(vim.mode(), Mode::Normal);
    }
}
