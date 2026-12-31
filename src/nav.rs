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

/// Navigation over a variable-width row layout (grid rows broken by
/// separators). `row_lengths` lists selectable slots per row in order; slots
/// are numbered sequentially across rows. Left/Right clamp within the current
/// row; Up/Down move to the adjacent selectable row and keep the column when
/// possible, clamping to the target row's last cell.
pub fn step_rows(row_lengths: &[usize], selected: usize, movement: Move) -> usize {
    let total: usize = row_lengths.iter().sum();
    if total == 0 {
        return 0;
    }
    let selected = selected.min(total - 1);
    let mut row = 0usize;
    let mut row_start = 0usize;
    for (index, &length) in row_lengths.iter().enumerate() {
        if selected < row_start + length {
            row = index;
            break;
        }
        row_start += length;
    }
    let column = selected - row_start;
    let slot_in = |row_index: usize, column: usize| -> usize {
        row_lengths[..row_index].iter().sum::<usize>() + column
    };
    match movement {
        Move::First => 0,
        Move::Last => total - 1,
        Move::Left => slot_in(row, column.saturating_sub(1)),
        Move::Right => {
            let width = row_lengths[row];
            slot_in(row, (column + 1).min(width.saturating_sub(1)))
        }
        Move::Up => {
            if row == 0 {
                slot_in(row, column)
            } else {
                let target = row - 1;
                let column = column.min(row_lengths[target].saturating_sub(1));
                slot_in(target, column)
            }
        }
        Move::Down => {
            if row + 1 >= row_lengths.len() {
                slot_in(row, column)
            } else {
                let target = row + 1;
                let column = column.min(row_lengths[target].saturating_sub(1));
                slot_in(target, column)
            }
        }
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

    #[test]
    fn rows_navigation_clamps_columns_and_skips_gaps() {
        // Two tiles, separator, three tiles, separator, one tile.
        let rows = [2, 3, 1];
        assert_eq!(step_rows(&rows, 0, Move::Right), 1);
        assert_eq!(step_rows(&rows, 1, Move::Right), 1);
        assert_eq!(step_rows(&rows, 1, Move::Down), 3);
        assert_eq!(step_rows(&rows, 3, Move::Up), 1);
        assert_eq!(step_rows(&rows, 4, Move::Down), 5);
        assert_eq!(step_rows(&rows, 5, Move::Up), 2);
        assert_eq!(step_rows(&rows, 0, Move::Up), 0);
        assert_eq!(step_rows(&rows, 5, Move::Down), 5);
        assert_eq!(step_rows(&rows, 4, Move::First), 0);
        assert_eq!(step_rows(&rows, 1, Move::Last), 5);
        assert_eq!(step_rows(&[], 3, Move::Down), 0);
    }
}
