//! ジョブが UI へ委譲する操作（競合解決など）の抽象。
//!
//! ファイル操作ジョブはバックエンドのワーカースレッドで実行されるが、コピー/移動先に
//! 同名ファイルが存在したときの上書き確認だけは UI を伴う。`JobUiDelegate` でこの確認を
//! 委譲し、HWND 等の UI 依存を実装側（presentation の `Win32JobUiDelegate`）へ隔離する。
//! KIO の `AskUserActionInterface` / `JobUiDelegate` に相当する。

/// ユーザーが選択した上書き操作の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteChoice {
    Overwrite,
    OverwriteAll,
    Skip,
    SkipAll,
    Cancel,
}

/// 「すべてに適用」状態を解決した後の、1 ファイルに対する競合解決結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Overwrite,
    Skip,
    Cancel,
}

/// ジョブ（ワーカースレッド）が UI へ委譲する操作の抽象。
pub trait JobUiDelegate: Send + Sync {
    /// コピー/移動先に同名ファイルが存在するときの上書き選択を尋ねる。
    ///
    /// `multiple` が `true`（複数ファイル操作中）なら「以降に適用」付きで尋ねる。
    fn ask_overwrite(&self, file_name: &str, multiple: bool) -> OverwriteChoice;
}

/// 何も尋ねず常に上書きする委譲先。テスト・ヘッドレス（HWND 不在）時に使う。
pub struct NoopJobUiDelegate;

impl JobUiDelegate for NoopJobUiDelegate {
    fn ask_overwrite(&self, _file_name: &str, _multiple: bool) -> OverwriteChoice {
        OverwriteChoice::Overwrite
    }
}

/// 競合解決の「すべてに適用」状態（`overwrite_all` / `skip_all`）を保持し、必要なときだけ
/// `JobUiDelegate` に尋ねるヘルパー。
///
/// コピー/移動ループから状態フラグの直書きを取り除くために使う。1 回の操作（複数ファイル）
/// につき 1 インスタンスを生成する。
pub struct ConflictResolver<'a> {
    delegate: &'a dyn JobUiDelegate,
    multiple: bool,
    overwrite_all: bool,
    skip_all: bool,
    /// 1 度でも上書き（`Overwrite`）を解決したか。Undo 基盤（#560）が可逆性判定に使う
    /// （上書きが起きたコピー/移動は逆操作で既存を失うため Undo 対象にしない）。
    overwrote: bool,
    /// 上書きの可否が**この操作を始める前に**ユーザーへ提示され、承認されているか（#940）。
    preapproved: bool,
}

impl<'a> ConflictResolver<'a> {
    /// `delegate`: 上書き確認の委譲先。`multiple`: 複数ファイル操作なら `true`。
    pub fn new(delegate: &'a dyn JobUiDelegate, multiple: bool) -> Self {
        Self {
            delegate,
            multiple,
            overwrite_all: false,
            skip_all: false,
            overwrote: false,
            preapproved: false,
        }
    }

    /// 上書きを**事前承認済み**として解決するリゾルバ（フォルダー同期 #940）。
    ///
    /// 同期は「何を上書きするか」を一覧で見せて承認を得てから実行するので、実行中にもう一度
    /// 尋ねるのは二重確認になる。しかもプレビューに出した内容と実際に起きることの間に、
    /// ユーザーの追加判断という差が挟まってしまう（受け入れ基準「プレビュー＝実行内容」）。
    ///
    /// [`is_preapproved`](Self::is_preapproved) を FS 側が読み、OS のネイティブ確認 UI を
    /// 持つ FS（ローカル）もそれを抑止する。
    pub fn preapproved(delegate: &'a dyn JobUiDelegate) -> Self {
        Self {
            delegate,
            multiple: true,
            // delegate へ尋ねる経路も塞いでおく（クラウド FS はこちらを通る）。
            overwrite_all: true,
            skip_all: false,
            overwrote: false,
            preapproved: true,
        }
    }

    /// 上書きが事前承認済みか。ネイティブ転送を行う FS が、OS の上書き確認ダイアログを
    /// 出すかどうかの判断に使う。
    pub fn is_preapproved(&self) -> bool {
        self.preapproved
    }

    /// このリゾルバ経由で 1 度でも上書きが解決されたか（#560）。
    pub fn overwrote(&self) -> bool {
        self.overwrote
    }

    /// 1 ファイル分の競合を解決する。
    ///
    /// 「すべて〜」が選択済みなら delegate には尋ねず、保持した状態から即座に解決する。
    pub fn resolve(&mut self, file_name: &str) -> ConflictResolution {
        let resolution = self.resolve_inner(file_name);
        if resolution == ConflictResolution::Overwrite {
            self.overwrote = true;
        }
        resolution
    }

