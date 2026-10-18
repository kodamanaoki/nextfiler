//! `FileSystem` / [`WritableFileSystem`] の WebDAV 実装（#870）。
//!
//! 非同期 reqwest（[`WebDavClient`]）を
//! [`block_on_async`] で同期契約へ橋渡しする（クラウド基盤と同じ async→sync 方式）。
//! 接続プールを持たないのは、HTTP 接続の再利用を reqwest の内部プールが担うため。
//!
//! # サーバーサイド COPY / MOVE
//!
//! 素の WebDAV は `COPY` / `MOVE`（RFC 4918 §9.8 / §9.9）を持つため、同一サーバー内の
//! コピー・移動をダウンロード＋アップロードなしに完結できる。両方を実装したうえで
//! [`supports_native_transfer`](WritableFileSystem::supports_native_transfer) を `true` にし、
//! 共通層のクロス FS ストリーミング経路へ落ちないようにする（FTP はサーバーサイド copy が
//! 無いため `false` のままだった点が対照的）。
//!
//! その代償として、**同一サーバー内 copy/move の衝突解決は本 FS の責務**になる。ジョブ層
//! （`job_manager::jobs`）はネイティブ転送経路では自ら解決せず `ConflictResolver` を
//! `copy_items` / `move_items` へ渡すだけなので、ここで宛先の衝突を検出して
//! `Overwrite` / `Skip` / `Cancel` を尊重しないと既存ファイルを無確認で上書きしてしまう
//! （`GraphFileSystem` と同じ責務分担）。
//!
//! # 項目ごとの往復は 1 回（#960）
//!
//! 削除・コピー・移動・改名・複製は、**対象 1 件につきリクエスト 1 本**で完結させる。
//! 以前は本命のリクエストの前に `PROPFIND` を足していた（対象がコレクションかの判定と、
//! 転送先の存在確認）が、どちらも他の手段で代替できる:
//!
//! - **種別判定** → 不要にした。末尾 `/` はリダイレクト応答から補い（#962）、`Depth` は
//!   送らずに RFC の既定（コレクションなら infinity）へ委ねる。
//! - **宛先の存在確認** → `Overwrite: F` で投げたときの 412 で知る（RFC 4918 §9.8.5 /
//!   §9.9.4）。衝突したときだけ上書き再送の 1 往復を足す。
//!
//! リモート相手ではレイテンシが件数倍で効くため、多数選択時の体感差が大きい。
//!
//! [`block_on_async`]: crate::infrastructure::async_utils::block_on_async

use crate::application::unique_name::resolve_duplicate_name;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    NativeCopyOutcome, ProgressInfo, TransferDest, TrashedItem, WebOpenableFileSystem,
    WritableFileSystem, exists_from_lookup, split_transfer_result,
};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use crate::infrastructure::webdav_filesystem::client::{
    CopyMoveOutcome, WebDavClient, href_to_server_path, normalize_server_path,
};
use crate::infrastructure::webdav_filesystem::propfind::DavEntry;
use crate::infrastructure::webdav_filesystem::transfer::{WebDavWriter, open_read};
use reqwest::Method;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// WebDAV サーバー 1 台を表すファイルシステム。
pub struct WebDavFileSystem {
    client: WebDavClient,
    /// 表示・エラーメッセージ用のホスト名（`host:port`）。
    endpoint: String,
}

impl WebDavFileSystem {
    /// 構築済みクライアントからファイルシステムを作る。この時点では接続しない。
    pub fn new(client: WebDavClient, endpoint: String) -> Self {
        Self { client, endpoint }
    }

    /// 内包するクライアントを借用する（接続検証などで使う）。
    pub fn client(&self) -> &WebDavClient {
        &self.client
    }

    /// 単一項目のメタデータを取得する（`PROPFIND Depth: 0`）。
    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        let server_path = to_server_path(path);
        let entries = block_on_async(self.client.propfind(&server_path, 0))??;
        let entry = entries
            .into_iter()
            .next()
            .ok_or_else(|| AppError::PathNotFound(format!("{}{}", self.endpoint, server_path)))?;
        Ok(to_file_item(&entry, &server_path))
    }

    /// `COPY` / `MOVE` を `Overwrite: F` で一度投げ、宛先が既存（412）なら
    /// [`ConflictResolver`] の判断に従って上書き再送する。`Skip` なら `Ok(false)`（飛ばした）。
    ///
    /// 本 FS は [`supports_native_transfer`](WritableFileSystem::supports_native_transfer) が
    /// `true` のため、同一サーバー内の copy/move は共通層のストリーミング経路を通らず
    /// **ここが唯一の衝突判定点**になる。ここを省くと既存ファイルを無確認で上書きしてしまう
    /// （`GraphFileSystem` の copy_items / move_items と同じ責務分担）。
    ///
    /// 宛先の存在は PROPFIND で先に確かめず、`Overwrite: F` の 412 で知る（#960）。衝突が
    /// 無い通常ケースで往復が 1 回減り、衝突時だけ再送の 1 往復を足す形になる。
    ///
    /// この形は**サーバーが `Overwrite: F` を守ること**に全面的に依存する。守らないサーバーは
    /// 既存の宛先を上書きしたうえで 2xx を返すため、ユーザーに尋ねる機会ごと消える。RFC 4918
    /// §10.6 は「宛先が存在し `Overwrite: F` なら操作は**失敗しなければならない**」と定めており、
    /// ライブ検証でも wsgidav と Nextcloud（SabreDAV）の双方で `Skip` が宛先を保つことを確かめて
    /// いる（`live_copy_conflict_respects_skip_and_overwrite`）。この前提を疑うことになったら、
    /// 削れるのは往復ではなく安全性のほうなので、PROPFIND を戻す判断になる。
    ///
    /// `attempt` は同じ転送を宛先と `Overwrite` を変えて投げ直すためのクロージャ
    /// （引数は宛先のサーバー絶対パスと `Overwrite` ヘッダーの値）。
    ///
    /// 「両方残す」（#801）も同じ 412 を使う。空いている名前を PROPFIND で探すのではなく、
    /// 候補名へ `Overwrite: F` で投げて 412 が返れば「その名前は埋まっている」と読む。
    /// 判定手段を 1 つに保てるうえ、確認と書き込みの間に他者が同名を作る隙も無い。
    ///
    /// [`ConflictResolver`]: crate::domain::job_ui::ConflictResolver
    fn transfer_resolving_conflict(
        &self,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        src_path: &str,
        dest_dir: &str,
        name: &str,
        attempt: impl Fn(&str, bool) -> Result<CopyMoveOutcome, AppError>,
    ) -> Result<bool, AppError> {
        let target = join_server_path(dest_dir, name);
        if attempt(&target, false)? == CopyMoveOutcome::Completed {
            return Ok(true);
        }
        // 宛先が既存。判断そのものは純粋関数へ委ねる（ネットワーク無しで単体テストできるよう
        // にするため）。比較材料の PROPFIND は**ここまで来たときだけ**走る（#960 が削ったのは
        // 全項目ぶんの往復で、競合時の 2 往復は直後にユーザーの応答を待つ場面）。
        let info = if conflict.needs_conflict_info() {
            self.conflict_info(src_path, &target, name)
        } else {
            // 「すべて〜」が確定した後は尋ねないので、比較材料の PROPFIND ごと省く。
            crate::domain::job_ui::ConflictInfo::named(name)
        };
        match decide_conflict(conflict, true, &info)? {
            ConflictAction::Skip => Ok(false),
            ConflictAction::Overwrite => {
                attempt(&target, true)?;
                Ok(true)
            }
            ConflictAction::KeepBoth => {
                let mut taken = vec![name.to_string()];
                // 上限は暴走止め。`Overwrite: F` を守らないサーバー相手でも、ここは 412 が
                // 返り続けるだけなので無限には回らないが、念のため打ち切る。
                for _ in 0..KEEP_BOTH_MAX_ATTEMPTS {
                    let candidate = resolve_duplicate_name(name, |c| taken.iter().any(|t| t == c));
                    let candidate_target = join_server_path(dest_dir, &candidate);
                    if attempt(&candidate_target, false)? == CopyMoveOutcome::Completed {
                        return Ok(true);
                    }
                    taken.push(candidate);
                }
                Err(AppError::AlreadyExists(target))
            }
            // `Proceed` は「宛先が無い」ときの答えで、412 を受けた後のここへは来ない。
            ConflictAction::Proceed => {
                debug_assert!(false, "宛先が既存なのに Proceed が返った");
                Ok(false)
            }
        }
    }

    /// `copy_items` の本体。実際に送った（スキップでない）項目の出所を `sent` へ控える（#1387）。
    /// 途中で `Err` になっても、それまでの控えは残る。
    #[allow(clippy::too_many_arguments)]
    fn copy_items_recording(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        sent: &mut Vec<PathBuf>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let dest_dir = to_server_path(dest);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let src_path = to_server_path(src);
            // 宛先で名乗る名前（#1479）。`transfer_resolving_conflict` は `name` から
            // `Destination` を組み、衝突の有無もその綴りで見るので、ここだけで足りる。
            let name =
                crate::domain::file_system::dest_name_at(dest_names, i, &base_name(&src_path));
            let copied = self.transfer_resolving_conflict(
                conflict,
                &src_path,
                &dest_dir,
                &name,
                |target, overwrite| block_on_async(self.client.copy(&src_path, target, overwrite))?,
            )?;
            if !copied {
                continue; // Skip
            }
            sent.push(src.clone());
            emit_progress(progress_callback, src, i, total);
        }
        // 実宛先（競合時の自動リネーム）を捕捉しない → 空 Vec（非可逆、Undo 対象外）。
        Ok(Vec::new())
    }

    /// 競合ダイアログへ渡す比較材料を集める（#801）。取れなかった側は空のまま渡し、
    /// ダイアログがその行を省く。
    ///
    /// 宛先の実名も同じ PROPFIND から添える（#1186）。WebDAV は
    /// [`NameEquivalence::Exact`] なので実際には `name` と一致するはずだが、それを判断するのは
    /// ダイアログ側（食い違ったときだけ両側へ実名を出す）で、ここは取れた事実をそのまま運ぶ。
    ///
    /// [`NameEquivalence::Exact`]: crate::domain::file_system::NameEquivalence::Exact
    fn conflict_info(
        &self,
        src_path: &str,
        target: &str,
        name: &str,
    ) -> crate::domain::job_ui::ConflictInfo {
        use crate::domain::job_ui::{ConflictInfo, ConflictSide};
        let stat = |server_path: &str| self.stat(Path::new(server_path)).ok();
        let side = |item: Option<&FileItem>| item.map(ConflictSide::of).unwrap_or_default();
        let existing = stat(target);
        let info = ConflictInfo::new(name, side(stat(src_path).as_ref()), side(existing.as_ref()));
        match existing {
            Some(item) => info.with_dest_name(item.name),
            None => info,
        }
    }
}

