//! Rust implementations of the shared system's small framework-neutral rules.
//! The canonical contracts live in `shared-system/behavior`; these functions
//! keep one owner for the same rules inside this native egui app.

/// One typeahead movement key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeaheadMove {
    Down,
    Up,
    Home,
    End,
}

/// Move a virtual selection, wrapping past both ends. Home and End jump to
/// the ends. Empty lists have no selection.
pub fn typeahead_move(index: usize, count: usize, movement: TypeaheadMove) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let index = index.min(count - 1);
    Some(match movement {
        TypeaheadMove::Down => (index + 1) % count,
        TypeaheadMove::Up => (index + count - 1) % count,
        TypeaheadMove::Home => 0,
        TypeaheadMove::End => count - 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typeahead_wraps_and_jumps_to_the_ends() {
        assert_eq!(typeahead_move(0, 3, TypeaheadMove::Down), Some(1));
        assert_eq!(typeahead_move(2, 3, TypeaheadMove::Down), Some(0));
        assert_eq!(typeahead_move(0, 3, TypeaheadMove::Up), Some(2));
        assert_eq!(typeahead_move(2, 3, TypeaheadMove::Home), Some(0));
        assert_eq!(typeahead_move(0, 3, TypeaheadMove::End), Some(2));
        assert_eq!(typeahead_move(0, 0, TypeaheadMove::Down), None);
    }
}
