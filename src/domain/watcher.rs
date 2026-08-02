//! ファイルシステム変更監視のケイパビリティ抽象（Issue #693）。
//!
//! `FileSystem` に `as_watchable()` を追加し、フォルダーの外部変更（作成/削除/リネーム/更新）を
//! 検知する能力を FS ごとに任意実装できるようにする受け皿。ローカルは
//! `ReadDirectoryChangesW`（`infrastructure::directory_watcher`）をラップし、クラウドは将来
//! Microsoft Graph delta query / Dropbox longpoll+cursor / Google Drive changes API を
//! この trait の実装として差し込める。
//!
//! 変更内容は監視ルート直下の **基底名** を運ぶ正規化済み [`FsEvent`] 列として共有バッファへ
//! 蓄積し、受信側（presentation の差分適用 #548/#549）がドレインして種別ごとに反映する。
//! 情報欠落時は [`FsEvent::Overflow`] を入れ、受信側はフル再列挙へフォールバックする。

use crate::domain::error::AppError;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 監視ルート直下の変更を表す正規化済みファイルシステムイベント。監視ルート直下の **基底名**
/// （非再帰監視なので相対名 = 直下の子の名前）を運ぶ。`Renamed` は監視実装側で OLD/NEW を
/// ペアリングして 1 件に合成したもの。`Overflow` は情報欠落（バッファ溢れ / カーソルリセット等）で、
/// 受信側はフル再列挙へフォールバックする。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsEvent {
    /// エントリ追加。
    Added(String),
    /// エントリ削除。
    Removed(String),
    /// 既存エントリの内容変更（サイズ / 更新日時 / 属性）。
    Modified(String),
    /// リネーム（OLD/NEW ペアを 1 件に合成）。
    Renamed { old_name: String, new_name: String },
    /// 情報欠落。差分適用不能としてフル再列挙へフォールバックさせる。
    Overflow,
}

/// 稼働中のフォルダー監視ハンドル。`Drop` で監視を確実に停止する（ハンドル/スレッドのリークなし）。
/// 具体的な停止手順は各実装（ローカルは `CancelIoEx` → ハンドル解放 → スレッド終了）に委ねる。
pub trait DirectoryWatch: Send {
    /// 監視が実際に張られた（= arming 完了）まで待つ観測点 (#1155)。
    ///
    /// `watch()` の復帰は「監視を開始する手続きに入った」ことしか保証しない。ローカル実装のように
    /// 別スレッドが OS へ監視要求（`ReadDirectoryChangesW`）を出す構造では、復帰直後に起こした変更が
    /// 要求発行前に落ちて取りこぼされる。この窓を待ちで閉じるための観測点で、arming 完了までブロックし
    /// 成否を返す。
    ///
    /// - `true`: 監視要求の発行に成功済み。以後に起こした変更は検知対象になる。
    /// - `false`: `timeout` 内に確定しなかった、または発行に失敗して監視が立ち上がらなかった。
    ///
    /// 監視要求の発行が同期的に完結する（`watch()` の復帰時点で既に張られている）実装は、待たずに
    /// `true` を返してよい。
    fn wait_until_armed(&self, timeout: Duration) -> bool;
}

/// フォルダーの外部変更を監視できる `FileSystem` の能力（#693）。
///
/// [`FileSystem::as_watchable`](crate::domain::file_system::FileSystem::as_watchable) が
/// `Some` を返す FS のみ監視できる。監視できない FS（既定）では呼び出し側が監視なしへ
/// フォールバックする。
pub trait WatchableFileSystem: Send + Sync {
    /// `path` フォルダーの非再帰監視を開始する。変更検知時（デバウンス満了時）に `on_change` を
    /// 呼ぶ。`on_change` は presentation 側で UI スレッドへ通知を post するクロージャを渡す想定
    /// （実装層は UI メッセージを知らない）。
    ///
    /// - `events`: `Some` のとき、変更を [`FsEvent`] へ正規化して列へ蓄積する（リスト差分更新
    ///   #548・ツリー差分更新 #549）。`None` では解析せず通知のみで、通知後の処理は呼び出し側
    ///   次第（現在の唯一の利用先は親ディレクトリ監視 #552 で、受信側は表示フォルダー自身の
    ///   存在確認のきっかけに使う）。
    ///
    /// 監視を開始できない（実体のないパス・アクセス不可・未対応）場合は `Err` を返すので、
    /// 呼び出し側は監視なしにフォールバックする。返した [`DirectoryWatch`] を drop すると停止する。
    ///
    /// **この呼び出しはブロックしてはならない (#1214)。** 唯一の呼び出し元は UI スレッドで、
    /// 監視対象がネットワークドライブだと OS への監視要求（ハンドルのオープン等）が数十秒
    /// 返らないことがある。時間のかかる手続きは実装側が背景スレッドへ逃がし、その失敗は
    /// `Err` ではなく [`DirectoryWatch::wait_until_armed`] の `false`（とイベントが届かない
    /// こと）として表す。`Err` で表せるのは即時に判る失敗のみ。
    fn watch(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
    ) -> Result<Box<dyn DirectoryWatch>, AppError>;
}
