//! アイテム状態オーバーレイの提供口（#479）。Dolphin の `KVersionControlPlugin` 相当。
//!
//! VCS の作業ツリー状態やファイルロックのように、**FS の列挙では得られない 1 ディレクトリ分の
//! 状態**を集めてビューへ渡すための拡張点。プロバイダーを 1 つ実装して
//! [`OverlayProviderRegistry`] へ登録すると、一覧のアイコン枠の隅にバッジが出る。
//!
//! # Dolphin の 3 メソッド契約との対応
//!
//! `KVersionControlPlugin` は `beginRetrieval(dir)` / `itemVersion(item)` / `endRetrieval()` の
//! 3 メソッドで、「ディレクトリ単位で 1 回だけ状態をまとめて読み、アイテムごとの問い合わせは
//! 安価に答える」ことを API で表している。本モジュールも同じ形だが、Rust では**取得した状態を
//! どこに置くか**を型で表せるので、3 番目を型の寿命へ写した:
//!
//! | Dolphin | ここ |
//! | --- | --- |
//! | `beginRetrieval(dir)` | [`OverlayProvider::begin`] |
//! | `itemVersion(item)` | [`OverlaySession::state`] |
//! | `endRetrieval()` | [`OverlaySession`] の `Drop` |
//!
//! `&self` のまま `begin` で内部状態を書き換える形にすると内部可変性が要り、1 つの
//! プロバイダーを複数ディレクトリへ同時に使ったときに壊れる。セッション型へ分けると、
//! 「begin が返したものだけが state に答えられる」ことが型で保証され、後始末の呼び忘れも
//! 起こらない（`endRetrieval` を呼び忘れる余地が無い）。
//!
//! # 実行スレッド
//!
//! [`OverlayProviderRegistry::scan`] は**必ず UI スレッド以外**で呼ぶ（呼び出し元は
//! `OverlayController` が起こす背景スレッド）。`begin` は外部プロセスの起動やネットワーク I/O を行ってよい
//! ——`Path::exists()` ひとつで SMB が 47 秒ブロックした #1198 と同じ理由で、UI スレッドから
//! 呼ばれることを前提にしてはならない。この規約は `scan` が純粋関数（副作用は
//! プロバイダーの中だけ）であることで守りやすくしてある。
//!
//! # 結果の使われ方
//!
//! `scan` が返す [`OverlayStates`] は presentation 層の共有ストアへ載り、
//! [`RowDecorator`](crate::application::item_model::RowDecorator) がそれを引いて
//! [`ItemRoles::overlays`](crate::application::item_model::ItemRoles::overlays) を埋める。
//! 装飾器は**可視行ごと・再描画ごと**に走るので、ここで作るのは「引くだけで答えが出る表」に
//! 限る（trait のドキュメントが同期 I/O を禁じている）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::application::item_model::OverlayCorner;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::overlay_state::OverlayState;
use crate::domain::virtual_path::VirtualPath;

/// 1 アイテムに載る状態バッジ 1 個。どの隅に置くかはプロバイダーが決める
/// （[`OverlayProvider::corner`]）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OverlayBadge {
    pub state: OverlayState,
    pub corner: OverlayCorner,
}

/// 1 ディレクトリ分の走査結果。キーは [`FileItem::path`]。
///
/// 表示 index ではなくパスをキーにするのは、装飾器が受け取るのが `&FileItem` だけで安定 ID を
/// 持たないため。1 ディレクトリの中でパスは一意で、フラット ID の FS（`gdrive://{id}`）でも
/// 不透明 ID がそのまま一意なキーになる。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayStates {
    by_path: HashMap<PathBuf, Vec<OverlayBadge>>,
}

impl OverlayStates {
    /// `path` に載るバッジ。無ければ空スライス（呼び出し側で分岐を書かずに済む）。
    pub fn badges(&self, path: &Path) -> &[OverlayBadge] {
        self.by_path.get(path).map_or(&[], |v| v.as_slice())
    }

    /// バッジが 1 つも無いか。プロバイダー未登録・対象外ディレクトリでは真になる。
    pub fn is_empty(&self) -> bool {
        self.by_path.is_empty()
    }

    /// バッジを持つアイテム数（バッジの総数ではない）。
    pub fn len(&self) -> usize {
        self.by_path.len()
    }

