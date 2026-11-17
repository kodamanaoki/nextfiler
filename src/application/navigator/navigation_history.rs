use crate::domain::virtual_path::VirtualPath;

/// Manages the back/forward stack of navigation.
/// Input history is the job of `HistoryManager`. The stack itself is not persisted: it lives as
/// long as its tab (a duplicated or reopened tab carries a copy) and is not kept across a restart
/// (#3059).
pub struct NavigationHistory {
    stack: Vec<VirtualPath>,
    index: usize,
}

impl NavigationHistory {
    pub fn new(initial: VirtualPath) -> Self {
        Self {
            stack: vec![initial],
            index: 0,
        }
    }

    pub fn current(&self) -> &VirtualPath {
        &self.stack[self.index]
    }

    /// Pushes a path onto the stack. History beyond the current position is deleted.
    pub fn push(&mut self, path: VirtualPath) {
        if self.index < self.stack.len() - 1 {
            self.stack.truncate(self.index + 1);
        }
        self.stack.push(path);
        self.index = self.stack.len() - 1;
    }

    /// Replaces the item at the current position with `path`. Changes neither the stack length nor
    /// the position (#2013).
    ///
    /// Used by the first enumeration of a new tab (`NavKind::Settle`). It swaps the one entry
    /// placed provisionally by `new` for the normalized path settled by the enumeration, and unlike
    /// `push` it does not add a "place to go back to".
    pub fn replace_current(&mut self, path: VirtualPath) {
        self.stack[self.index] = path;
    }

    /// Goes back one step and returns the new current path. Returns `None` if it cannot go back.
    pub fn back(&mut self) -> Option<&VirtualPath> {
        if self.index > 0 {
            self.index -= 1;
            Some(&self.stack[self.index])
        } else {
            None
        }
    }

    /// Goes forward one step and returns the new current path. Returns `None` if it cannot go
    /// forward.
    pub fn forward(&mut self) -> Option<&VirtualPath> {
        if self.index < self.stack.len() - 1 {
            self.index += 1;
            Some(&self.stack[self.index])
        } else {
            None
        }
    }

    /// Returns the previous path but does not change the index (for look-ahead in asynchronous
    /// navigation). The index is committed with `commit_back` after the enumeration succeeds.
    pub fn peek_back(&self) -> Option<&VirtualPath> {
        if self.index > 0 {
            Some(&self.stack[self.index - 1])
        } else {
            None
        }
    }

    /// Returns the next path but does not change the index (for look-ahead in asynchronous
    /// navigation). The index is committed with `commit_forward` after the enumeration succeeds.
    pub fn peek_forward(&self) -> Option<&VirtualPath> {
        if self.index < self.stack.len() - 1 {
            Some(&self.stack[self.index + 1])
        } else {
            None
        }
    }

    /// Returns the path at an arbitrary position but does not change the index (for look-ahead in
    /// asynchronous navigation). The index is committed with `commit_jump` after the enumeration
    /// succeeds.
    pub fn peek_at(&self, index: usize) -> Option<&VirtualPath> {
        self.stack.get(index)
    }

    /// Commits the move looked ahead with `peek_back` (moves the index back by one).
    pub fn commit_back(&mut self) {
        if self.index > 0 {
            self.index -= 1;
        }
    }

    /// Commits the move looked ahead with `peek_forward` (moves the index forward by one).
    pub fn commit_forward(&mut self) {
        if self.index < self.stack.len() - 1 {
            self.index += 1;
        }
    }

    /// Commits the move looked ahead with `peek_at` (moves the index to that position). Does
    /// nothing when out of range——because `stack` may have been truncated by a `push` between the
    /// look-ahead and the commit (the same defense as `if self.index > 0` in `commit_back`).
    pub fn commit_jump(&mut self, index: usize) {
        if index < self.stack.len() {
            self.index = index;
        }
    }

    pub fn can_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_forward(&self) -> bool {
        self.index < self.stack.len() - 1
    }

