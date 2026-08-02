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

/// 稼働中のフォルダー監視ハンドル。`Drop` で停止を開始し、後始末（スレッド回収・ハンドル解放）
/// まで実装側が完遂する（リークなし）。**`Drop` は呼び出しスレッドをブロックしない (#1214)**:
/// 実装内部が OS 呼び出しでブロック中でも、回収は背景に任せて即復帰する（ローカル実装は
/// 回収専用スレッドが `join` → ハンドル解放を見届ける）。呼び出し側が「drop した時点で
/// 監視は止まったもの」と扱ってよいのは変わらない（以後イベントは届かない）。
pub trait DirectoryWatch: Send {
    /// 監視が実際に張られた（= arming 完了）まで待つ観測点 (#1155)。
    ///
    /// `watch()` の復帰は「監視を開始する手続きに入った」ことしか保証しない。ローカル実装のように
    /// 別スレッドが OS へ監視要求（`ReadDirectoryChangesW`）を出す構造では、復帰直後に起こした変更が
    /// 要求発行前に落ちて取りこぼされる。この窓を待ちで閉じるための観測点で、arming 完了までブロックし
    /// 成否を返す。
    ///
    /// - `true`: 監視要求の発行に成功済み。以後に起こした変更は検知対象になる。
    /// - `false`: `timeout` 内に確定しなかった、または**初回の**立ち上げに失敗した（対象を
    ///   開けない等）。確定した結果は覆らないが、実装が背景で回復を担う場合（ローカル実装の
    ///   オープンリトライ, #1214）、`false` 確定後に監視が立ち上がりイベントが届き始めることは
    ///   ある。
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
    /// 監視を開始できないことが**その場で判る**場合（未対応 FS・資源枯渇等）のみ `Err` を返し、
    /// 呼び出し側は監視なしにフォールバックする。返した [`DirectoryWatch`] を drop すると停止する。
    ///
    /// **この呼び出しはブロックしてはならない (#1214)。** 唯一の呼び出し元は UI スレッドで、
    /// 監視対象がネットワークドライブだと OS への監視要求（ハンドルのオープン等）が数十秒
    /// 返らないことがある。時間のかかる手続きは実装側が背景スレッドへ逃がすため、対象を開けない
    /// （実体のないパス・アクセス不可）失敗は `Err` ではなく
    /// [`DirectoryWatch::wait_until_armed`] の `false`（とイベントが届かないこと）として現れる。
    /// この失敗は呼び出し側から観測されず、呼び出し側の「同一パスなら張り替えない」ガードにより
    /// 再装着もされないので、**一時的な失敗からの回復（リトライ等）は実装側の責務**（ローカル
    /// 実装はワーカーが停止要求を待ちながらオープンをリトライする）。
    fn watch(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
    ) -> Result<Box<dyn DirectoryWatch>, AppError>;
}