    /// `path` へバッジを 1 つ載せる。**同じ隅が既に埋まっていれば何もしない**
    /// （先に登録されたプロバイダーが勝つ）。
    fn insert(&mut self, path: &Path, badge: OverlayBadge) {
        let slot = self.by_path.entry(path.to_path_buf()).or_default();
        if slot.iter().any(|b| b.corner == badge.corner) {
            return;
        }
        slot.push(badge);
    }
}

/// 1 ディレクトリ分の状態を保持し、アイテムごとの問い合わせに答えるセッション
/// （Dolphin の `beginRetrieval` 〜 `endRetrieval` の区間）。
///
/// [`OverlayProvider::begin`] が作り、走査が終わると落ちる。落ちるところが Dolphin の
/// `endRetrieval` に当たるので、外部プロセスのハンドルや一時ファイルは `Drop` で解放する。
pub trait OverlaySession {
    /// `item` に載せる状態。バッジを出さないなら `None`。
    ///
    /// **同期・安価であること。** ディレクトリ分の I/O は [`OverlayProvider::begin`] で
    /// 済ませ、ここは組んだ表を引くだけにする（アイテム数ぶん呼ばれる）。
    fn state(&self, item: &FileItem) -> Option<OverlayState>;
}

/// アイテム状態オーバーレイの提供元（#479）。Dolphin の `KVersionControlPlugin` 相当。
///
/// 実装は infrastructure 層に置く（OS 機能・外部コマンド・ネットワークへの接続のため）。
/// 例: [`GitStatusProvider`](crate::infrastructure::overlay::git_status::GitStatusProvider)。
pub trait OverlayProvider: Send + Sync {
    /// ログ・診断用の安定した識別子（`"git"` 等）。
    fn id(&self) -> &'static str;

    /// このプロバイダーのバッジを置くアイコン枠の隅。
    ///
    /// 隅ごとに 1 プロバイダーまで（同じ隅を要求する 2 つ目は無視される）。プロバイダーを足すときは
    /// 既存と別の隅を選ぶ。既定は右下（シェル由来のオーバーレイ #898 が左下に合成されるのを避ける）。
    fn corner(&self) -> OverlayCorner {
        OverlayCorner::BottomRight
    }

    /// `dir` に対する走査を開始する。
    ///
    /// - `Ok(Some(session))` — このディレクトリは対象。以降アイテムごとに
    ///   [`OverlaySession::state`] が呼ばれる。
    /// - `Ok(None)` — 対象外（VCS 管理下でない・非ローカル・機能が無効）。**エラーではない**。
    /// - `Err(_)` — 走査に失敗した。そのプロバイダーぶんのバッジは出ないが、他のプロバイダーと
    ///   一覧表示そのものは影響を受けない。
    ///
    /// UI スレッドからは呼ばれない（モジュールドキュメント「実行スレッド」参照）。
    fn begin(&self, dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError>;
}

/// 登録済みプロバイダーの束（#479）。ビューは個々のプロバイダーを知らず、ここへ問い合わせる。
#[derive(Clone, Default)]
pub struct OverlayProviderRegistry {
    providers: Vec<Arc<dyn OverlayProvider>>,
}

impl OverlayProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// プロバイダーを登録する。**登録順が優先順**で、同じ隅を要求したときは先に登録した方が勝つ。
    pub fn register(&mut self, provider: Arc<dyn OverlayProvider>) {
        self.providers.push(provider);
    }

