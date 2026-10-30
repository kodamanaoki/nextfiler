//! Selecting the targets of "Compare with the diff tool" (#1382). Pure functions that do not depend
//! on UI types.
//!
//! # Rules (evaluated in this order)
//!
//! 1. If the active pane has exactly 2 marks → use those 2 (in list order) as they are.
//! 2. If the active pane has 3 or more marks → [`DiffPairError::TooManyMarked`].
//! 3. If there is no opposite pane (single-pane display) → [`DiffPairError::NeedsTwo`].
//! 4. If the opposite pane has 2 or more marks → [`DiffPairError::OtherTooManyMarked`] (it cannot
//!    be decided which).
//! 5. The one item of each pane = the mark if there is exactly 1 mark, the cursor item if 0.
//!    If either cannot be obtained → [`DiffPairError::NeedsTwo`].
//! 6. Left and right are decided by the position on the screen (`active_is_left`). If the active
//!    one is on the right, the opposite pane is on the left.
//! 7. Finally, if the kinds (file / folder) of the 2 items disagree →
//!    [`DiffPairError::KindMismatch`] (also applied in the case of 1).
//!
//! It follows the way Total Commander's "Compare by content" selects (the 2 marked items if there
//! are 2 marks, otherwise the cursor items of both panes).
//!
//! **`..` (the parent folder row) is removed by the caller.** When the cursor is on `..`,
//! [`PaneSelection::cursor`] is passed as `None`. This module does not know `..`.

use crate::domain::file_system::FileItem;

/// An item that can be used as input to the selection.
pub trait DiffCandidate {
    fn is_dir(&self) -> bool;
}

impl DiffCandidate for FileItem {
    fn is_dir(&self) -> bool {
        FileItem::is_dir(self)
    }
}

/// The selection state of one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSelection<T> {
    /// Marked items (in list order).
    pub marked: Vec<T>,
    /// The cursor item. `None` for `..` or an empty list (the value after the caller removed it).
    pub cursor: Option<T>,
}

/// The reason the comparison targets cannot be decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffPairError {
    /// The active pane has 3 or more marks.
    TooManyMarked,
    /// The opposite pane has 2 or more marks.
    OtherTooManyMarked,
    /// Two items cannot be gathered.
    NeedsTwo,
    /// A combination of a file and a folder.
    KindMismatch,
}

/// Returns the 2 items to compare as `(left, right)`. The rules are in the module doc.
pub fn select_pair<T: DiffCandidate + Clone>(
    active: &PaneSelection<T>,
    other: Option<&PaneSelection<T>>,
    active_is_left: bool,
) -> Result<(T, T), DiffPairError> {
    select_pair_with_origin(active, other, active_is_left)
        .map(|(left, right)| (left.item, right.item))
}

/// One selected item, and which pane it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked<T> {
    pub item: T,
    /// True if it is an item of the active pane, false if it is an item of the opposite pane.
    pub from_active: bool,
}

/// Selects with the same rules as [`select_pair`] and also returns the source of each item.
///
/// The caller must resolve an item with **the FS of the pane it came from** (the left and right
/// FSes may differ). If the caller re-derived the source from the rules, it would disagree when the
/// rules change, and a cloud item would be resolved with the local pane. The source is decided
/// here and returned from here.
pub fn select_pair_with_origin<T: DiffCandidate + Clone>(
    active: &PaneSelection<T>,
    other: Option<&PaneSelection<T>>,
    active_is_left: bool,
) -> Result<(Picked<T>, Picked<T>), DiffPairError> {
    let from_active = |item: T| Picked {
        item,
        from_active: true,
    };
    let pair = match active.marked.len() {
        2 => (
            from_active(active.marked[0].clone()),
            from_active(active.marked[1].clone()),
        ),
        0 | 1 => {
            let other = other.ok_or(DiffPairError::NeedsTwo)?;
            if other.marked.len() >= 2 {
                return Err(DiffPairError::OtherTooManyMarked);
            }
            let active_item = from_active(single(active).ok_or(DiffPairError::NeedsTwo)?);
            let other_item = Picked {
                item: single(other).ok_or(DiffPairError::NeedsTwo)?,
                from_active: false,
            };
            if active_is_left {
                (active_item, other_item)
            } else {
                (other_item, active_item)
            }
        }
        _ => return Err(DiffPairError::TooManyMarked),
    };
    if pair.0.item.is_dir() != pair.1.item.is_dir() {
        return Err(DiffPairError::KindMismatch);
    }
    Ok(pair)
}

