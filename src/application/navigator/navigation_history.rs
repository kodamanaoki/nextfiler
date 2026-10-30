use crate::domain::virtual_path::VirtualPath;

/// ナビゲーションの前後移動スタックを管理する。
/// 入力履歴や永続化は `HistoryManager` が担当し、ここでは扱わない。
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

    /// パスをスタックに積む。現在位置より先の履歴は削除される。
    pub fn push(&mut self, path: VirtualPath) {
        if self.index < self.stack.len() - 1 {
            self.stack.truncate(self.index + 1);
        }
        self.stack.push(path);
        self.index = self.stack.len() - 1;
    }

    /// 現在位置の項目を `path` で置き換える。スタック長も位置も変えない（#2013）。
    ///
    /// 新規タブの初回列挙（`NavKind::Settle`）が使う。`new` で仮置きした 1 件を、列挙で確定した
    /// 正規化済みのパスへ差し替えるためのもので、`push` と違って「戻れる場所」は増えない。
    pub fn replace_current(&mut self, path: VirtualPath) {
        self.stack[self.index] = path;
    }

    /// 一つ前に戻り、新しい現在パスを返す。戻れない場合は `None`。
    pub fn back(&mut self) -> Option<&VirtualPath> {
        if self.index > 0 {
            self.index -= 1;
            Some(&self.stack[self.index])
        } else {
            None
        }
    }

    /// 一つ先に進み、新しい現在パスを返す。進めない場合は `None`。
    pub fn forward(&mut self) -> Option<&VirtualPath> {
        if self.index < self.stack.len() - 1 {
            self.index += 1;
            Some(&self.stack[self.index])
        } else {
            None
        }
    }

    /// 一つ前のパスを返すが index は変更しない（非同期ナビゲーションの先読み用）。
    /// 列挙が成功してから `commit_back` で index を確定する。
    pub fn peek_back(&self) -> Option<&VirtualPath> {
        if self.index > 0 {
            Some(&self.stack[self.index - 1])
        } else {
            None
        }
    }

    /// 一つ先のパスを返すが index は変更しない（非同期ナビゲーションの先読み用）。
    /// 列挙が成功してから `commit_forward` で index を確定する。
    pub fn peek_forward(&self) -> Option<&VirtualPath> {
        if self.index < self.stack.len() - 1 {
            Some(&self.stack[self.index + 1])
        } else {
            None
        }
    }

    /// 任意位置のパスを返すが index は変更しない（非同期ナビゲーションの先読み用）。
    /// 列挙が成功してから `commit_jump` で index を確定する。
    pub fn peek_at(&self, index: usize) -> Option<&VirtualPath> {
        self.stack.get(index)
    }

    /// `peek_back` で先読みした移動を確定する（index を一つ戻す）。
    pub fn commit_back(&mut self) {
        if self.index > 0 {
            self.index -= 1;
        }
    }

    /// `peek_forward` で先読みした移動を確定する（index を一つ進める）。
    pub fn commit_forward(&mut self) {
        if self.index < self.stack.len() - 1 {
            self.index += 1;
        }
    }

    /// `peek_at` で先読みした移動を確定する（index をその位置へ移す）。
    /// 範囲外なら何もしない——先読みから確定までの間に `push` で `stack` が
    /// truncate されている可能性があるため（`commit_back` の `if self.index > 0` と同じ防御）。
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

    /// スタック全体とインデックスを返す（永続化用）。
    pub fn as_slice_with_index(&self) -> (&[VirtualPath], usize) {
        (&self.stack, self.index)
    }

    /// 各エントリーに `f` を当て、`Some` を返したものだけ置き換える（#2886）。1 件でも置き換えたら
    /// `true`。スタック長も位置も変えない——場所の表記（接続のユーザー）を直すだけで、
    /// 「戻れる場所」の数や並びは動かさない。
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

    /// 保存済み履歴を復元する。不正な引数の場合は何もせず `false` を返す。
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

    /// `replace_current` は現在の項目を差し替えるだけで、戻れる場所を増やさない（#2013）。
    /// `push` にすり替わると `[a, b]` / index 1 になって「戻る」が立つ。
    #[test]
    fn replace_current_keeps_the_stack_length_and_position() {
        let mut history = NavigationHistory::new(vp("a"));

        history.replace_current(vp("b"));

        assert_eq!(history.current(), &vp("b"));
        assert!(
            !history.can_back(),
            "置き換えで戻れる場所が増えてはいけない"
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

        // 途中(a)まで戻ってから新規 push すると b/c は破棄される。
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
        // peek は index を変えない。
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

        // peek_back で先読みした b への移動を確定する。
        assert_eq!(history.peek_back(), Some(&vp("b")));
        history.commit_back();
        assert_eq!(history.current(), &vp("b"));

        // peek_forward で先読みした c への移動を確定する。
        assert_eq!(history.peek_forward(), Some(&vp("c")));
        history.commit_forward();
        assert_eq!(history.current(), &vp("c"));
    }

    #[test]
    fn commit_at_boundaries_is_a_no_op() {
        let mut history = NavigationHistory::new(vp("a"));
        history.push(vp("b"));

        // 末尾で commit_forward しても動かない。
        history.commit_forward();
        assert_eq!(history.current(), &vp("b"));

        history.commit_back();
        assert_eq!(history.current(), &vp("a"));
        // 先頭で commit_back しても動かない。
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
        // peek_at は index を変えない。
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

        // 範囲外は無視され、index は動かない。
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
        // 状態は不変。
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
        // 状態は不変。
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
            "何も置換しなければ false"
        );
        let (stack, index) = history.as_slice_with_index();
        assert_eq!(stack, &[vp("a"), vp("B"), vp("c")]);
        assert_eq!(index, 1);
    }
}