/// 「両方残す」で試す候補名の上限。
const KEEP_BOTH_MAX_ATTEMPTS: usize = 100;

/// [`Path`] をサーバー上の絶対パス（`/` 区切り）へ変換する。
///
/// # 呼び出し規約
///
/// 渡すのは **`VirtualPath::fs_boundary_path()` 由来のサーバー絶対パス**（`/dav/docs`）であって、
/// 正規 URL（`webdav://user@host:port/dav/docs`）ではない。本関数は先頭に `/` を足すだけなので、
/// URL を渡されても**それらしいサーバーパスに化けてしまう**。そこで規約違反を
/// [`debug_assert_server_path`] で検出して鳴らす（経緯は同関数のモジュール doc を参照）。
fn to_server_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("WebDAV", &raw);
    if raw.is_empty() {
        return "/".to_string();
    }
    if raw.starts_with('/') {
        raw
    } else {
        format!("/{raw}")
    }
}

/// `parent` の下に `name` を連ねたサーバーパスを作る。
fn join_server_path(parent: &str, name: &str) -> String {
    let base = parent.trim_end_matches('/');
    format!("{base}/{name}")
}

/// サーバーパスの末尾要素（表示名）を返す。ルートは空文字。
fn base_name(server_path: &str) -> String {
    server_path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// [`DavEntry`] を [`FileItem`] へ変換する。
///
/// 名前は `displayname` ではなく **href から導く**。`displayname` を返さないサーバーがあり、
/// また返す場合でも実際のパス要素と食い違うことがあるため（パスの一貫性を優先する）。
fn to_file_item(entry: &DavEntry, server_path: &str) -> FileItem {
    let file_type = if entry.is_collection {
        FileType::Directory
    } else {
        FileType::File
    };
    let name = {
        let from_path = base_name(server_path);
        if from_path.is_empty() {
            // サーバールート。表示名にはエンドポイントではなく `/` を使う。
            "/".to_string()
        } else {
            from_path
        }
    };
    FileItem::new(
        name,
        PathBuf::from(server_path),
        file_type,
        if entry.is_collection {
            0
        } else {
            entry.content_length
        },
        entry.last_modified,
        0,
    )
    .with_created(entry.created)
}

/// 衝突解決を持たない転送（改名・複製）の結果を [`Result`] へ畳む。
///
/// `Overwrite: F` の 412 は転送の失敗ではなく「宛先が既存」を表す通常の結果になった（#960）
/// ため、衝突を尋ねる相手がいない呼び出しでは**ここでエラーへ戻す**。省くと、何もしていない
/// のに成功したことになってしまう。
fn expect_completed(outcome: CopyMoveOutcome, dest: &str) -> Result<(), AppError> {
    match outcome {
        CopyMoveOutcome::Completed => Ok(()),
        CopyMoveOutcome::DestinationExists => Err(AppError::AlreadyExists(dest.to_string())),
    }
}

/// 宛先が既存だったときに `COPY` / `MOVE` をどう投げ直すか（[`decide_conflict`] の結果）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictAction {
    /// 競合していない。`Overwrite: F` のまま送ってよい。
    Proceed,
    /// `Overwrite: T` で同じ宛先へ送り直す。
    Overwrite,
    /// 既存を残し、空いている別名へ送る（#801）。
    KeepBoth,
    /// この項目を飛ばす。
    Skip,
}