/// The one item of a pane = the mark if there is exactly 1 mark, the cursor if 0.
fn single<T: Clone>(pane: &PaneSelection<T>) -> Option<T> {
    match pane.marked.as_slice() {
        [one] => Some(one.clone()),
        [] => pane.cursor.clone(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Item(&'static str, bool);

    impl DiffCandidate for Item {
        fn is_dir(&self) -> bool {
            self.1
        }
    }

    fn f(name: &'static str) -> Item {
        Item(name, false)
    }

    fn pane(marked: &[Item], cursor: Option<Item>) -> PaneSelection<Item> {
        PaneSelection {
            marked: marked.to_vec(),
            cursor,
        }
    }

    #[test]
    fn two_marked_in_active_are_used_in_list_order() {
        let active = pane(&[f("a"), f("b")], Some(f("c")));
        let other = pane(&[], Some(f("z")));
        assert_eq!(
            select_pair(&active, Some(&other), false),
            Ok((f("a"), f("b")))
        );
    }

    #[test]
    fn three_marked_is_too_many() {
        let active = pane(&[f("a"), f("b"), f("c")], None);
        assert_eq!(
            select_pair(&active, None, true),
            Err(DiffPairError::TooManyMarked)
        );
    }

    #[test]
    fn single_pane_without_two_marks_needs_two() {
        let active = pane(&[], Some(f("a")));
        assert_eq!(
            select_pair(&active, None, true),
            Err(DiffPairError::NeedsTwo)
        );
    }

    #[test]
    fn single_pane_one_mark_needs_two() {
        let active = pane(&[f("a")], Some(f("a")));
        assert_eq!(
            select_pair(&active, None, true),
            Err(DiffPairError::NeedsTwo)
        );
    }

    #[test]
    fn cursor_items_of_both_panes_left_pane_first() {
        let active = pane(&[], Some(f("active")));
        let other = pane(&[], Some(f("other")));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Ok((f("active"), f("other")))
        );
        assert_eq!(
            select_pair(&active, Some(&other), false),
            Ok((f("other"), f("active")))
        );
    }

    #[test]
    fn one_mark_each_side_uses_marks() {
        let active = pane(&[f("am")], Some(f("ac")));
        let other = pane(&[f("om")], Some(f("oc")));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Ok((f("am"), f("om")))
        );
    }

    #[test]
    fn active_mark_plus_other_cursor() {
        let active = pane(&[f("am")], Some(f("ac")));
        let other = pane(&[], Some(f("oc")));
        assert_eq!(
            select_pair(&active, Some(&other), false),
            Ok((f("oc"), f("am")))
        );
    }

    #[test]
    fn other_two_marks_is_ambiguous() {
        let active = pane(&[], Some(f("a")));
        let other = pane(&[f("x"), f("y")], Some(f("x")));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Err(DiffPairError::OtherTooManyMarked)
        );
    }

    #[test]
    fn missing_cursor_needs_two() {
        let active = pane(&[], None);
        let other = pane(&[], Some(f("o")));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Err(DiffPairError::NeedsTwo)
        );
        assert_eq!(
            select_pair(&other, Some(&active), true),
            Err(DiffPairError::NeedsTwo)
        );
    }

    #[test]
    fn file_and_dir_mismatch_rejected() {
        let active = pane(&[], Some(f("a")));
        let other = pane(&[], Some(Item("d", true)));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Err(DiffPairError::KindMismatch)
        );
        // The kind check also applies on the route with 2 marks.
        let marked = pane(&[f("a"), Item("d", true)], None);
        assert_eq!(
            select_pair(&marked, None, true),
            Err(DiffPairError::KindMismatch)
        );
    }

    #[test]
    fn two_dirs_allowed() {
        let active = pane(&[], Some(Item("d1", true)));
        let other = pane(&[], Some(Item("d2", true)));
        assert_eq!(
            select_pair(&active, Some(&other), true),
            Ok((Item("d1", true), Item("d2", true)))
        );
    }

    /// The source matches the rules: with 2 marks both are active, otherwise each comes from its
    /// left or right pane (if the active one is on the right, the left is the opposite pane).
    #[test]
    fn origin_follows_the_pane_each_item_came_from() {
        let two = pane(&[f("a"), f("b")], None);
        let (l, r) = select_pair_with_origin(&two, Some(&pane(&[], Some(f("z")))), false).unwrap();
        assert!(l.from_active && r.from_active);

        let active = pane(&[], Some(f("act")));
        let other = pane(&[], Some(f("oth")));
        let (l, r) = select_pair_with_origin(&active, Some(&other), true).unwrap();
        assert_eq!((l.item, l.from_active), (f("act"), true));
        assert_eq!((r.item, r.from_active), (f("oth"), false));

        // The active one is the right pane. The active side with 1 mark is on the right, and the
        // opposite side with the cursor is on the left.
        let active = pane(&[f("mark")], Some(f("cur")));
        let (l, r) = select_pair_with_origin(&active, Some(&other), false).unwrap();
        assert_eq!((l.item, l.from_active), (f("oth"), false));
        assert_eq!((r.item, r.from_active), (f("mark"), true));
    }
}