    /// 1 つも登録されていないか。真ならスキャンジョブを投入する意味が無い。
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// `dir` の一覧 `items` に対する状態を集める。**UI スレッドから呼んではならない。**
    ///
    /// 中断の口を持たないのは、重い部分が [`OverlayProvider::begin`] の 1 回に閉じていて
    /// （アイテムごとの [`OverlaySession::state`] は表引きだけ）、その 1 回は外部プロセスや
    /// ネットワークの中なのでどのみち割り込めないため。移動した後に返った結果は、
    /// 受け取る側が「今どのタブも表示していないフォルダー」として捨てる。
    pub fn scan(&self, dir: &VirtualPath, items: &[FileItem]) -> OverlayStates {
        let mut out = OverlayStates::default();
        for provider in &self.providers {
            let session = match provider.begin(dir) {
                Ok(Some(session)) => session,
                // 対象外は正常。ログにも出さない（ローカルの非 Git フォルダーを開くたびに
                // 出ると、本物の失敗が埋もれる）。
                Ok(None) => continue,
                Err(err) => {
                    log::warn!(
                        "[overlay] プロバイダー {} が {} の走査を開始できない: {err}",
                        provider.id(),
                        dir.to_string_lossy()
                    );
                    continue;
                }
            };
            let corner = provider.corner();
            for item in items {
                // `..` は隣のフォルダーの入口であって、このフォルダーの項目ではない。
                // 装飾の対象から外すのは #865 / #1274 と同じ判断。
                if item.file_type == FileType::ParentDir {
                    continue;
                }
                if let Some(state) = session.state(item) {
                    out.insert(&item.path, OverlayBadge { state, corner });
                }
            }
            // ここで session が落ちる ＝ Dolphin の endRetrieval。
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn file(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\repo\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn parent_dir() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    fn dir() -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from("C:\\repo"))
    }

    /// 呼び出し回数を数えるスパイ。`begin` が 1 回・`state` がアイテム数ぶん・`end`（Drop）が
    /// 1 回、という Dolphin の契約をそのまま観測する。
    #[derive(Default)]
    struct Calls {
        begin: AtomicUsize,
        state: AtomicUsize,
        end: AtomicUsize,
    }

    struct SpyProvider {
        id: &'static str,
        corner: OverlayCorner,
        calls: Arc<Calls>,
        /// `begin` の返り値。`None` は対象外、`Err` は失敗。
        outcome: Mutex<Result<bool, ()>>,
        /// 各アイテムへ返す状態（名前で引く）。
        states: HashMap<&'static str, OverlayState>,
    }

    struct SpySession {
        calls: Arc<Calls>,
        states: HashMap<&'static str, OverlayState>,
    }

    impl OverlaySession for SpySession {
        fn state(&self, item: &FileItem) -> Option<OverlayState> {
            self.calls.state.fetch_add(1, Ordering::SeqCst);
            self.states.get(item.name.as_str()).copied()
        }
    }

    impl Drop for SpySession {
        fn drop(&mut self) {
            self.calls.end.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl OverlayProvider for SpyProvider {
        fn id(&self) -> &'static str {
            self.id
        }

        fn corner(&self) -> OverlayCorner {
            self.corner
        }

        fn begin(&self, _dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError> {
            self.calls.begin.fetch_add(1, Ordering::SeqCst);
            match *self.outcome.lock().unwrap() {
                Ok(true) => Ok(Some(Box::new(SpySession {
                    calls: self.calls.clone(),
                    states: self.states.clone(),
                }))),
                Ok(false) => Ok(None),
                Err(()) => Err(AppError::Unknown("boom".to_string().into())),
            }
        }
    }

    fn spy(
        id: &'static str,
        corner: OverlayCorner,
        outcome: Result<bool, ()>,
        states: &[(&'static str, OverlayState)],
    ) -> (Arc<SpyProvider>, Arc<Calls>) {
        let calls = Arc::new(Calls::default());
        let provider = Arc::new(SpyProvider {
            id,
            corner,
            calls: calls.clone(),
            outcome: Mutex::new(outcome),
            states: states.iter().copied().collect(),
        });
        (provider, calls)
    }

    #[test]
    fn empty_registry_produces_no_badges() {
        let registry = OverlayProviderRegistry::new();
        assert!(registry.is_empty());
        let states = registry.scan(&dir(), &[file("a.txt")]);
        assert!(states.is_empty());
        assert!(states.badges(Path::new("C:\\repo\\a.txt")).is_empty());
    }

    #[test]
    fn session_lifecycle_matches_the_three_method_contract() {
        // begin は 1 回だけ（アイテムごとに開き直さない）、state はアイテム数ぶん、
        // end（Drop）はスキャン終了時に 1 回。ここが崩れると、ディレクトリ単位で
        // 1 回 I/O するという契約が黙って壊れる（例: git を 100 回起動する）。
        let (provider, calls) = spy(
            "spy",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("a.txt", OverlayState::Modified)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(provider);
        let items = vec![file("a.txt"), file("b.txt"), file("c.txt")];

        let states = registry.scan(&dir(), &items);

        assert_eq!(calls.begin.load(Ordering::SeqCst), 1);
        assert_eq!(calls.state.load(Ordering::SeqCst), 3);
        assert_eq!(calls.end.load(Ordering::SeqCst), 1);
        assert_eq!(
            states.badges(Path::new("C:\\repo\\a.txt")),
            &[OverlayBadge {
                state: OverlayState::Modified,
                corner: OverlayCorner::BottomRight,
            }]
        );
        // 状態を返さなかった項目はキーごと作らない。
        assert!(states.badges(Path::new("C:\\repo\\b.txt")).is_empty());
        assert_eq!(states.len(), 1);
    }

    #[test]
    fn parent_dir_is_never_asked() {
        // `..` は親フォルダーの項目。ここへバッジを出すと、隣のフォルダーの状態を
        // このフォルダーの行として見せることになる。
        let (provider, calls) = spy(
            "spy",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("..", OverlayState::Modified)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(provider);

        let states = registry.scan(&dir(), &[parent_dir(), file("a.txt")]);

        assert_eq!(
            calls.state.load(Ordering::SeqCst),
            1,
            "`..` にも問い合わせている"
        );
        assert!(states.is_empty());
    }

    #[test]
    fn unsupported_directory_is_not_an_error_and_yields_nothing() {
        let (provider, calls) = spy("spy", OverlayCorner::BottomRight, Ok(false), &[]);
        let mut registry = OverlayProviderRegistry::new();
        registry.register(provider);

        let states = registry.scan(&dir(), &[file("a.txt")]);

        assert_eq!(calls.begin.load(Ordering::SeqCst), 1);
        assert_eq!(calls.state.load(Ordering::SeqCst), 0);
        assert_eq!(
            calls.end.load(Ordering::SeqCst),
            0,
            "セッションを作っていない"
        );
        assert!(states.is_empty());
    }

    #[test]
    fn a_failing_provider_does_not_take_down_the_others() {
        // 1 つのプロバイダーの失敗で一覧の装飾が全部消えると、原因の切り分けができない。
        let (broken, broken_calls) = spy("broken", OverlayCorner::BottomRight, Err(()), &[]);
        let (working, _) = spy(
            "working",
            OverlayCorner::TopRight,
            Ok(true),
            &[("a.txt", OverlayState::Conflict)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(broken);
        registry.register(working);

        let states = registry.scan(&dir(), &[file("a.txt")]);

        assert_eq!(broken_calls.begin.load(Ordering::SeqCst), 1);
        assert_eq!(
            states.badges(Path::new("C:\\repo\\a.txt")),
            &[OverlayBadge {
                state: OverlayState::Conflict,
                corner: OverlayCorner::TopRight,
            }]
        );
    }

    #[test]
    fn providers_on_different_corners_stack_on_one_item() {
        let (first, _) = spy(
            "first",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("a.txt", OverlayState::Modified)],
        );
        let (second, _) = spy(
            "second",
            OverlayCorner::TopLeft,
            Ok(true),
            &[("a.txt", OverlayState::Untracked)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(first);
        registry.register(second);

        let states = registry.scan(&dir(), &[file("a.txt")]);

        assert_eq!(
            states.badges(Path::new("C:\\repo\\a.txt")),
            &[
                OverlayBadge {
                    state: OverlayState::Modified,
                    corner: OverlayCorner::BottomRight,
                },
                OverlayBadge {
                    state: OverlayState::Untracked,
                    corner: OverlayCorner::TopLeft,
                },
            ]
        );
    }

    #[test]
    fn the_first_registered_provider_wins_a_contested_corner() {
        // 同じ隅を 2 つが要求したとき、後勝ちだと登録順を変えただけで表示が変わる。
        // 「先に登録した方が勝つ」を固定しておくと、プロバイダーを足しても既存の表示は動かない。
        let (first, _) = spy(
            "first",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("a.txt", OverlayState::Modified)],
        );
        let (second, _) = spy(
            "second",
            OverlayCorner::BottomRight,
            Ok(true),
            &[("a.txt", OverlayState::Removed)],
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(first);
        registry.register(second);

        let states = registry.scan(&dir(), &[file("a.txt")]);

        assert_eq!(
            states.badges(Path::new("C:\\repo\\a.txt")),
            &[OverlayBadge {
                state: OverlayState::Modified,
                corner: OverlayCorner::BottomRight,
            }]
        );
    }
}