/// 宛先の存在有無から `COPY` / `MOVE` の投げ直し方を決める（純粋関数）。
///
/// - 宛先が無い → `Proceed`（`Overwrite: F` で送る。競合しない）
/// - 宛先あり + `Overwrite` / `KeepBoth` / `Skip` → それぞれ同名の [`ConflictAction`]
/// - 宛先あり + `Cancel` → `Err(OperationCancelled)`
fn decide_conflict(
    conflict: &mut crate::domain::job_ui::ConflictResolver,
    dest_exists: bool,
    info: &crate::domain::job_ui::ConflictInfo,
) -> Result<ConflictAction, AppError> {
    use crate::domain::job_ui::ConflictResolution;
    if !dest_exists {
        return Ok(ConflictAction::Proceed);
    }
    match conflict.resolve(info) {
        ConflictResolution::Overwrite => Ok(ConflictAction::Overwrite),
        ConflictResolution::KeepBoth => Ok(ConflictAction::KeepBoth),
        ConflictResolution::Skip => Ok(ConflictAction::Skip),
        ConflictResolution::Cancel => Err(AppError::OperationCancelled),
    }
}

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

/// 件数ベースの進捗を通知する（WebDAV の単位操作はバイト進捗を返さないため 0 を入れる）。
fn emit_progress(
    callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    path: &Path,
    index: usize,
    total: usize,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items: total,
            processed_items: index + 1,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: base_name(&to_server_path(path)),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl FileSystem for WebDavFileSystem {
    /// 接続先の identity（host / port / user / secure）にサーバー上の絶対パスを載せる（#2714）。
    /// `webdav_filesystem::endpoint_profile` と同じ組で、`WebDavSchemeProvider` が同じ FS へ解決する。
    fn item_location(&self, path: &Path) -> Option<VirtualPath> {
        Some(VirtualPath::WebDav {
            host: self.client.host().to_string(),
            port: self.client.port(),
            user: self.client.user().to_string(),
            path: path.to_string_lossy().into_owned(),
            secure: self.client.is_secure(),
        })
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let dir = to_server_path(path);
        let entries = block_on_async(self.client.propfind(&dir, 1))??;
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }

        // `dir` は既にデコード済みのサーバーパスなので、デコードせず末尾 `/` だけを揃える
        // （`href_to_server_path` を通すと二重デコードになり、名前に `%` を含む項目で一致しない）。
        let dir_normalized = normalize_server_path(&dir);
        let mut items = Vec::with_capacity(entries.len());
        for entry in &entries {
            let child = href_to_server_path(&entry.href);
            // `Depth: 1` は対象コレクション自身も含む（RFC 4918 §9.1）。自分自身は除く。
            if child == dir_normalized {
                continue;
            }
            items.push(to_file_item(entry, &child));
        }
        // フォルダー優先＋名前順（大文字小文字を無視）に整える。サーバーの返却順は
        // 規定が無く実装依存のため、クライアント側で安定させる。
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// `stat`（PROPFIND）の失敗を「無い」に畳まない（#2139）。404/410 は `PathNotFound` に
    /// 写っている（[`crate::infrastructure::webdav_filesystem::error`]）ので、それだけ
    /// `Ok(false)`。通信断・認証切れは `Err` のまま上げる。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(self.stat(path))
    }

    /// WebDAV のリソースパスは大小を区別する（#970）。サーバー実装によっては非区別のことも
    /// あるが、区別する側を既定にして「大小のみ変える改名が既存リソースを上書きする」経路を
    /// 塞ぐ（`MOVE` は `Overwrite: F` で 412 になるが、衝突は実行前に検出したい）。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let server_path = to_server_path(path);
        let url = self.client.url_for(&server_path, false);
        // ストリーミングは 401 を受けても再送できないので、先に認証を整えておく
        // （Basic で通ると分かっているサーバーでは往復ゼロ）。
        block_on_async(self.client.refresh_auth_for_transfer(&url))?;
        let request = self.client.authorized_request(Method::GET, &url)?;
        open_read(request, format!("GET {server_path}"))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// OS シェルで直接実行できない代わりに、Web URL 経由の外部オープンに対応する（#1030）。
    /// 接続先はどの項目でも同じ形の直リンクを組み立てられるため無条件に公開する。
    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        Some(self)
    }

    /// クライアントごと無効化する（#1593）。WebDAV は接続プールを持たない代わりに
    /// **資格情報をクライアントが保持している**ため、ここを塞がないと、キャッシュから外した
    /// あともタブや実行中ジョブが掴んだ複製で操作を続けられてしまう。詳細は
    /// [`WebDavClient::retire`]。
    fn retire(&self) {
        self.client.retire();
    }
}

// ─── WebOpenableFileSystem トレイト実装（#1030）───────────────────────────

/// WebDAV の項目 URL は `https://{host}[:{port}]/{path}` という**拡張子で終わる直リンク**
/// なので、ブラウザー用（`browser_url`）とデスクトップ Office 用（`document_url`）が同じ
/// URL になる（SharePoint / OneDrive for Business と同型）。
///
/// Office のデスクトップ版は WebDAV エンドポイントを直接開いて編集・保存まで行える
/// （個人用 OneDrive の直リンク `d.docs.live.net` がまさに WebDAV エンドポイントで、
/// #858 でこの経路が成立している）。
///
/// ただし **`document_url` は「Office が開けると分かっている接続」でしか出さない**。
/// NextFiler の資格情報も TOFU で受理した証明書も Office へは引き継がれず、Office が自分で
/// 認証・検証をやり直すため、こちらの接続が成立していても向こうが失敗しうる。しかも
/// `ShellExecuteW` は URI を渡した時点で成功を返すので、**失敗を検出してフォールバックする術が
/// 無い**（空の Excel が起動して終わる ＝ 無反応と区別が付かない）。実機で確かめた挙動:
///
/// | 接続 | Office |
/// | --- | --- |
/// | 平文 HTTP + 匿名 | **開ける**。`OPTIONS` → `LOCK` → `GET` → `PROPFIND` → `UNLOCK`（保護ビュー） |
/// | 平文 HTTP + Basic / Digest | 401 のまま**認証を試みない**（#1030） |
/// | HTTPS（Windows が検証できる証明書）+ 匿名 | **開ける**。平文匿名と同じ列が届く（#1035） |
/// | HTTPS（同上）+ Basic | 401 のまま諦める。`Authorization` を一度も送らない（#1035） |
/// | HTTPS + TOFU でだけ受理した証明書 | **TLS ハンドシェイクで切断**。サーバーへリクエストが 1 本も届かない |
///
/// 成立する側だけを Office 経路に載せ、他はすべて `browser_url` へ倒す。ブラウザーは 401 なら
/// 認証を尋ね、証明書が怪しければ警告を出すので、**どう転んでも画面に何かが出る**（実機で確認）。
///
/// HTTPS を判別できるのは、TOFU とは別に Windows 証明書ストアでの連鎖検証をハンドシェイク中に
/// 済ませているため（#1035、`infrastructure::cert_tofu::platform_trust`）。Office / schannel と
/// 同じストアを見るので判定が食い違わない。
///
/// **資格情報が要るサーバーはスキームに関わらず開けない**。#1035 の起票時は「Windows 既定の
/// `BasicAuthLevel = 1` ＝ Basic は SSL 限定」から HTTPS なら認証も通ると見込んでいたが、実機では
/// TLS を越えた後も `Authorization` を一度も送らずに諦めた（Windows の WebDAV 資格情報が
/// キャッシュ済みでも同じ。`net use` 経由なら同じサーバーへ Basic で認証できるので、TLS でも
/// Basic でもなく Office の `ofe|u|` 経路が資格情報を尋ねないことが原因）。
impl WebOpenableFileSystem for WebDavFileSystem {
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        Ok(self.client.web_url(&to_server_path(path)))
    }

    fn document_url(&self, path: &Path) -> Result<String, AppError> {
        if !office_can_open(
            self.client.is_secure(),
            self.client.has_credentials(),
            self.client.has_platform_trusted_cert(),
        ) {
            return Err(AppError::ExternalOpenUnavailable);
        }
        Ok(self.client.web_url(&to_server_path(path)))
    }
}

