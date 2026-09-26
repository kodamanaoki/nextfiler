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

/// 監視ルート直下の変更を表す正規化済みファイルシステムイベント。非再帰監視（[`watch`]）では
/// 監視ルート直下の **基底名**（直下の子の名前）を運ぶ。再帰監視（[`watch_subtree`]）では
/// **監視ルートからの相対パス**（Windows の `\` 区切り。直下の子なら基底名と同じ）を運ぶ。
/// `Renamed` は監視実装側で OLD/NEW をペアリングして 1 件に合成したもの。`Overflow` は情報欠落
/// （バッファ溢れ / カーソルリセット等）で、受信側はフル再列挙へフォールバックする。
///
/// [`watch`]: WatchableFileSystem::watch
/// [`watch_subtree`]: WatchableFileSystem::watch_subtree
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

/// 稼働中のフォルダー監視ハンドル。`Drop` で停止を要求し、後始末（スレッド回収・ハンドル解放）
/// は実装側が背景で完遂する。**`Drop` は呼び出しスレッドをブロックしない (#1214)**:
/// 実装内部が OS 呼び出しでブロック中でも、回収は背景に任せて即復帰する（ローカル実装は
/// 回収専用スレッドが `join` → ハンドル解放を見届ける。例外は資源枯渇で回収スレッド自体を
/// 作れない場合のみで、そのときローカル実装は停止イベント 1 個のリークを許容する）。
///
/// 非ブロッキング化の帰結として、**`Drop` は進行中の処理とは同期しない**。停止は「実装側が
/// 停止要求を観測したら新規の監視 I/O を止め、保留中の I/O を中断して畳む」という観測ベースの
/// 手続きで、要求と観測の間に競合した開始処理（ハンドルのオープンや監視要求の発行）はあり得る
/// （いずれ停止観測で畳まれる）。同様に、既に走り出したコールバック（`on_change`）が `Drop`
/// 復帰後に完了し、通知が届くこともある（同期 join 時代も post 済み・未処理の通知は同様に
/// 届いた）。通知を受けた側は現在の状態（監視の張り替え・場所の一致）と照合して扱うこと。
/// 既存の presentation は watcher 差し替えで旧 `events` ごと破棄するため、遅延通知は無害に
/// 空振りする。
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

    /// 監視がまだ動いているか（#2250）。
    ///
    /// ローカル実装は監視中のフォルダー自身が消えると監視を畳んで終わる（#572）。表示フォルダーの
    /// 監視ならペインが祖先へ移る（#552）ので問題にならないが、検索の起点にはその仕組みが無く、
    /// 「同じ起点なら張り替えない」ガードが**止まった監視を持ち続ける**。張り替えの判定はここで
    /// 生死を見て、止まっていれば張り直す。既定は `true`（止まり方を持たない実装）。
    fn is_alive(&self) -> bool {
        true
    }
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
    /// - `debounce`: 変更検知後に追加の変更をまとめる窓（#1375）。窓内に変更が続けば延長し、
    ///   落ち着いてから `on_change` を 1 回だけ呼ぶ。**監視ごとに渡し切り**で、後から変えるには
    ///   張り直す（設定変更で張り直すのは呼び出し側の責務）。値の既定とクランプは
    ///   application 層の `WatchTuning` が持ち、ここは受け取った窓をそのまま使う。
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
        debounce: Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError>;

    /// `path` フォルダーの**再帰**監視（`bWatchSubtree` 相当）を開始する。サブツリー配下（子孫の
    /// 深さを問わない）の変更を検知する点を除き、契約は [`watch`](Self::watch) と同じ:
    /// 非ブロッキング（#1214）・オープン失敗は `wait_until_armed` の `false` として現れる・
    /// 一時的な失敗からの回復は実装側の責務・`debounce` の意味も同じ。
    ///
    /// 違うのは `events` に積まれる [`FsEvent`] が運ぶ名前だけで、**監視ルートからの相対パス**
    /// （Windows の `\` 区切り）になる（直下の子なら基底名と同じ）。
    ///
    /// 監視を開始できないことがその場で判る場合（未対応 FS・資源枯渇等）のみ `Err` を返す。
    /// 既定実装は未対応として常に `Err(AppError::Unsupported)` を返す。
    fn watch_subtree(
        &self,
        _path: &Path,
        _on_change: Box<dyn Fn() + Send + 'static>,
        _events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        _debounce: Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        Err(AppError::Unsupported)
    }
}
