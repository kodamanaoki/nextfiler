pub trait ListViewSelectionAccessor {
    fn get_item_count(&self) -> i32;
    fn get_item_text(&self, index: i32) -> String;
    fn is_checked(&self, index: i32) -> bool;
    fn set_checked(&self, index: i32, checked: bool);
    fn clear_selection_and_focus(&self, index: i32);
}

pub fn toggle_selection<T: ListViewSelectionAccessor>(accessor: &T, index: i32) {
    // 親フォルダー ".." はトグル不可にする
    if index == 0 {
        let name = accessor.get_item_text(0);
        if name.starts_with("..") {
            return;
        }
    }

    let is_sel = accessor.is_checked(index);
    accessor.set_checked(index, !is_sel);
}

pub fn select_all<T: ListViewSelectionAccessor>(accessor: &T, select: bool) {
    let count = accessor.get_item_count();
    for i in 0..count {
        // 親フォルダー ".." (通常インデックス 0) はスキップする
        if i == 0 {
            let name = accessor.get_item_text(0);
            if name.starts_with("..") {
                continue;
            }
        }
        accessor.set_checked(i, select);
    }
}

pub fn has_any_checked<T: ListViewSelectionAccessor>(accessor: &T) -> bool {
    let count = accessor.get_item_count();
    for i in 0..count {
        if accessor.is_checked(i) {
            return true;
        }
    }
    false
}

#[allow(dead_code)]
pub fn clear_all_selection_and_focus<T: ListViewSelectionAccessor>(accessor: &T) {
    let count = accessor.get_item_count();
    for i in 0..count {
        accessor.clear_selection_and_focus(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    // Since we need to verify set_checked calls, let's refine the mock
    struct MutableMockAccessor {
        items: RefCell<Vec<(String, bool)>>,
        cleared_indices: RefCell<Vec<i32>>,
    }

    impl MutableMockAccessor {
        fn new(items: Vec<(&str, bool)>) -> Self {
            Self {
                items: RefCell::new(items.into_iter().map(|(s, b)| (s.to_string(), b)).collect()),
                cleared_indices: RefCell::new(Vec::new()),
            }
        }
    }

    impl ListViewSelectionAccessor for MutableMockAccessor {
        fn get_item_count(&self) -> i32 {
            self.items.borrow().len() as i32
        }
        fn get_item_text(&self, index: i32) -> String {
            self.items.borrow()[index as usize].0.clone()
        }
        fn is_checked(&self, index: i32) -> bool {
            self.items.borrow()[index as usize].1
        }
        fn set_checked(&self, index: i32, checked: bool) {
            self.items.borrow_mut()[index as usize].1 = checked;
        }
        fn clear_selection_and_focus(&self, index: i32) {
            self.cleared_indices.borrow_mut().push(index);
        }
    }

    #[test]
    fn test_toggle_selection_normal() {
        let accessor = MutableMockAccessor::new(vec![("file1.txt", false)]);
        toggle_selection(&accessor, 0);
        assert!(accessor.is_checked(0));
        toggle_selection(&accessor, 0);
        assert!(!accessor.is_checked(0));
    }

    #[test]
    fn test_toggle_selection_parent_dir_skipped() {
        let accessor = MutableMockAccessor::new(vec![("..", false)]);
        toggle_selection(&accessor, 0);
        assert!(!accessor.is_checked(0));
    }

    #[test]
    fn test_select_all() {
        let accessor = MutableMockAccessor::new(vec![
            ("..", false),
            ("file1.txt", false),
            ("file2.txt", false),
        ]);

        select_all(&accessor, true);
        assert!(!accessor.is_checked(0)); // skipped
        assert!(accessor.is_checked(1));
        assert!(accessor.is_checked(2));

        select_all(&accessor, false);
        assert!(!accessor.is_checked(1));
        assert!(!accessor.is_checked(2));
    }

    #[test]
    fn test_has_any_checked() {
        let accessor = MutableMockAccessor::new(vec![("file1.txt", false), ("file2.txt", true)]);
        assert!(has_any_checked(&accessor));

        let accessor2 = MutableMockAccessor::new(vec![("file1.txt", false), ("file2.txt", false)]);
        assert!(!has_any_checked(&accessor2));
    }

    #[test]
    fn test_clear_all_selection_and_focus() {
        let accessor = MutableMockAccessor::new(vec![("file1.txt", false), ("file2.txt", false)]);
        clear_all_selection_and_focus(&accessor);
        assert_eq!(*accessor.cleared_indices.borrow(), vec![0, 1]);
    }
}