/// デスクトップ Office が自力で開けると分かっている接続か（#1030 / #1035）。
///
/// 上の表を式にしたもの。判断材料はすべて接続時に確定済みの値で、ネットワークにも触れない。
/// 迷ったら偽（＝ブラウザー経路）に倒す — 誤って真を返すと、失敗を検出できないまま空の Office が
/// 起動して終わる。
fn office_can_open(secure: bool, has_credentials: bool, platform_trusted: bool) -> bool {
    // 認証が要るサーバーはスキームを問わず開けない。Office の `ofe|u|` 経路は
    // `Authorization` を送らず、資格情報を尋ねもしない（HTTPS でも同じ。実機で確認）。
    if has_credentials {
        return false;
    }
    // HTTPS は Windows が検証できる証明書のときだけ。TOFU でだけ受理した証明書は
    // Office 側が TLS ハンドシェイクで切る。
    !secure || platform_trusted
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl WritableFileSystem for WebDavFileSystem {
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let full = join_server_path(&to_server_path(parent_path), name);
        block_on_async(self.client.mkcol(&full))??;
        Ok(PathBuf::from(full))
    }

    fn requires_create_before_write(&self) -> bool {
        false
    }

    fn supports_native_transfer(&self) -> bool {
        // COPY / MOVE の双方をサーバーサイドで実装済み（モジュールドキュメント参照）。
        true
    }

    /// `create_file` は `If-None-Match: *` 付きの PUT なので既存を変えない（#2627）。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let full = join_server_path(&to_server_path(parent_path), base_name);
        block_on_async(self.client.put_empty(&full))??;
        Ok(PathBuf::from(full))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let src = to_server_path(target);
        let parent = match src.trim_end_matches('/').rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(pos) => src.trim_end_matches('/')[..pos].to_string(),
        };
        let dest = join_server_path(&parent, new_name);
        // 改名は既存を上書きしない（衝突は呼び出し側が解決する）。
        let outcome = block_on_async(self.client.mv(&src, &dest, false))??;
        expect_completed(outcome, &dest)
    }

    /// WebDAV にはごみ箱の概念が無く `DELETE` は常に恒久削除（#862）。
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// プロトコルにごみ箱が無く削除は恒久なので、仮想ごみ箱へ退避できる（#1434）。
    ///
    /// **例外は Nextcloud / ownCloud**（[`has_server_trashbin`]）。DAV の `DELETE` がサーバー側の
    /// ごみ箱（trashbin）へ入るので、退避すると全量のダウンロードが無駄になり、上限で削除が
    /// 止まる（以前はサーバー側から戻せる削除だった）。
    fn supports_virtual_trash(&self, path: &Path) -> bool {
        !has_server_trashbin(path)
    }

    // `remove_empty_dir`（#2029）は実装しない。RFC 4918 の `DELETE` はコレクションごと消すので
    // 「空でなければ失敗する」を満たせない。
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // WebDAV にごみ箱の標準は無い（恒久削除）→ 空 Vec を返し非可逆（Undo 対象外）とする。
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
            .1
            .map(|()| Vec::new())
    }

    /// 失敗しても消せた分の実績を返す（#1764）。1 件ずつ消していくので**途中で落ちても
    /// そこまでは消えている**——恒久削除なので、履歴から落とすと戻せないまま `Z` が
    /// 一つ前の無関係な操作を取り消す。
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        let mut deleted: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), AppError> {
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let server_path = to_server_path(path);
                // コレクションの DELETE は配下ごと削除される（RFC 4918 §9.6）。種別は問わないので
                // 事前の PROPFIND は要らない（#960）。
                block_on_async(self.client.delete(&server_path))??;
                deleted.push(path.clone());
                emit_progress(progress_callback, path, i, total);
            }
            Ok(())
        })();
        (
            DeleteOutcome::without_material(paths, deleted, false, &result),
            result,
        )
    }

    /// 通常の削除が元から恒久削除なので、[`Self::delete_items_partial`] と同じ（#1764）。
    ///
    /// 既定実装は非 partial 版へ委譲するため**部分実績を落とす**——`Shift+Delete` で途中まで
    /// 消えたことが履歴に載らず、直後の `Z` が一つ前の無関係な操作を取り消す。恒久削除を
    /// 宣言できているかの門は既定と同じくここで通す。
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if !self.supports_permanent_delete() {
            return (
                DeleteOutcome::none(),
                Err(crate::domain::file_system::unsupported_permanent_delete_err()),
            );
        }
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.copy_items_recording(
            srcs,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        )
    }

    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        // 既定実装と同じ組み立てに、実際に送った項目の控えを足す（#1387）。
        let mut sent = Vec::new();
        let (dests, result) = split_transfer_result(self.copy_items_recording(
            srcs,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
            &mut sent,
        ));
        (
            NativeCopyOutcome {
                server_copied: Some(sent),
                ..NativeCopyOutcome::from_dests(dests)
            },
            result,
        )
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let dest_dir = to_server_path(dest);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let src_path = to_server_path(src);
            // 宛先で名乗る名前（#1479）。理由は `copy_items` と同じ。
            let name =
                crate::domain::file_system::dest_name_at(dest_names, i, &base_name(&src_path));
            let moved = self.transfer_resolving_conflict(
                conflict,
                &src_path,
                &dest_dir,
                &name,
                |target, overwrite| block_on_async(self.client.mv(&src_path, target, overwrite))?,
            )?;
            if !moved {
                continue; // Skip
            }
            emit_progress(progress_callback, src, i, total);
        }
        Ok(Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        // 複製は provider の 1 呼び出し（COPY 1 本）で終わるので、途中で旗を見る場が無い（#2066）。
        _cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let src_path = to_server_path(src);
        let target = join_server_path(&to_server_path(dest_dir), new_name);
        // 複製先は新規名のため上書きしない。1 往復で終わるので部分生成物は無い。成功なら
        // 宛先、失敗なら何も作っていない（宛先は FS 境界形。サーバーパスの `target` ではない）。
        let res = (|| -> Result<(), AppError> {
            let outcome = block_on_async(self.client.copy(&src_path, &target, false))??;
            expect_completed(outcome, &target)
        })();
        let made = res
            .is_ok()
            .then(|| crate::domain::fs_boundary_path::join_child(dest_dir, new_name));
        (made, res)
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        // WebDAV の `getlastmodified` は保護プロパティ（RFC 4918 §15.7）で、PROPPATCH での
        // 更新はサーバー依存かつ多くが拒否する。**変更できない**ので
        // `timestamp_change_support()` は既定の `None` を返す（宣言と実装が一致している）。
        // 呼び出し口はその宣言で門番されるためここへは届かないが、届いたときに黙って
        // 成功を返さないよう `Unsupported` にする（#1828。接続型 provider の
        // `update_modified_time` 既定と同じ扱い）。
        Err(AppError::Unsupported)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        // WebDAV は Windows の属性ビットを持たない → 無視（既定）。
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let server_path = to_server_path(path);
        let url = self.client.url_for(&server_path, false);
        // `open_read` と同じ理由。アップロードは送り終えてからの 401 が特に高くつく。
        block_on_async(self.client.refresh_auth_for_transfer(&url))?;
        let request = self.client.authorized_request(Method::PUT, &url)?;
        Ok(Box::new(WebDavWriter::start(
            request,
            size_hint,
            progress_callback,
            cancellation_token,
            format!("PUT {server_path}"),
        )))
    }
}

