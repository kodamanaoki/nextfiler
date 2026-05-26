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
