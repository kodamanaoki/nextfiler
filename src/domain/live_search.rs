//! 検索結果一覧の追従（#2250 M2）。
//!
//! [`crate::domain::watcher::WatchableFileSystem::watch_subtree`] が届ける
//! [`FsEvent`](crate::domain::watcher::FsEvent) 列を検索条件で再照合し、検索結果一覧へそのまま
//! 当てられる変更列（[`LiveSearchChange`]）へ変える受け皿。presentation 側（M3）は検索ペインの
//! 起点ごとに `watch_subtree` を張って背景スレッドでイベントを溜め、ここへ通して返った変更を
//! 一覧モデルへ適用する——**丸ごと再走査はしない**。
//!
//! `FileSystem::as_live_search()` が `Some` を返す検索 FS だけがこの能力を持つ。既定は
//! `None`（＝該当イベントはフル再列挙へフォールバックさせる）。

use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::visibility_filter::VisibilityFilter;
use crate::domain::watcher::FsEvent;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// 検索結果一覧へ当てる 1 件の変更。
///
/// 適用順は [`LiveSearchFileSystem::rematch`] が返した `Vec` の順どおり——同じパスに対して
/// 複数件（例: `Remove` の後に同じパスの `Upsert`）が並ぶことがあり、受け取り側は列の順に
/// 適用する必要がある。
#[derive(Debug, Clone)]
pub enum LiveSearchChange {
    /// `path` の行を一覧から除く。`subtree` が真なら、`path` 配下（区切り境界つき、つまり
    /// `path` 自身と、`path` の下の完全な段を持つ子孫）の行もすべて除く。偽なら `path`
    /// 自身の行だけを除く。
    Remove { path: PathBuf, subtree: bool },
    /// `path`（= `item.path`）の行を足すか、既に一覧にあれば同じ `path` の行を置き換える。
    Upsert(FileItem),
}

/// 検索結果一覧を、起点フォルダーの監視イベントで追従させられる検索 FS の能力（#2250）。
///
/// [`FileSystem::as_live_search`](crate::domain::file_system::FileSystem::as_live_search) が
/// `Some` を返す FS のみこの経路に乗る。対応しない検索（サーバーサイド検索・空フォルダー
/// 条件）では呼び出し側が `None` を見てフル再列挙へフォールバックする。
pub trait LiveSearchFileSystem: Send + Sync {
    /// 再帰監視を張るべき起点の列（`base_fs` が読める絶対パス）。
    ///
    /// 複数フォルダー基点検索（`in:`）では 2 つ以上になる。呼び出し側はこの列の各要素へ
    /// [`WatchableFileSystem::watch_subtree`](crate::domain::watcher::WatchableFileSystem::watch_subtree)
    /// を張る。
    fn watch_roots(&self) -> Vec<PathBuf>;

    /// 起点 `root`（[`watch_roots`](Self::watch_roots) の 1 要素）で観測された監視イベント列
    /// `events` を検索条件で再照合し、一覧へ当てる変更列へ変える。
    ///
    /// `root` が `watch_roots()` のどの要素とも一致しなければ、空の `Vec` を返す
    /// （張り替え中に古い起点のイベントが遅延して届いた場合の安全側）。
    ///
    /// # 変換規則
    ///
    /// - [`FsEvent::Overflow`] は無視する（積まない）。呼び出し側はこの起点についてフル
    ///   再列挙へ倒すこと——このメソッドは差分適用専用で、情報欠落の穴埋めはしない。
    /// - [`FsEvent::Removed(rel)`] → `Remove { path: root.join(rel), subtree: true }`。
    /// - [`FsEvent::Renamed { old_name, new_name }`] → まず
    ///   `Remove { path: root.join(old_name), subtree: true }`、続けて `new_name` を
    ///   `Added` と同様に処理する（配下フォルダーの持ち込み走査も同様に行う）。
    /// - [`FsEvent::Added(rel)`] / [`FsEvent::Modified(rel)`] → `path = root.join(rel)`
    ///   を次の順で判定する:
    ///   1. `rel` の各段（親の段は `is_dir = true`、最後の段は項目自身の種別）が除外
    ///      パターン（`exclude:`）に掛かれば `Remove { path, subtree: true }` にして終える
    ///      （配下を辿らない——`walk` が除外フォルダーへ降りないのと同じ規約）。親の段が
    ///      `visibility`（一覧の表示の規則）で一覧から落ちるフォルダー（隠し属性・常時非表示
    ///      パターン）なら同じく `Remove { path, subtree: true }` にして終える（#2338）。
    ///   2. `base_fs.get_item(&path)` が `Err` なら `Remove { path, subtree: true }`
    ///      （既に消えている）。ただし [`AppError::OperationCancelled`] だけは `Err` のまま
    ///      伝播する。
    ///   3. `Ok(item)` なら、`walk` と同じ導出で所在（`relative_dir`）を組んで
    ///      `item.with_relative_dir(..)` にし、条件（`ItemFilter` 相当。名前・種類・
    ///      更新日時・タグ・内容）に一致すれば `Upsert(item)`、しなければ
    ///      `Remove { path, subtree: false }`。ただし `item` 自身が `visibility` で一覧から
    ///      落ちるなら、条件を問わず `Remove { path, subtree: true }`（#2338。フォルダーに
    ///      隠し属性が付いたとき、それまで出ていた配下もここで消える）。
    ///   4. **`Added` のときだけ**（`Modified` では降りない）、`item` が再帰可能な
    ///      フォルダー（`Directory` かつ reparse point でない）なら、配下を通常の走査
    ///      （`walk`）で辿り、見つかった項目をすべて `Upsert` として追加で積む——外から
    ///      持ち込まれたフォルダーは配下 1 件ごとのイベントが来ないため。走査は
    ///      `visibility` で落ちるフォルダーへ降りない。
    ///
    /// `visibility` は一覧を列挙したときと同じ規則（`None` は規則なし＝降下を絞らない）。
    /// **隠し属性を外したフォルダーの配下は戻らない**——属性の変更は `Modified` で届き、
    /// `Modified` ではフォルダーへ降りないため（中身の変更のたびに届くので、降りると重い）。
    /// 次の再列挙（F5）で戻る。
    ///
    /// キャンセルは `cancel` へ伝播する（内容検索の読み取り・配下走査の双方）。
    fn rematch(
        &self,
        root: &Path,
        events: &[FsEvent],
        visibility: Option<&VisibilityFilter>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<LiveSearchChange>, AppError>;
}