/// `path` がサーバー側のごみ箱を持つ WebDAV 実装の配下か（#1434）。
///
/// Nextcloud / ownCloud の DAV はすべて `/remote.php/`（`/remote.php/dav/files/<user>` /
/// 旧 `/remote.php/webdav`）の下に置かれ、そこでの `DELETE` は trashbin へ入る。WebDAV には
/// サーバーのごみ箱の有無を尋ねる標準の手段が無いので、このパスの形で見分ける。外すと
/// Nextcloud の通常削除が仮想ごみ箱へ回り、外さない側（wsgidav / Apache mod_dav 等）は
/// 従来どおり恒久削除になる。
fn has_server_trashbin(path: &Path) -> bool {
    let s = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    s.contains("/remote.php/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nextcloud / ownCloud の配下だけを仮想ごみ箱の対象から外す（#1434）。
    #[test]
    fn nextcloud_paths_have_a_server_trashbin() {
        assert!(has_server_trashbin(Path::new(
            "/remote.php/dav/files/alice/a.txt"
        )));
        assert!(has_server_trashbin(Path::new(
            "/nc/remote.php/webdav/a.txt"
        )));
        assert!(has_server_trashbin(Path::new("/Remote.PHP/dav/files/a")));
        assert!(!has_server_trashbin(Path::new("/share/a.txt")));
        assert!(!has_server_trashbin(Path::new("/remote.php.bak/a.txt")));
    }

    #[test]
    fn test_to_server_path_normalizes_separators_and_root() {
        // Windows の `\` 区切りで渡ってきても `/` 区切りへ直す。
        assert_eq!(to_server_path(Path::new("/dav/docs")), "/dav/docs");
        assert_eq!(to_server_path(Path::new("\\dav\\docs")), "/dav/docs");
        // 先頭 `/` を保証する。
        assert_eq!(to_server_path(Path::new("dav/docs")), "/dav/docs");
        assert_eq!(to_server_path(Path::new("")), "/");
        assert_eq!(to_server_path(Path::new("/")), "/");
    }

    /// `item_location` を `webdav_filesystem::endpoint_profile` に通すと、クライアントを作った
    /// identity（host / port / user / secure）と一致する。http / https・匿名（user 空）を網羅。
    #[tokio::test]
    async fn item_location_matches_resolver_identity() {
        use crate::infrastructure::webdav_filesystem::endpoint_profile;
        use crate::infrastructure::webdav_filesystem::test_support;
        let server = mockito::Server::new_async().await;
        let (host, port) = {
            let hp = server.host_with_port();
            let (h, p) = hp.rsplit_once(':').unwrap();
            (h.to_string(), p.parse::<u16>().unwrap())
        };
        let cases = [
            (
                test_support::mock_client(&server),
                host.clone(),
                port,
                "alice",
                false,
            ),
            (
                test_support::anonymous_mock_client(&server),
                host,
                port,
                "",
                false,
            ),
            (
                test_support::secure_client("cloud.example.com", 443),
                "cloud.example.com".to_string(),
                443,
                "alice",
                true,
            ),
        ];
        for (client, host, port, user, secure) in cases {
            let fs = WebDavFileSystem::new(client, "label".into());
            let loc = fs.item_location(Path::new("/dav/a.txt")).unwrap();
            let VirtualPath::WebDav {
                host: h,
                port: p,
                user: u,
                path,
                secure: s,
            } = loc
            else {
                panic!("WebDAV は VirtualPath::WebDav");
            };
            assert_eq!(
                endpoint_profile(&h, p, &u, s),
                endpoint_profile(&host, port, user, secure)
            );
            assert_eq!(path, "/dav/a.txt");
        }
    }

    /// #2627: `create_file` は `If-None-Match: *` 付きの PUT なので、排他的作成を宣言する。
    #[tokio::test]
    async fn test_declares_exclusive_create() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );
        assert!(fs.supports_exclusive_create());
    }

    /// #970: WebDAV のリソースパスは大小を区別する。一括リネームの衝突検出はこの宣言を見て
    /// 「大小のみ変わる新名」を既存リソースと突き合わせる。
    #[tokio::test]
    async fn test_name_equivalence_is_exact() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );
        assert_eq!(fs.name_equivalence(), NameEquivalence::Exact);
    }

    /// #1030: シェル能力を持たない代わりに Web URL 能力を公開する。ここが `None` だと
    /// 実行が「開く先が無い」トーストで終わる。
    #[tokio::test]
    async fn test_exposes_web_openable_capability() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );
        assert!(fs.as_shell_actionable().is_none(), "OS シェルでは開けない");
        assert!(fs.as_web_openable().is_some());
    }

    /// ブラウザー用 URL は接続の形に関わらず出す（401 ならブラウザーが認証を尋ねて開ける）。
    /// 資格情報は URL に載せない（`https://user@host/` はブラウザー側で警告・除去の対象）。
    #[tokio::test]
    async fn test_browser_url_is_a_direct_link_without_credentials() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );

        let browser = fs.browser_url(Path::new("/dav/Book 1.xlsx")).unwrap();
        assert_eq!(
            browser,
            format!("http://{}/dav/Book%201.xlsx", server.host_with_port())
        );
        // `alice:secret` のクライアントだが、URL には資格情報を載せない。
        assert!(
            !browser.contains("alice"),
            "資格情報が漏れている: {browser}"
        );
    }

    /// 匿名サーバーでは Office 直リンクを出す。実機で平文 HTTP + 匿名の WebDAV を
    /// Excel が `LOCK` → `GET` → `PROPFIND` → `UNLOCK` で開けることを確認済み（#1030）。
    ///
    /// 併せて、その URL が Office URI へ包める形であることも押さえる（包めなければ
    /// 実行はブラウザー経路へ落ち、#1030 の目的である「デスクトップ Office で開く」が消える）。
    #[tokio::test]
    async fn test_document_url_is_offered_for_anonymous_server() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::anonymous_mock_client(&server),
            server.host_with_port(),
        );

        let expected = format!("http://{}/dav/Book%201.xlsx", server.host_with_port());
        let document = fs.document_url(Path::new("/dav/Book 1.xlsx")).unwrap();
        assert_eq!(document, expected);
        assert_eq!(
            crate::domain::office_uri::office_open_uri("Book 1.xlsx", &document),
            Some(format!("ms-excel:ofe|u|{expected}"))
        );
    }

    /// 平文 HTTP かつ資格情報ありのときは Office 直リンクを伏せ、ブラウザー経路へ倒す（#1030）。
    ///
    /// Windows の WebDAV クライアントは既定（`BasicAuthLevel = 1`）で平文 HTTP に Basic を
    /// 送らず、Digest も尋ねずに諦める。`ShellExecuteW` は成功してしまうので失敗を検出できず、
    /// 空の Excel が出て終わる（実機で確認）。ブラウザーなら 401 で認証を尋ねて開ける。
    #[tokio::test]
    async fn test_document_url_is_suppressed_for_authenticated_plain_http() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );

        let path = Path::new("/dav/Book 1.xlsx");
        assert!(
            fs.document_url(path).is_err(),
            "平文 HTTP + 認証では Office 経路を出さない"
        );
        assert!(
            fs.browser_url(path).is_ok(),
            "ブラウザー経路は残す（無反応にしない）"
        );
    }

    /// TOFU でだけ受理した証明書（自己署名の NAS が典型）の `davs://` は Office 経路に
    /// 載せない（#1030 / #1035）。
    ///
    /// Office は TLS ハンドシェイクで切るが、`ShellExecuteW` は成功を返すため空の Office が
    /// 起動して終わる（実機で確認）。`browser_url` は残るので無反応にはならない。
    #[test]
    fn test_document_url_is_suppressed_over_https_without_platform_trust() {
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::secure_client_with_platform_trust(
                "nas.local",
                8443,
                None,
                false,
            ),
            "nas.local:8443".to_string(),
        );
        let path = Path::new("/dav/Book 1.xlsx");
        assert!(fs.document_url(path).is_err());
        assert_eq!(
            fs.browser_url(path).unwrap(),
            "https://nas.local:8443/dav/Book%201.xlsx"
        );
    }

    /// ハンドシェイク前（＝判定材料が無い）は伏せる（#1035）。TLS を張っていない以上、
    /// Office が開けるかは分からないため安全側へ倒す。
    #[test]
    fn test_document_url_is_suppressed_over_https_before_handshake() {
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::secure_client(
                "nas.local",
                8443,
            ),
            "nas.local:8443".to_string(),
        );
        assert!(fs.document_url(Path::new("/dav/Book 1.xlsx")).is_err());
    }

    /// Windows 証明書ストアで検証できた HTTPS + 匿名では Office 直リンクを出す（#1035）。
    ///
    /// 実機では平文匿名と同じ列（`OPTIONS` → `HEAD` → `LOCK` → `GET` → `PROPFIND` → `UNLOCK`）が
    /// サーバーへ届き、Excel が保護ビューで開いた。
    #[test]
    fn test_document_url_is_offered_over_https_with_platform_trusted_cert() {
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::secure_client_with_platform_trust(
                "cloud.example.com",
                443,
                None,
                true,
            ),
            "cloud.example.com:443".to_string(),
        );

        let expected = "https://cloud.example.com/dav/Book%201.xlsx";
        let document = fs.document_url(Path::new("/dav/Book 1.xlsx")).unwrap();
        assert_eq!(document, expected, "既定ポートは省く");
        assert_eq!(
            crate::domain::office_uri::office_open_uri("Book 1.xlsx", &document),
            Some(format!("ms-excel:ofe|u|{expected}")),
            "Office URI へ包める形でないとデスクトップ Office では開かない"
        );
    }

    /// 証明書が検証できても**資格情報が要る**サーバーは伏せる（#1035 の実機結果）。
    ///
    /// TLS は越えるが Office は `Authorization` を一度も送らずに諦め、空の Excel が残る。
    /// Windows 側に資格情報がキャッシュされていても変わらなかった。
    #[test]
    fn test_document_url_is_suppressed_over_https_when_credentials_are_required() {
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::secure_client_with_platform_trust(
                "cloud.example.com",
                443,
                Some("secret"),
                true,
            ),
            "cloud.example.com:443".to_string(),
        );
        let path = Path::new("/dav/Book 1.xlsx");
        assert!(fs.document_url(path).is_err());
        assert!(fs.browser_url(path).is_ok(), "ブラウザー経路は残す");
    }

    /// 判定表（#1030 / #1035）をそのまま固定する。実機で確かめた組み合わせなので、
    /// ここが変わるときは実機の再確認が要る。
    #[test]
    fn test_office_can_open_matches_the_verified_matrix() {
        // 資格情報が要るサーバーはスキーム・証明書に関わらず開けない。
        assert!(!office_can_open(false, true, false));
        assert!(!office_can_open(true, true, true));
        assert!(!office_can_open(true, true, false));
        // 匿名なら、平文はそのまま・HTTPS は Windows で検証できる証明書のときだけ。
        assert!(office_can_open(false, false, false));
        assert!(office_can_open(true, false, true));
        assert!(!office_can_open(true, false, false));
    }

    #[test]
    fn test_join_server_path_avoids_double_slash() {
        assert_eq!(join_server_path("/dav", "a.txt"), "/dav/a.txt");
        assert_eq!(join_server_path("/dav/", "a.txt"), "/dav/a.txt");
        assert_eq!(join_server_path("/", "a.txt"), "/a.txt");
    }

    #[test]
    fn test_base_name() {
        assert_eq!(base_name("/dav/docs/a.txt"), "a.txt");
        // コレクションの末尾 `/` は無視する。
        assert_eq!(base_name("/dav/docs/"), "docs");
        assert_eq!(base_name("/"), "");
    }

    #[test]
    fn test_to_file_item_directory_has_zero_size() {
        let entry = DavEntry {
            href: "/dav/docs/".to_string(),
            display_name: Some("docs".to_string()),
            is_collection: true,
            // サーバーがコレクションに長さを返しても表示は 0 にする。
            content_length: 4096,
            last_modified: None,
            created: None,
        };
        let item = to_file_item(&entry, "/dav/docs");
        assert_eq!(item.name, "docs");
        assert_eq!(item.path, PathBuf::from("/dav/docs"));
        assert!(item.is_dir());
        assert_eq!(item.size, 0);
    }

    #[test]
    fn test_to_file_item_file_keeps_size_and_mtime() {
        let mtime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_751_364_000);
        let entry = DavEntry {
            href: "/dav/report.pdf".to_string(),
            display_name: None,
            is_collection: false,
            content_length: 52428,
            last_modified: Some(mtime),
            created: None,
        };
        let item = to_file_item(&entry, "/dav/report.pdf");
        assert_eq!(item.name, "report.pdf");
        assert!(!item.is_dir());
        assert_eq!(item.size, 52428);
        assert_eq!(item.last_modified, Some(mtime));
    }

    #[test]
    fn test_to_file_item_carries_created_separately_from_mtime() {
        // 作成日時（#1748）。**更新日時とは別の時刻**にしてある——同値だと
        // `created := last_modified` の取り違えが値の一致で緑になる。
        let ctime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_748_779_200);
        let mtime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_751_445_000);
        let entry = DavEntry {
            href: "/dav/report.pdf".to_string(),
            display_name: None,
            is_collection: false,
            content_length: 52428,
            last_modified: Some(mtime),
            created: Some(ctime),
        };
        let item = to_file_item(&entry, "/dav/report.pdf");
        assert_eq!(item.created, Some(ctime));
        assert_eq!(item.last_modified, Some(mtime));
        assert_ne!(
            item.created, item.last_modified,
            "作成日時と更新日時は別々に載せるべき"
        );
    }

    /// `creationdate` を返さないサーバーでは作成日時が `None`（列は `----`）。
    #[test]
    fn test_to_file_item_without_creation_date_has_no_created() {
        let entry = DavEntry {
            href: "/dav/a.txt".to_string(),
            display_name: None,
            is_collection: false,
            content_length: 1,
            last_modified: Some(SystemTime::UNIX_EPOCH),
            created: None,
        };
        assert_eq!(to_file_item(&entry, "/dav/a.txt").created, None);
    }

    #[test]
    fn test_to_file_item_name_comes_from_path_not_displayname() {
        // displayname がパス要素と食い違う場合はパス側を採用する（パスの一貫性を優先）。
        let entry = DavEntry {
            href: "/dav/a.txt".to_string(),
            display_name: Some("まったく別の名前".to_string()),
            is_collection: false,
            content_length: 1,
            last_modified: None,
            created: None,
        };
        assert_eq!(to_file_item(&entry, "/dav/a.txt").name, "a.txt");
    }

    #[test]
    fn test_to_file_item_server_root_name() {
        let entry = DavEntry {
            href: "/".to_string(),
            display_name: None,
            is_collection: true,
            content_length: 0,
            last_modified: None,
            created: None,
        };
        assert_eq!(to_file_item(&entry, "/").name, "/");
    }

    #[test]
    fn test_emit_progress_reports_counts_and_name() {
        let seen = std::sync::Mutex::new(Vec::new());
        let cb = |p: ProgressInfo| {
            seen.lock()
                .unwrap()
                .push((p.processed_items, p.total_items, p.current_item_name))
        };
        emit_progress(Some(&cb), Path::new("/dav/a.txt"), 0, 3);
        assert_eq!(*seen.lock().unwrap(), vec![(1, 3, "a.txt".to_string())]);
    }

    /// 指定した選択を返すだけの `JobUiDelegate`（衝突解決の分岐を固定するため）。
    struct StubUi(crate::domain::job_ui::OverwriteChoice);

    impl crate::domain::job_ui::JobUiDelegate for StubUi {
        fn ask_overwrite(
            &self,
            _conflict: &crate::domain::job_ui::ConflictInfo,
            _multiple: bool,
        ) -> crate::domain::job_ui::OverwriteChoice {
            self.0
        }
    }

    fn conflict_named(name: &str) -> crate::domain::job_ui::ConflictInfo {
        crate::domain::job_ui::ConflictInfo::named(name)
    }

    #[test]
    fn test_decide_conflict_no_conflict_does_not_ask() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // 宛先が無ければ UI に尋ねず Overwrite: F で送る。
        let ui = StubUi(OverwriteChoice::Cancel);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_conflict(&mut conflict, false, &conflict_named("a.txt")).unwrap(),
            ConflictAction::Proceed
        );
        assert!(
            !conflict.overwrote(),
            "尋ねていないので上書き記録も立たない"
        );
    }

    #[test]
    fn test_decide_conflict_honors_overwrite_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        let ui = StubUi(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_conflict(&mut conflict, true, &conflict_named("a.txt")).unwrap(),
            ConflictAction::Overwrite
        );
        assert!(conflict.overwrote(), "上書きしたことが記録される");
    }

    #[test]
    fn test_decide_conflict_honors_skip_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // Skip は「この項目を飛ばす」。上書きしてはならない。
        let ui = StubUi(OverwriteChoice::Skip);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_conflict(&mut conflict, true, &conflict_named("a.txt")).unwrap(),
            ConflictAction::Skip
        );
        assert!(!conflict.overwrote());
    }

    #[test]
    fn test_decide_conflict_honors_keep_both_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // 「両方残す」は別名で送り直す指示になり、上書き扱いにはならない（#801）。
        let ui = StubUi(OverwriteChoice::KeepBoth);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_conflict(&mut conflict, true, &conflict_named("a.txt")).unwrap(),
            ConflictAction::KeepBoth
        );
        assert!(!conflict.overwrote(), "既存を残すので上書き記録は立たない");
    }

    #[test]
    fn test_decide_conflict_honors_cancel_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        let ui = StubUi(OverwriteChoice::Cancel);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert!(matches!(
            decide_conflict(&mut conflict, true, &conflict_named("a.txt")),
            Err(AppError::OperationCancelled)
        ));
    }

    #[test]
    fn test_decide_conflict_never_silently_overwrites() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // 回帰防止: 既存の宛先に対して、UI が Skip/Cancel/KeepBoth を返したのに Overwrite を
        // 返してはならない（#870 レビュー指摘。以前は overwrite=true 固定だった）。
        for choice in [
            OverwriteChoice::Skip,
            OverwriteChoice::Cancel,
            OverwriteChoice::KeepBoth,
        ] {
            let ui = StubUi(choice);
            let mut conflict = ConflictResolver::new(&ui, false);
            let decided = decide_conflict(&mut conflict, true, &conflict_named("a.txt"));
            assert_ne!(
                decided.ok(),
                Some(ConflictAction::Overwrite),
                "{choice:?} で上書きしてはならない"
            );
        }
    }

    #[test]
    fn test_decide_conflict_applies_all_choice_across_items() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // 「以降に適用」はスキップと同じく「両方残す」でも維持される（#801）。
        for (choice, expected) in [
            (OverwriteChoice::SkipAll, ConflictAction::Skip),
            (OverwriteChoice::KeepBothAll, ConflictAction::KeepBoth),
        ] {
            let ui = StubUi(choice);
            let mut conflict = ConflictResolver::new(&ui, true);
            assert_eq!(
                decide_conflict(&mut conflict, true, &conflict_named("a.txt")).unwrap(),
                expected
            );
            assert_eq!(
                decide_conflict(&mut conflict, true, &conflict_named("b.txt")).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn test_is_cancelled_reads_token() {
        assert!(!is_cancelled(None));
        assert!(!is_cancelled(Some(&AtomicBool::new(false))));
        assert!(is_cancelled(Some(&AtomicBool::new(true))));
    }

    #[test]
    fn test_expect_completed_turns_existing_destination_into_error() {
        assert!(expect_completed(CopyMoveOutcome::Completed, "/dav/b.txt").is_ok());
        // 衝突を尋ねる相手がいない経路（改名・複製）では、何もしていないのに成功と
        // report してはならない。
        assert!(matches!(
            expect_completed(CopyMoveOutcome::DestinationExists, "/dav/b.txt"),
            Err(AppError::AlreadyExists(p)) if p == "/dav/b.txt"
        ));
    }

    // ─── 追加 PROPFIND の削減（#960） ─────────────────────────────────────
    //
    // 「PROPFIND を送っていない」は実サーバー相手だとアクセスログを読まないと分からないため、
    // mockito に PROPFIND のモックを `expect(0)` で置いて回帰を捕まえる。
    //
    // 同期の FS メソッドは内部で `block_on_async` を使うので、current-thread ランタイム上で
    // 直接呼ぶとドライバを塞ぐ。本番と同じくランタイムスレッドの外（`spawn_blocking`）から
    // 呼ぶ（`box_filesystem` のテストと同型）。

    fn mock_fs(server: &mockito::Server) -> WebDavFileSystem {
        WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(server),
            server.host_with_port(),
        )
    }

    /// 送られたら失敗する PROPFIND モック（種別判定・宛先確認の復活を検出する）。
    async fn forbid_propfind(server: &mut mockito::Server) -> mockito::Mock {
        server
            .mock("PROPFIND", mockito::Matcher::Any)
            .with_status(207)
            .expect(0)
            .create_async()
            .await
    }

    /// `try_exists` は PROPFIND の 404 を「確かに無い」に写す（#2139）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_try_exists_reports_404_as_false() {
        let mut server = mockito::Server::new_async().await;
        let propfind = server
            .mock("PROPFIND", "/dav/gone")
            .with_status(404)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        let result = tokio::task::spawn_blocking(move || fs.try_exists(Path::new("/dav/gone")))
            .await
            .expect("blocking task should not panic");

        assert!(!result.unwrap());
        propfind.assert_async().await;
    }

    /// 404 以外（通信断・認証切れ相当）は `Err` のまま上げ、`exists` はそれを `false` に
    /// 畳む（#2139）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_try_exists_propagates_a_500_and_exists_folds_it() {
        let mut server = mockito::Server::new_async().await;
        let propfind = server
            .mock("PROPFIND", "/dav/x")
            .with_status(500)
            .expect(2)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        let (try_result, exists_result) = tokio::task::spawn_blocking(move || {
            let try_result = fs.try_exists(Path::new("/dav/x"));
            let exists_result = fs.exists(Path::new("/dav/x"));
            (try_result, exists_result)
        })
        .await
        .expect("blocking task should not panic");

        assert!(try_result.is_err(), "{try_result:?}");
        assert!(!exists_result);
        propfind.assert_async().await;
    }

    /// 削除は項目ごとに DELETE 1 本だけを送ること（種別を調べる PROPFIND を挟まない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_delete_items_sends_one_request_per_item() {
        let mut server = mockito::Server::new_async().await;
        let no_propfind = forbid_propfind(&mut server).await;
        let first = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;
        let second = server
            .mock("DELETE", "/dav/docs")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let paths = [PathBuf::from("/dav/a.txt"), PathBuf::from("/dav/docs")];
            fs.delete_items(&paths, None, None, None, None)
                .expect("削除が成功する");
        })
        .await
        .expect("blocking task should not panic");

        no_propfind.assert_async().await;
        first.assert_async().await;
        second.assert_async().await;
    }

    /// 衝突が無いコピーは COPY 1 本で済むこと（宛先確認の PROPFIND を挟まない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_copy_items_does_not_probe_destination() {
        let mut server = mockito::Server::new_async().await;
        let no_propfind = forbid_propfind(&mut server).await;
        let copied = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Cancel);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            fs.copy_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                None,
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("コピーが成功する");
        })
        .await
        .expect("blocking task should not panic");

        no_propfind.assert_async().await;
        copied.assert_async().await;
    }

    /// 集中複写 / 集中移動（#1479）の宛先名が `Destination` に載ること。
    ///
    /// WebDAV は「まず `Overwrite: F` で投げ、412 が返ったら尋ねる」形なので、**衝突検出も
    /// この 1 本の綴りで決まる**。出所の名前で組むと、置く名前とは別の場所の有無をサーバーに
    /// 判定させることになり、宛先に既にある同名を見落とす。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_copy_and_move_use_the_given_dest_name() {
        let mut server = mockito::Server::new_async().await;
        let base = server.url();
        let copied = server
            .mock("COPY", "/dav/a.txt")
            .match_header(
                "Destination",
                format!("{base}/dav/docs/2024_a.txt").as_str(),
            )
            .with_status(201)
            .expect(1)
            .create_async()
            .await;
        let moved = server
            .mock("MOVE", "/dav/a.txt")
            .match_header(
                "Destination",
                format!("{base}/dav/docs/2024_a.txt").as_str(),
            )
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Cancel);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            let dest_names = [Some("2024_a.txt".to_string())];
            fs.copy_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                Some(&dest_names),
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("コピーが成功する");
            // 移動も同じ。**コピーだけ直して移動を忘れる**のが対の動詞で最もありがちな落とし方。
            fs.move_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                Some(&dest_names),
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("移動が成功する");
        })
        .await
        .expect("blocking task should not panic");

        copied.assert_async().await;
        moved.assert_async().await;
    }

    /// コピー後の検証（#1387）の「未検証」の材料は、**実際に送った項目だけ**。衝突で
    /// スキップした項目まで入れると、運んでいないものが問題の行になる。
    ///
    /// 全件を入れる変異で落ちる（`a.txt` がスキップされても `server_copied` に載る）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn copied_items_exclude_skipped_conflicts() {
        let mut server = mockito::Server::new_async().await;
        // a.txt は宛先に居る＝412 でスキップ。b.txt は居ない＝送る。
        let _refused = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .create_async()
            .await;
        let _propfind = server
            .mock("PROPFIND", mockito::Matcher::Any)
            .with_status(404)
            .create_async()
            .await;
        let copied = server
            .mock("COPY", "/dav/b.txt")
            .match_header("Overwrite", "F")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        let (outcome, res) = tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Skip);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            fs.copy_items_partial(
                &[PathBuf::from("/dav/a.txt"), PathBuf::from("/dav/b.txt")],
                None,
                None,
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
                true,
            )
        })
        .await
        .expect("blocking task should not panic");

        assert!(res.is_ok(), "{res:?}");
        copied.assert_async().await;
        assert_eq!(
            outcome.server_copied,
            Some(vec![PathBuf::from("/dav/b.txt")])
        );
    }

    /// 宛先が既存（412）なら UI に尋ね、`Overwrite` を選べば上書きで再送すること。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_copy_items_retries_with_overwrite_after_412() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;
        let overwritten = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "T")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        let overwrote = tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Overwrite);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            fs.copy_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                None,
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("上書きコピーが成功する");
            conflict.overwrote()
        })
        .await
        .expect("blocking task should not panic");

        assert!(overwrote, "上書きしたことがジョブ層へ伝わる");
        refused.assert_async().await;
        overwritten.assert_async().await;
    }

    /// `Skip` を選んだら上書き再送をしないこと（412 を握り潰して上書きしないための回帰）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_copy_items_skip_does_not_overwrite() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;
        let must_not_hit = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "T")
            .with_status(204)
            .expect(0)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Skip);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            fs.copy_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                None,
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("スキップはジョブ全体の失敗ではない");
        })
        .await
        .expect("blocking task should not panic");

        refused.assert_async().await;
        must_not_hit.assert_async().await;
    }

    /// `Cancel` を選んだらジョブごと中止すること（移動経路でも 412 が解決点になる）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_move_items_cancel_on_conflict() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("MOVE", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Cancel);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            let err = fs
                .move_items(
                    &[PathBuf::from("/dav/a.txt")],
                    None,
                    None,
                    Path::new("/dav/docs"),
                    None,
                    &mut conflict,
                    None,
                    None,
                )
                .expect_err("Cancel はジョブの中止");
            assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
        })
        .await
        .expect("blocking task should not panic");

        refused.assert_async().await;
    }

    /// 改名は衝突解決を持たないので、宛先が既存（412）ならエラーにすること。
    /// （412 を「宛先が既存」という通常の結果として受けるようになった分、ここで戻し損ねると
    /// 何もしていないのに改名成功として表示されてしまう。）
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_rename_reports_already_exists_on_412() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("MOVE", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let err = fs
                .rename(Path::new("/dav/a.txt"), "b.txt", None)
                .expect_err("既存名への改名は失敗する");
            assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
        })
        .await
        .expect("blocking task should not panic");

        refused.assert_async().await;
    }

    /// 複製も同じく、宛先が既存ならエラーにすること。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_duplicate_item_reports_already_exists_on_412() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let err = fs
                .duplicate_item(
                    Path::new("/dav/a.txt"),
                    Path::new("/dav"),
                    "a - コピー.txt",
                    None,
                    None,
                )
                .1
                .expect_err("既存名への複製は失敗する");
            assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
        })
        .await
        .expect("blocking task should not panic");

        refused.assert_async().await;
    }
}