    /// Returns the whole stack and the index (for the history list, copying the stack to another
    /// tab, and planning where a back / forward lands).
    pub fn as_slice_with_index(&self) -> (&[VirtualPath], usize) {
        (&self.stack, self.index)
    }

    /// Applies `f` to each entry and replaces only those for which it returns `Some` (#2886).
    /// Returns `true` if even one was replaced. Changes neither the stack length nor the
    /// position——it only fixes the notation of a place (the connection's user), and does not move
    /// the number or order of the "places to go back to".
    pub fn rewrite_entries(
        &mut self,
        mut f: impl FnMut(&VirtualPath) -> Option<VirtualPath>,
    ) -> bool {
        let mut changed = false;
        for entry in &mut self.stack {
            if let Some(new) = f(entry) {
                *entry = new;
                changed = true;
            }
        }
        changed
    }

    /// Restores saved history. On invalid arguments it does nothing and returns `false`.
    pub fn restore(&mut self, stack: Vec<VirtualPath>, index: usize) -> bool {
        if !stack.is_empty() && index < stack.len() {
            self.stack = stack;
            self.index = index;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn vp(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    #[test]
    fn new_starts_at_initial_with_no_movement() {
        let history = NavigationHistory::new(vp("C:\\"));

        assert_eq!(history.current(), &vp("C:\\"));
        assert!(!history.can_back());
        assert!(!history.can_forward());
        assert_eq!(history.peek_back(), None);
        assert_eq!(history.peek_forward(), None);

        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("C:\\")]);
        assert_eq!(index, 0);
    }

    #[test]
    fn push_appends_and_advances_index() {
        let mut history = NavigationHistory::new(vp("a"));

        history.push(vp("b"));
        history.push(vp("c"));

        assert_eq!(history.current(), &vp("c"));
        assert!(history.can_back());
        assert!(!history.can_forward());

        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("a"), vp("b"), vp("c")]);
        assert_eq!(index, 2);
    }

    /// `replace_current` only swaps the current item and does not add a place to go back to
    /// (#2013). If it were swapped for `push`, it would become `[a, b]` / index 1 and "Back" would
    /// become enabled.
    #[test]
    fn replace_current_keeps_the_stack_length_and_position() {
        let mut history = NavigationHistory::new(vp("a"));

        history.replace_current(vp("b"));

        assert_eq!(history.current(), &vp("b"));
        assert!(
            !history.can_back(),
            "a replacement must not add a place to go back to"
        );
        assert!(!history.can_forward());
        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("b")]);
        assert_eq!(index, 0);
    }

    #[test]
    fn back_and_forward_traverse_the_stack() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));
        history.push(vp("c"));

        assert_eq!(history.back(), Some(&vp("b")));
        assert_eq!(history.current(), &vp("b"));
        assert_eq!(history.back(), Some(&vp("a")));
        assert_eq!(history.current(), &vp("a"));

        assert_eq!(history.forward(), Some(&vp("b")));
        assert_eq!(history.current(), &vp("b"));
        assert_eq!(history.forward(), Some(&vp("c")));
        assert_eq!(history.current(), &vp("c"));
    }

    #[test]
    fn back_at_head_returns_none_and_keeps_position() {
        let mut history = NavigationHistory::new(vp("a"));

        assert_eq!(history.back(), None);
        assert_eq!(history.current(), &vp("a"));
        let (_, index) = history.as_slice_with_index();
        assert_eq!(index, 0);
    }

    #[test]
    fn forward_at_tail_returns_none_and_keeps_position() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));

        assert_eq!(history.forward(), None);
        assert_eq!(history.current(), &vp("b"));
        let (_, index) = history.as_slice_with_index();
        assert_eq!(index, 1);
    }

    #[test]
    fn push_from_middle_discards_forward_history() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));
        history.push(vp("c"));

        // Going back to the middle (a) and then pushing anew discards b/c.
        history.back();
        history.back();
        assert_eq!(history.current(), &vp("a"));

        history.push(vp("d"));

        assert_eq!(history.current(), &vp("d"));
        assert!(!history.can_forward());
        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("a"), vp("d")]);
        assert_eq!(index, 1);
    }

    #[test]
    fn peek_does_not_change_index() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));
        history.push(vp("c"));

        assert_eq!(history.peek_back(), Some(&vp("b")));
        assert_eq!(history.peek_forward(), None);
        // peek does not change the index.
        assert_eq!(history.current(), &vp("c"));

        history.back();
        assert_eq!(history.current(), &vp("b"));
        assert_eq!(history.peek_back(), Some(&vp("a")));
        assert_eq!(history.peek_forward(), Some(&vp("c")));
        assert_eq!(history.current(), &vp("b"));
    }

    #[test]
    fn commit_back_and_forward_advance_index() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));
        history.push(vp("c"));

        // Commit the move to b that was looked ahead with peek_back.
        assert_eq!(history.peek_back(), Some(&vp("b")));
        history.commit_back();
        assert_eq!(history.current(), &vp("b"));

        // Commit the move to c that was looked ahead with peek_forward.
        assert_eq!(history.peek_forward(), Some(&vp("c")));
        history.commit_forward();
        assert_eq!(history.current(), &vp("c"));
    }

    #[test]
    fn commit_at_boundaries_is_a_no_op() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));

        // commit_forward at the end does not move.
        history.commit_forward();
        assert_eq!(history.current(), &vp("b"));

        history.commit_back();
        assert_eq!(history.current(), &vp("a"));
        // commit_back at the start does not move.
        history.commit_back();
        assert_eq!(history.current(), &vp("a"));
    }

    #[test]
    fn peek_at_does_not_move_the_index() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));
        history.push(vp("c"));

        assert_eq!(history.peek_at(0), Some(&vp("a")));
        assert_eq!(history.peek_at(3), None);
        // peek_at does not change the index.
        assert_eq!(history.current(), &vp("c"));
        let (_, index) = history.as_slice_with_index();
        assert_eq!(index, 2);
    }

    #[test]
    fn commit_jump_ignores_out_of_range_index() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));
        history.push(vp("c"));

        history.commit_jump(0);
        assert_eq!(history.current(), &vp("a"));
        let (_, index) = history.as_slice_with_index();
        assert_eq!(index, 0);
        assert!(history.can_forward());

        // Out of range is ignored, and the index does not move.
        history.commit_jump(5);
        let (_, index) = history.as_slice_with_index();
        assert_eq!(index, 0);
    }

    #[test]
    fn restore_replaces_stack_and_index() {
        let mut history = NavigationHistory::new(vp("a"));

        let restored = history.restore(vec![vp("x"), vp("y"), vp("z")], 1);

        assert!(restored);
        assert_eq!(history.current(), &vp("y"));
        assert!(history.can_back());
        assert!(history.can_forward());
        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("x"), vp("y"), vp("z")]);
        assert_eq!(index, 1);
    }

    #[test]
    fn restore_rejects_empty_stack() {
        let mut history = NavigationHistory::new(vp("a"));

        let restored = history.restore(vec![], 0);

        assert!(!restored);
        // The state is unchanged.
        assert_eq!(history.current(), &vp("a"));
        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("a")]);
        assert_eq!(index, 0);
    }

    #[test]
    fn restore_rejects_out_of_range_index() {
        let mut history = NavigationHistory::new(vp("a"));

        let restored = history.restore(vec![vp("x"), vp("y")], 2);

        assert!(!restored);
        // The state is unchanged.
        assert_eq!(history.current(), &vp("a"));
        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("a")]);
        assert_eq!(index, 0);
    }

    #[test]
    fn rewrite_entries_keeps_the_index_and_length() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));
        history.push(vp("c"));
        history.commit_jump(1);

        let changed = history.rewrite_entries(|p| (p == &vp("b")).then(|| vp("B")));

        assert!(changed);
        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("a"), vp("B"), vp("c")]);
        assert_eq!(index, 1);

        assert!(
            !history.rewrite_entries(|_| None),
            "false if nothing is replaced"
        );
        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("a"), vp("B"), vp("c")]);
        assert_eq!(index, 1);
    }
}
