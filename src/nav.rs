//! Pure selection-movement math for the result list and grid.
//!
//! Kept free of any UI types so it can be unit tested.

/// A single cursor movement request.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Move {
    Up,
    Down,
    Left,
    Right,
    First,
    Last,
}

/// Returns the new selected index after applying `movement`.
///
/// * `selected`: current index into the result list.
/// * `len`: number of results; `0` always yields `0`.
/// * `columns`: tiles per row (`1` for a list layout).
///
/// Up/Down move by a whole row and clamp at the ends. Left/Right never wrap
/// onto another row.
pub fn step(selected: usize, len: usize, columns: usize, movement: Move) -> usize {
    if len == 0 {
        return 0;
    }
    let columns = columns.max(1);
    let last = len - 1;
    let selected = selected.min(last);
    match movement {
        Move::Down => (selected + columns).min(last),
        Move::Up => selected.saturating_sub(columns),
        Move::Left => {
            if !selected.is_multiple_of(columns) {
                selected - 1
            } else {
                selected
            }
        }
        Move::Right => {
            if selected % columns < columns - 1 && selected < last {
                selected + 1
            } else {
                selected
            }
        }
        Move::First => 0,
        Move::Last => last,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_list_stays_at_zero() {
        assert_eq!(step(0, 0, 5, Move::Down), 0);
    }

    #[test]
    fn down_and_up_move_by_a_row() {
        assert_eq!(step(1, 20, 5, Move::Down), 6);
        assert_eq!(step(6, 20, 5, Move::Up), 1);
    }

    #[test]
    fn down_clamps_to_last_item() {
        assert_eq!(step(16, 18, 5, Move::Down), 17);
    }

    #[test]
    fn up_clamps_to_first_row() {
        assert_eq!(step(2, 20, 5, Move::Up), 0);
    }

    #[test]
    fn left_right_do_not_wrap_rows() {
        assert_eq!(step(5, 20, 5, Move::Left), 5);
        assert_eq!(step(4, 20, 5, Move::Right), 4);
        assert_eq!(step(5, 20, 5, Move::Right), 6);
    }

    #[test]
    fn right_stops_at_last_item_in_partial_row() {
        assert_eq!(step(17, 18, 5, Move::Right), 17);
    }

    #[test]
    fn list_layout_uses_single_column() {
        assert_eq!(step(0, 3, 1, Move::Down), 1);
        assert_eq!(step(1, 3, 1, Move::Left), 1);
    }

    #[test]
    fn first_and_last_jump() {
        assert_eq!(step(7, 20, 5, Move::First), 0);
        assert_eq!(step(7, 20, 5, Move::Last), 19);
    }
}