    fn resolve_inner(&mut self, file_name: &str) -> ConflictResolution {
        if self.skip_all {
            return ConflictResolution::Skip;
        }
        if self.overwrite_all {
            return ConflictResolution::Overwrite;
        }
        match self.delegate.ask_overwrite(file_name, self.multiple) {
            OverwriteChoice::Overwrite => ConflictResolution::Overwrite,
            OverwriteChoice::OverwriteAll => {
                self.overwrite_all = true;
                ConflictResolution::Overwrite
            }
            OverwriteChoice::Skip => ConflictResolution::Skip,
            OverwriteChoice::SkipAll => {
                self.skip_all = true;
                ConflictResolution::Skip
            }
            OverwriteChoice::Cancel => ConflictResolution::Cancel,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 呼び出し回数を記録し、固定の choice を返すテスト用 delegate。
    struct CountingDelegate {
        choice: OverwriteChoice,
        calls: AtomicUsize,
    }

    impl JobUiDelegate for CountingDelegate {
        fn ask_overwrite(&self, _file_name: &str, _multiple: bool) -> OverwriteChoice {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.choice
        }
    }

    fn delegate(choice: OverwriteChoice) -> CountingDelegate {
        CountingDelegate {
            choice,
            calls: AtomicUsize::new(0),
        }
    }

    #[test]
    fn overwrite_all_skips_further_prompts() {
        let d = delegate(OverwriteChoice::OverwriteAll);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve("a"), ConflictResolution::Overwrite);
        assert_eq!(r.resolve("b"), ConflictResolution::Overwrite);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            1,
            "OverwriteAll 後は再度尋ねない"
        );
    }

    #[test]
    fn skip_all_skips_further_prompts() {
        let d = delegate(OverwriteChoice::SkipAll);
        let mut r = ConflictResolver::new(&d, true);
        assert_eq!(r.resolve("a"), ConflictResolution::Skip);
        assert_eq!(r.resolve("b"), ConflictResolution::Skip);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            1,
            "SkipAll 後は再度尋ねない"
        );
    }

    #[test]
    fn single_choices_prompt_each_time() {
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, false);
        assert_eq!(r.resolve("a"), ConflictResolution::Overwrite);
        assert_eq!(r.resolve("b"), ConflictResolution::Overwrite);
        assert_eq!(
            d.calls.load(Ordering::Relaxed),
            2,
            "単発の Overwrite は毎回尋ねる"
        );
    }

    #[test]
    fn cancel_is_propagated() {
        let d = delegate(OverwriteChoice::Cancel);
        let mut r = ConflictResolver::new(&d, false);
        assert_eq!(r.resolve("a"), ConflictResolution::Cancel);
    }

    #[test]
    fn overwrote_tracks_any_overwrite() {
        // 上書きを 1 度でも解決したら overwrote() は true（#560）。
        let d = delegate(OverwriteChoice::Overwrite);
        let mut r = ConflictResolver::new(&d, false);
        assert!(!r.overwrote());
        r.resolve("a");
        assert!(r.overwrote());
    }

    #[test]
    fn overwrote_false_when_only_skip() {
        let d = delegate(OverwriteChoice::SkipAll);
        let mut r = ConflictResolver::new(&d, true);
        r.resolve("a");
        r.resolve("b");
        assert!(!r.overwrote(), "Skip のみなら上書きは発生していない");
    }

    #[test]
    fn preapproved_overwrites_without_asking() {
        // 事前承認済み（#940）は delegate へ一切尋ねない。尋ねると二重確認になり、
        // プレビューに出した内容と実際に起きることの間にユーザーの追加判断が挟まる。
        let d = delegate(OverwriteChoice::Cancel);
        let mut r = ConflictResolver::preapproved(&d);
        assert!(r.is_preapproved());
        assert_eq!(r.resolve("a"), ConflictResolution::Overwrite);
        assert_eq!(r.resolve("b"), ConflictResolution::Overwrite);
        assert_eq!(d.calls.load(Ordering::Relaxed), 0);
        assert!(r.overwrote());
    }

    #[test]
    fn plain_resolver_is_not_preapproved() {
        // 通常のコピー/移動は Explorer 準拠の確認を出す（#576）。既定で抑止してはならない。
        let d = delegate(OverwriteChoice::Overwrite);
        assert!(!ConflictResolver::new(&d, true).is_preapproved());
    }

    #[test]
    fn noop_delegate_always_overwrites() {
        let d = NoopJobUiDelegate;
        assert_eq!(d.ask_overwrite("a", true), OverwriteChoice::Overwrite);
    }
}
