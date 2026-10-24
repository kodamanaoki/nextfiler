//! 簡易REST三種（Dropbox / Box / Google Drive）共通の汎用ファイルシステム基盤。
//!
//! これらのクラウドは delete/copy/move が「1件1リクエストの件数ベース逐次ループ」で、
//! 全ページ収集ループや `ProgressInfo` 構築まで一致する（親 #689 の調査で確定）。
//! その共通ボディを [`RestCloudFileSystem`] に集約し、provider 固有点だけを
//! [`CloudProvider`] トレイトへ切り出す。
//!
//! - 静的ディスパッチ（ジェネリック `P: CloudProvider`）。`Arc<dyn FileSystem>` へは
//!   最終的に型消去されるため、配線（`scheme_provider` の `make_fs`）は不変。
//! - 件数ベースの cancel/progress ループ・全ページ収集・基底フィールド
//!   （`auth_service` / `client` / `base_url`）と `get_token()` を汎用側が担う。
//! - 同一アカウント内 copy/move の**衝突解決も汎用側の責務**（#1153）。
//!   [`WritableFileSystem::supports_native_transfer`] が既定 `true` のため、ジョブ層
//!   （`job_manager::jobs`）はこの経路で自ら解決せず `ConflictResolver` を
//!   [`copy_items`](WritableFileSystem::copy_items) /
//!   [`move_items`](WritableFileSystem::move_items) へ渡すだけになる。ここで宛先の同名を
//!   検出して `Overwrite` / `Skip` / `KeepBoth` / `Cancel` を尊重しないと、既存を無確認で
//!   壊す（`GraphFileSystem` / `WebDavFileSystem` と同じ責務分担）。
//! - reader/writer は各 provider が[`open_read`](CloudProvider::open_read) /
//!   [`open_write`](CloudProvider::open_write) で持ち込む（薄い橋渡しで共通プリミティブ
//!   [`spawn_streaming_download`](crate::infrastructure::cloud_primitives::spawn_streaming_download)
//!   を再利用）。

use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, EmptyDirRemoval, ExportPlan, ExportableFileSystem, FileItem,
    FileSystem, FileType, ItemSubkind, ListingSink, NameEquivalence, NativeCopyOutcome,
    ProgressInfo, SearchableFileSystem, TimestampSupport, TransferDest, TrashRestoreOutcome,
    TrashedItem, WritableFileSystem, exists_from_lookup,
};
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::async_utils::block_on_async;
use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

/// provider の各 API メソッドへ 1 操作分だけ引き回す HTTP コンテキスト。
///
/// トークンは 1 操作につき 1 回だけ取得してホットループ（delete/copy/move の各件）へ
/// 使い回す。`base_url` は API のベース URL（Dropbox の content 側など追加 URL は
/// provider 自身が保持する）。
pub struct CloudHttp<'a> {
    pub client: &'a reqwest::Client,
    pub base_url: &'a str,
    pub token: &'a str,
}

/// 簡易REST三種で共通化できる provider 固有点の最小インターフェース。
///
/// 全ページ収集ループ・件数ベースの cancel/progress ループ・trait ブリッジは
/// [`RestCloudFileSystem`] が実装するため、provider は「1 ページ / 1 件」の単位操作と、
/// わずかなポリシー（表示名・複製先導出・一覧整形など）だけを実装すればよい。
pub trait CloudProvider: Send + Sync + Sized + 'static {
    /// 既定の provider インスタンスを生成する（provider 固有の設定を内包する）。
    fn create() -> Self;

    /// API のベース URL（[`RestCloudFileSystem`] の基底フィールドになる）。
    fn base_url(&self) -> String;

    // ─── データ面（1 ページ / 1 件の単位操作）─────────────────────────────

    /// 親フォルダーの子アイテムを 1 ページ取得する。
    ///
    /// `cursor` が `None` なら最初のページ、`Some` なら継続取得。返り値の第 2 要素が
    /// `Some(cursor)` の間、汎用側が続きを取りに来る（`None` で打ち切り）。
    /// cursor+has_more / offset+total_count / pageToken の差異を provider 内に吸収する。
    fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> impl Future<Output = Result<(Vec<FileItem>, Option<String>), AppError>> + Send + 'a;

    /// サーバーサイド検索（#1301）で `base` 起点の `query` を引き受けられるか。既定 `false`
    /// （＝検索 API を実装していない provider は再帰走査のまま）。
    ///
    /// **`base` も見る**のは、配下限定検索の可否が起点に依存する provider があるため。
    /// Google Drive の `q` は `'{id}' in parents`（直下のみ）しか書けず、サブツリーを限定
    /// できない——ドライブルート起点のときだけ「限定不要」として成立する。
    ///
    /// 表現できない条件では偽を返すこと（黙って落とさない）。詳細は
    /// [`SearchableFileSystem::supports_search`] を参照。
    ///
    /// [`SearchableFileSystem::supports_search`]:
    ///     crate::domain::file_system::SearchableFileSystem::supports_search
    fn supports_search(&self, _base: &Path, _query: &SearchQuery) -> bool {
        false
    }

    /// 検索結果を 1 ページ取得する（#1301）。カーソルの意味は
    /// [`list_page`](Self::list_page) と同じ。
    ///
    /// [`supports_search`](Self::supports_search) が真を返した組み合わせでのみ呼ばれる。
    /// 既定は「実装していない」を表すエラーで、`supports_search` を偽のままにしておけば
    /// 呼ばれることはない。
    fn search_page<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _base: &'a Path,
        _query: &'a SearchQuery,
        _cursor: Option<String>,
    ) -> impl Future<Output = Result<(Vec<FileItem>, Option<String>), AppError>> + Send + 'a {
        async { Err(AppError::Unsupported) }
    }

    /// 単一アイテムのメタデータを取得する。
    fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> impl Future<Output = Result<FileItem, AppError>> + Send + 'a;

    /// `parent_path` の直下に `name` のフォルダーを作成し、**実パス / 実 id** を返す
    /// （クロス FS コピーの親に使う）。
    ///
    /// **名前は連結せずに渡る**（#1855）。フラット id 系（Google Drive / Box）は
    /// `parent_path` を親 id として読み、`name` をそのまま body へ載せること——連結した綴りを
    /// `Path::file_name()` / `Path::parent()` で割り戻すと、**Drive が許す `/` `\` を含む名前**
    /// で親 id が壊れる。パスベース（Dropbox）は [`create_file`](Self::create_file) と同じく
    /// 親の API パスへ `/` で連結してよい。
    fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        name: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a;

    /// 空ファイルを作成し、その実パス / 実 id を返す。
    fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a;

    /// アイテムをリネームする。
    ///
    /// `modified` は**改名の前にその項目が持っていた更新日時**（#1845）。名前を載せた要求を
    /// 更新として扱い、更新日時を現在時刻へ進める FS がある（実測 2026-08-23: Google Drive の
    /// `PATCH /files/{id}` に `name` だけを載せると `modifiedTime` が現在時刻になる。同じ body に
    /// `modifiedTime` を足せば保たれ、往復も増えない）。ローカル・SFTP・FTP・WebDAV の改名は
    /// 更新日時を動かさないので、**同じ操作の結果が FS によって割れないようにここで揃える**。
    /// [`timestamp_change_support`](Self::timestamp_change_support) が `None` 以外の provider は
    /// この値を反映すること（`copy_one` / `move_one` と同じ契約）。
    ///
    /// `None` が渡るのは、宣言が `None` の provider（呼び出し側が出所の往復を省く）と、
    /// 現在値が読めなかった場合。**現在時刻などで埋めないこと。**
    ///
    /// **フォルダーにも渡る**（`copy_one` / `move_one` と違う点）。改名は既存の実体を指すので
    /// 宛先の実 id を持てない問題が無く、実測でもフォルダーの `PATCH {name}` は同じく日時を
    /// 進め、`modifiedTime` を足せば保たれた。
    fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// [`delete_one`](Self::delete_one) がサーバー側のごみ箱を経由せず完全に削除するか（#862）。
    ///
    /// 既定は `false`（＝ごみ箱送りかもしれない）。`true` にできるのは Google Drive の
    /// `DELETE /files/{id}`（trash をバイパスする）のみで、Box の `DELETE /files|folders/{id}`
    /// と Dropbox の `files/delete_v2` はいずれも trash 行きのため既定のままにすること。
    /// この宣言は [`WritableFileSystem::supports_permanent_delete`] としてそのまま UI へ伝わる。
    ///
    /// [`WritableFileSystem::supports_permanent_delete`]:
    ///     crate::domain::file_system::WritableFileSystem::supports_permanent_delete
    fn deletes_permanently(&self) -> bool {
        false
    }

    /// 通常削除が [`trash_one`](Self::trash_one) でサーバー側ごみ箱へ送られ、
    /// [`untrash_one`](Self::untrash_one) で元へ戻せるか（#2712）。既定は `false`。
    ///
    /// 真なら `trash_one` / `untrash_one` を実装すること。通常削除は `trash_one`、完全削除は
    /// [`delete_one`](Self::delete_one) を使う。
    fn trashes_restorably(&self) -> bool {
        false
    }

    /// 単一アイテムをサーバー側ごみ箱へ送る（#2712）。[`trashes_restorably`](Self::trashes_restorably)
    /// が真の provider だけが実装する。
    ///
    /// 戻り値の `Some(key)` は「ごみ箱へ送った。この鍵で [`untrash_one`](Self::untrash_one) へ戻せる」、
    /// `None` は「ごみ箱へ送ったが戻す鍵が無い」（例: 控えの取れない Dropbox のフォルダー。#2751）。Google Drive は
    /// ID が変わらないので入力のパスをそのまま鍵として返す。
    fn trash_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
    ) -> impl Future<Output = Result<Option<PathBuf>, AppError>> + Send + 'a {
        std::future::ready(Err(
            crate::domain::file_system::unsupported_trash_restore_err(),
        ))
    }

    /// 単一アイテムをサーバー側ごみ箱から元へ戻す（#2712）。
    ///
    /// `src` は削除前の元パス（復元前に元の場所の衝突を確かめる用）、`trash` は
    /// [`trash_one`](Self::trash_one) が返した鍵。
    ///
    /// `cancel` は 1 項目の中で複数の往復をする provider（Dropbox のフォルダー。#2751）が往復の合間に見る取消。
    fn untrash_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _src: &'a Path,
        _trash: &'a Path,
        _cancel: Option<&'a AtomicBool>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        std::future::ready(Err(
            crate::domain::file_system::unsupported_trash_restore_err(),
        ))
    }

    /// 単一アイテムを削除する。
    fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// 空のディレクトリを 1 つ消す（#2029）。契約は `WritableFileSystem::remove_empty_dir` と同じ
    /// ——**空でなければ必ず `Err`**。既定は「持たない」。再帰削除しか無い API の provider は
    /// override しない（[`delete_one`](Self::delete_one) を呼び直す実装を書いてはならない）。
    fn remove_empty_dir<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
    ) -> impl Future<Output = Result<EmptyDirRemoval, AppError>> + Send + 'a {
        std::future::ready(Ok(EmptyDirRemoval::Unsupported))
    }

    /// 単一アイテムを `dest_parent` 配下へコピーする（`new_name` があれば改名）。
    ///
    /// `modified` は**出所の更新日時**（#1835）。サーバーサイドのコピーは新しいオブジェクトを
    /// 作るため、指定しなければ更新日時はコピー時刻になる。
    /// [`timestamp_change_support`](Self::timestamp_change_support) が `None` 以外の provider は
    /// **この値をコピー先の更新日時として反映すること**——[`update_modified_time`] で
    /// 「変えられる」と宣言しておきながらコピーでだけ黙って転送時刻になるのは、能力の宣言と
    /// 実際の振る舞いが割れている状態である（#1828 と同じ形）。
    ///
    /// `None` が渡るのは、宣言が `None` の provider（呼び出し側が出所の往復を省く）と、出所が
    /// 更新日時を持たない / 取得に失敗した場合。**現在時刻などで埋めないこと。**
    ///
    /// **フォルダーが渡るかは [`copies_folders`](Self::copies_folders) の宣言で決まる。**
    /// 偽を宣言した provider には常にファイルだけが渡り、`modified` も常にファイルの日時になる。
    ///
    /// [`update_modified_time`]: Self::update_modified_time
    fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// [`copy_one`](Self::copy_one) がフォルダーを受け付けるか（既定 `true`）。
    ///
    /// 偽を返すと、共通層がフォルダーのコピーを**器の作成（[`create_dir`](Self::create_dir)）＋
    /// 配下 1 件ずつのコピー**へ置き換える（#1844。バイトはサーバー側に留まる）。実測
    /// 2026-08-23: Google Drive の `POST /files/{id}/copy` はフォルダーを 403 `cannotCopyFile` で
    /// 拒む。Box の `/folders/{id}/copy` と Dropbox の `files/copy_v2` は受けるので既定のまま
    /// ——**既定を `true` にしてあるので、この本文を持たないこと自体が「受け付ける」の表明**に
    /// なる。
    ///
    /// **移動は関係ない。** 3 者ともフォルダーの移動（Google Drive なら親の付け替え PATCH）は
    /// 受け付けるので、[`move_one`](Self::move_one) にはフォルダーがそのまま渡る。「転送」で
    /// 一括りにして両方を置き換えると、動く経路まで往復の多い形へ落ちる。
    fn copies_folders(&self) -> bool {
        true
    }

    /// 単一アイテムを `dest_parent` 配下へ移動する（`new_name` があれば改名）。
    ///
    /// `new_name` が要るのは「両方残す」（#801）で別名へ移すときだけ。3 者とも移動は
    /// 1 リクエストで名前まで指定できるので、移動してから改名する 2 往復にはしないこと。
    ///
    /// `modified` は**出所の更新日時**（#1835）。移動そのものは既存オブジェクトの付け替えなので
    /// 日時を動かさないが、**`new_name` を伴う移動は改名でもある**——実測 2026-08-23: Google
    /// Drive は `name` を載せた PATCH で `modifiedTime` を現在時刻へ進める。同じリクエストに
    /// `modifiedTime` を載せれば往復を増やさずに保てるので、`copy_one` と同じ契約にしてある
    /// （[`timestamp_change_support`](Self::timestamp_change_support) が `None` 以外の provider は
    /// この値を反映すること）。
    ///
    /// **`new_name` が `None` のときは `None` が渡る**。名前を変えない移動は日時を動かさず、
    /// 出所を引く往復も要らない。
    fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// `dir` 直下に名前 `name` の項目があればそれを返す（衝突検出、#1153）。
    ///
    /// ネイティブ転送（同一アカウント内の copy/move）では**ここが唯一の衝突判定点**になる。
    /// [`WritableFileSystem::supports_native_transfer`] が既定 `true` のため同一アカウント内の
    /// copy/move は共通層の `cross_fs_copy_items`（＝競合を尋ねる場所）を通らず、ここで
    /// 検出しないと既存を無確認で上書き / 二重作成してしまう。
    ///
    /// 同期版の [`resolve_existing`](Self::resolve_existing) と役割は同じだが、こちらは
    /// **非同期文脈から呼べる**ことが要点。`resolve_existing` の実装は `block_on_async` を
    /// 使うため、`copy_items` の `block_on_async` の中からは呼べない（ネストはハングする）。
    /// 両方を持つ provider は `resolve_existing` をこのメソッドの薄いラッパーにして、
    /// 判定手段を 1 つに保つこと。
    ///
    /// 「無い」と「取得に失敗した」を区別できない provider は `Ok(None)` へ寄せてよい
    /// （[`FileSystem::exists`] と同じ扱い）。`name` は**実名**（フラット id 系でも id では
    /// なく人間可読名）で渡る。
    ///
    /// [`WritableFileSystem::supports_native_transfer`]:
    ///     crate::domain::file_system::WritableFileSystem::supports_native_transfer
    fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> impl Future<Output = Result<Option<FileItem>, AppError>> + Send + 'a;

    /// 名前の同一性規則（既定は大小非区別）。
    ///
    /// [`find_existing`](Self::find_existing) の照合、「両方残す」の空き名判定、上書き用の
    /// 一時名の空き判定がすべてこの宣言を共有する（#1153）。ずれると片方が衝突を見落とし、
    /// 確認を出さないまま API の 409 で失敗する。[`FileSystem::name_equivalence`] としても
    /// そのまま公開される（#970）。
    ///
    /// 既定 `IgnoreCase` のままでよいのは Dropbox。Box は分音記号も区別しないので
    /// `IgnoreCaseAndAccents`（#1162）。Google Drive は同一フォルダー内に大小違い（どころか
    /// 完全な同名）を共存させられるので `Exact` を返す。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::IgnoreCase
    }

    /// `a` と `b` が同じ項目を指すか（既定はパスの一致）。
    ///
    /// 「同じフォルダーへの転送」で、宛先に見つかった同名項目が**転送元自身**でないかを
    /// 確かめるために使う（#1153）。取り違えると上書きの「既存を消してから転送」で
    /// コピー元を消してしまう。フラット id 系はスキーム付き（`box://{id}`）と裸 id が
    /// 混在しうるので override すること。
    fn is_same_item(&self, a: &Path, b: &Path) -> bool {
        a == b
    }

    /// 更新日時を書き換える。既定は [`AppError::Unsupported`]（#1846）。
    ///
    /// 実装するかどうかは
    /// [`timestamp_change_support`](Self::timestamp_change_support) の宣言と**対**にすること
    /// （[`ConnectionProvider`] が #1828 で採ったのと同じ規約）。既定が `Ok(())` ではなく
    /// `Err` なのは、宣言を忘れた / 宣言だけ上げた provider が「変更しましたが値は変わって
    /// いません」を返さないようにするため——共通層は宣言を見て呼ぶか決めるので、宣言と実装が
    /// 割れたときに黙って成功されるのが最も分かりにくい。
    ///
    /// **既定のままにする provider は、この本文を持たないこと自体が「非対応」の表明**になる。
    /// 送っても宛先に効かない要求を実装として残すと、宣言を上げた日に「成功と出るのに変わら
    /// ない」が生まれる（Box が #1846 でその一歩手前にいた）。
    ///
    /// [`ConnectionProvider`]: crate::domain::connection_provider::ConnectionProvider
    fn update_modified_time<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
        _mtime: SystemTime,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        std::future::ready(Err(AppError::Unsupported))
    }

    // ─── I/O（provider の薄い reader/writer へ橋渡し）─────────────────────

    /// ダウンロード用のストリーミングリーダーを返す。
    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError>;

    /// 変換して書き出す項目なら、その計画（#1874）。**そのまま運べる項目は `None`**。
    ///
    /// 既定は `None`（＝どの項目も変換しない）。実際に返すのは Google Drive だけで、
    /// ネイティブ形式（`application/vnd.google-apps.*`）を `export` の形式と拡張子つきの
    /// 名前へ写す。往復は足さない——材料は一覧／`get_item` が既に返した値だけ。
    ///
    /// **[`open_export`](Self::open_export) と対で実装すること。** 計画だけ返して開けない
    /// provider は、宛先の名前を変えてから失敗する形になる（#1846 の「宣言と実装が割れる」の
    /// 裏返し）。既定の `open_export` が `Err` を返すのはその取り違えを黙って通さないため。
    fn export_plan(&self, _name: &str, _subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
        None
    }

    /// [`export_plan`](Self::export_plan) が返した計画に沿って本体を開く（#1874）。
    ///
    /// 戻り値の `Option<u64>` は応答が名乗った実バイト数（`Content-Length`）。取れなければ
    /// `None`——**一覧の `size` で埋めない**（Drive のネイティブ形式では桁が違う）。
    fn open_export(
        &self,
        _http: &CloudHttp<'_>,
        _path: &Path,
        _plan: &ExportPlan,
    ) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
        Err(AppError::Unsupported)
    }

    /// アップロード用のライターを返す。
    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError>;

    // ─── ポリシー hook（既定値は Dropbox 系＝階層パスの挙動）─────────────

    /// 転送・削除対象の**実名**。階層パス系は `path` から、フラット id 系は呼び出し元が
    /// 引き回した `names[index]`（無ければ id）を使う（#467）。
    ///
    /// 進捗ダイアログの表示名であると同時に、[`find_existing`](Self::find_existing) へ渡す
    /// 衝突検出のキーでもある（#1153）。`names` が無い経路のフォールバックがフラット id 系で
    /// id になるのは表示の都合で、その場合の衝突検出は空振りする（実運用の呼び出し元は
    /// 常に実名を渡す）。
    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String;

    /// 複製（`duplicate_item`）の複製先フォルダー。階層パスは `src.parent()`、
    /// フラット id は呼び出し元が渡す `dest_dir` を使う。
    fn duplicate_parent<'a>(&self, src: &'a Path, dest_dir: &'a Path) -> &'a Path;

    /// 全ページ収集後の一覧整形（既定は無整形）。Dropbox はフォルダー優先＋名前順に
    /// クライアント側ソートする。
    fn finalize_listing(&self, _items: &mut Vec<FileItem>) {}

    /// 書き込み前に実体（実 id）の作成が必要か（既定 `false`）。**フラット id 系（Box と
    /// Google Drive）が `true`**——どちらも `{親}/{名前}` を綴っても無効な id にしかならない。
    ///
    /// この宣言は書き込みの手順だけでなく、**合成したパスが宛先を指せるか**の判定にも使われる
    /// （`transfer_timestamps::dest_addressable_by_path`）。片方だけを挙げた綴りにすると、
    /// もう片方が「パスで指せる」側に見える（#1854 の Issue はこの doc から出発していた）。
    fn requires_create_before_write(&self) -> bool {
        false
    }

    /// `create_file` が既存の実体を変えないと保証できるか（既定 `false`）。
    /// 意味は `WritableFileSystem::supports_exclusive_create` と同じ。
    fn supports_exclusive_create(&self) -> bool {
        false
    }

    /// 属性設定（既定 `Ok(())`＝無視）。対応しない provider は `Err` を返す。
    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Ok(())
    }

    /// タイムスタンプ変更の対応範囲（#939）。既定は [`TimestampSupport::None`]（非対応）。
    /// Google Drive（`modifiedTime` の PATCH）と Box（`content_modified_at` の PUT・#1847）が
    /// `ModifiedOnly` を返す。一括タイムスタンプ変更ダイアログの日時フィールド活性制御に使う。
    ///
    /// `None` 以外を返す provider は
    /// [`update_modified_time`](Self::update_modified_time) を実装すること（#1846）。
    /// **判定の基準は「API に書き込む口があるか」ではなく「この FS が更新日時として読んでいる
    /// 値が動くか」**——書ける口があっても読む値と別のフィールドなら、利用者から見て何も
    /// 変わらない（Box の `content_modified_at` がそれ。下記）。
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        crate::domain::file_system::TimestampSupport::None
    }

    /// サーバーサイドのコピー・改名・移動で更新日時が**サーバー側で保たれる**か（既定 `false`。#1847）。
    ///
    /// `true` の provider には、出所の更新日時を引く往復（[`RestCloudFileSystem::declared_metadata`]）
    /// を払わせない。渡しても反映する先が無いのではなく、**渡す必要が無い**——コピーは元の値を
    /// 継承し、名前を載せた要求でも値が動かないので、[`copy_one`](Self::copy_one) /
    /// [`move_one`](Self::move_one) / [`rename`](Self::rename) には `None` が渡る。
    ///
    /// [`timestamp_change_support`](Self::timestamp_change_support) とは**別の軸**であることに注意。
    /// あちらは「明示的に日時を変えられるか」で、こちらは「転送・改名が日時を壊すか」。Box は
    /// 前者が `ModifiedOnly` で後者が `true`（`content_modified_at` は copy で自動継承され、
    /// `PUT {name}` / `PUT {parent,name}` でも保たれる。実測 2026-08-24）。Google Drive は前者が
    /// `ModifiedOnly` で後者が `false`（`name` を載せた PATCH が `modifiedTime` を現在時刻へ
    /// 進めるので、同じ body に値を載せ直す必要がある。#1835 / #1845）。
    ///
    /// **`true` を返すなら、日時を載せないことまで含めて対**にすること。載せる実装を残したまま
    /// 宣言だけ立てると、往復を省いた結果 `None` が送られて日時が消える。
    fn server_side_ops_preserve_modified_time(&self) -> bool {
        false
    }

    /// 上書き対象の実 id 解決（既定 `Ok(None)`）。フラット id 系（Box / GD）が
    /// `fs` の一覧 API を使って override する。
    fn resolve_existing(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        _dir: &Path,
        _name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// `VirtualPath` の親情報補完（既定は素通し）。Box / GD が `fs` 経由で override する。
    fn resolve_virtual_path(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        path
    }

    /// この URL が**不透明な共有リンク**か（既定: 共有リンクという概念を持たない）。
    ///
    /// **ドメイン側の判定と同じ 1 本を引くこと**（Dropbox は
    /// [`VirtualPath::is_dropbox_sharing_url`]）。別に持つと、ドメインが「通常の項目」と読む
    /// 綴りを FS が共有リンク解決へ投げる食い違いになる（PR #1814 レビュー P2）。
    fn is_sharing_url(_url: &str) -> bool {
        false
    }

    /// 共有リンクを、この FS が普段扱う**正規のパス**へ解決する（#1806）。
    ///
    /// 既定は「解決できない」。[`Self::is_sharing_url`] が真を返す provider だけが実装する。
    fn resolve_sharing_url<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        url: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a {
        async move { Err(AppError::UnsupportedUrl(url.to_string())) }
    }

    /// 項目を既定ブラウザーで表示するための Web URL（#858）。
    ///
    /// 既定は「開く先が無い」。簡易REST三種はいずれもこれを実装し、Enter / ダブルクリック
    /// での実行をブラウザー表示へつなげる。デスクトップ Office 用の直リンクは 3 者とも
    /// 持たないため、[`WebOpenableFileSystem::document_url`](crate::domain::file_system::WebOpenableFileSystem::document_url)
    /// は既定（`Err`）のままで、実行は必ずこちらへ落ちる。
    ///
    /// `resolve_existing` 同様、API 往復が要る provider は `fs` から HTTP コンテキストを
    /// 組んで `block_on_async` する。
    fn browser_url(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        _path: &Path,
    ) -> Result<String, AppError> {
        Err(AppError::ExternalOpenUnavailable)
    }
}

/// 簡易REST三種共通の汎用ファイルシステム。provider 固有点を [`CloudProvider`] に委ね、
/// ページ収集ループ・件数ベースの cancel/progress ループ・trait ブリッジを一手に担う。
pub struct RestCloudFileSystem<P: CloudProvider> {
    provider: P,
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    base_url: String,
    /// 共有リンク URL → 解決済みの正規パスの対応（#1806）。
    ///
    /// 埋めるのは列挙（ワーカースレッド）だけで、読むのは
    /// [`FileSystem::resolve_canonical_path`]——UI スレッドから呼ばれるそちらで往復を
    /// 払わないための持ち物である（`GraphFileSystem::sharing_url_cache` と同じ役割）。
    sharing_url_cache: RwLock<HashMap<String, String>>,
}

impl<P: CloudProvider> RestCloudFileSystem<P> {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        let provider = P::create();
        let base_url = provider.base_url();
        Self {
            provider,
            auth_service,
            client: crate::infrastructure::http_client::new_client(),
            base_url,
            sharing_url_cache: RwLock::new(HashMap::new()),
        }
    }

    /// テスト用にベース URL を差し替える（モックサーバー向け）。
    /// フラット id 系 provider（Box / GD）の FS レベルテストで使う。
    #[cfg(test)]
    pub(crate) fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    pub(crate) fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// provider 固有の材料を**構築直後に 1 度だけ**差し込む（#1885）。
    ///
    /// [`CloudProvider::create`] は引数を取らない——provider ごとに要る材料が違い、汎用側の
    /// 署名に並べると使わない provider にまで引数が生える。`Arc<dyn FileSystem>` へ入れた後は
    /// 可変で触れないので、渡せるのはここだけである。
    pub fn with_provider_setup(mut self, setup: impl FnOnce(&mut P)) -> Self {
        setup(&mut self.provider);
        self
    }

    /// テスト用: provider へ可変アクセスし、固有フィールド（Dropbox の content URL 等）を
    /// モックサーバーへ差し替える。
    #[cfg(test)]
    pub(crate) fn provider_mut(&mut self) -> &mut P {
        &mut self.provider
    }

    /// 1 操作分の [`CloudHttp`] を組み立てる。`token` は呼び出し側が保持し、その借用が
    /// http より長生きすること。`resolve_existing` / `resolve_virtual_path` を override する
    /// provider が `fs` からコンテキストを組むためにも使う。
    pub(crate) fn http<'a>(&'a self, token: &'a str) -> CloudHttp<'a> {
        CloudHttp {
            client: &self.client,
            base_url: &self.base_url,
            token,
        }
    }

    /// 全ページを収集して 1 つの一覧にまとめ、provider の整形を適用する。
    async fn list_all(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.list_all_on(&http, path, None).await
    }

    /// [`list_all`](Self::list_all) の本体。**既に組んである [`CloudHttp`] で列挙する**版。
    ///
    /// 階層再現コピー（[`copy_tree`](Self::copy_tree)）は 1 操作ぶんのトークンを使い回す
    /// 非同期文脈の中から配下を列挙するので、`list_all` のようにここでトークンを取り直すと
    /// 木の深さ×フォルダー数だけ余計な取得が走る。
    ///
    /// **キャンセルはページ境界まで届ける**（#1844 レビュー P2）。フォルダー 1 つの列挙は
    /// 1 往復とは限らない——Drive の `pageSize` は 1,000 なので、子の多いフォルダーでは継続
    /// ページが何本も走る。呼び出し側（`copy_tree`）が子 1 件ごとに見るだけでは、**その 1 回の
    /// 列挙が終わるまで戻ってこない**ので、押した「キャンセル」が進捗ダイアログの中で無反応に
    /// なる（#1486 の `collect_source_dir_times` が同じ理由でトークンをバッチ境界まで渡している）。
    /// ループの頭で見るので、**1 ページ目を取りに行く前**にも効く。
    async fn list_all_on(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<FileItem>, AppError> {
        // 共有リンクの解決も往復なので、**その手前でもキャンセルを見る**。ループ頭の検査だけ
        // では「1 ページ目を取りに行く前にも効く」という下の契約（#1844 レビュー P2）が、
        // 解決の 2 往復ぶん破れる。
        if Self::is_cancelled(cancellation_token) {
            return Err(AppError::OperationCancelled);
        }
        // 共有リンクの列挙は**正規のパスへの列挙へ差し替える**（#1806）。解決してしまえば
        // 以降は普通の項目とまったく同じ経路——子のパス・`join` / `parent`・ダウンロード・
        // 検索が、共有リンク専用の第 2 のパス空間を持たずに成立する。
        let resolved = self.resolve_sharing_path(http, path).await?;
        let path = resolved.as_deref().unwrap_or(path);
        let mut all: Vec<FileItem> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            if Self::is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let (items, next) = self.provider.list_page(http, path, cursor.take()).await?;
            all.extend(items);
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        self.provider.finalize_listing(&mut all);
        Ok(all)
    }

    /// 共有リンクなら正規のパスへ解決し、対応をキャッシュへ記録する（#1806）。
    ///
    /// 共有リンクでなければ `None`（＝呼び出し側は受け取ったパスをそのまま使う）。
    async fn resolve_sharing_path(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Option<PathBuf>, AppError> {
        let url = path.to_string_lossy();
        if !P::is_sharing_url(url.as_ref()) {
            return Ok(None);
        }
        let canonical = self
            .provider
            .resolve_sharing_url(http, url.as_ref())
            .await?;
        if let Ok(mut cache) = self.sharing_url_cache.write() {
            cache.insert(url.into_owned(), canonical.to_string_lossy().into_owned());
        }
        Ok(Some(canonical))
    }

    fn is_cancelled(token: Option<&AtomicBool>) -> bool {
        token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
    }

    /// 戻り値は `(消せたトップレベル項目, 結果)`（#1764）。1 件ずつ消していくので**途中で
    /// 落ちてもそこまでは消えている**——`?` で抜けると実績が伝わらず、実体が消えたのに履歴へ
    /// 何も載らないまま直後の `Z` が一つ前の無関係な操作を取り消す。件数でなくパスを返すのは、
    /// 消費者（履歴の絞り込み・タグ追従）が**どれが消えたか**を要るため。
    ///
    /// `permanent` が偽で provider が [`CloudProvider::trashes_restorably`] なら
    /// `trash_one`（ごみ箱送り）、それ以外は `delete_one`（#2712）。
    ///
    /// 戻り値の第 2 要素は `deleted` と同順の復元の鍵（`trash_one` が返したもの）。`delete_one`
    /// 経路（`permanent` または `trashes_restorably` でない provider）では常に `None`。
    async fn delete_all(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        permanent: bool,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Vec<PathBuf>, Vec<Option<PathBuf>>, Result<(), AppError>) {
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut keys: Vec<Option<PathBuf>> = Vec::new();
        let result = async {
            let token = self.get_token()?;
            let http = self.http(&token);
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if Self::is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let key = if !permanent && self.provider.trashes_restorably() {
                    self.provider.trash_one(&http, path).await?
                } else {
                    self.provider.delete_one(&http, path).await?;
                    None
                };
                deleted.push(path.clone());
                keys.push(key);
                let name = self.provider.item_name(path, names, i);
                emit_progress(progress_callback, &name, i + 1, total);
            }
            Ok(())
        }
        .await;
        (deleted, keys, result)
    }

    /// 戻り値は**再現した器の日時**（#1854）と結果の対。
    ///
    /// **失敗しても採れたぶんを返す**（#1720 と同じ形）。途中で落ちても作り終えた器はもう宛先に
    /// 在るので、そこまでのぶんは日時を揃えられる——`Result` へ畳むと、部分的に運べた木の
    /// フォルダーだけが転送時刻のまま残る。
    #[allow(clippy::too_many_arguments)]
    async fn copy_all(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut crate::domain::job_ui::ConflictResolver<'_>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> CopyAllOutcome {
        let token = match self.get_token() {
            Ok(token) => token,
            // トークンが取れなかった＝1 件も運んでいない。
            Err(e) => return (Vec::new(), Vec::new(), Err(e)),
        };
        let http = self.http(&token);
        let total = srcs.len();
        let mut ctx = CopyCtx {
            http: &http,
            // 宛先に作り終えた項目の走行合計（#1844）。階層再現ではトップレベル 1 件が複数の
            // 項目を作るので、「何件目を処理中か」とは別物になる（`emit_progress` のドキュメント）。
            progress: CopyProgress {
                callback: progress_callback,
                processed: 0,
                total,
            },
            cancel: cancellation_token,
            reproduced: Vec::new(),
            dir_times: Vec::new(),
            visited: Vec::new(),
            server_copied: Vec::new(),
        };
        let result = async {
            for (i, src) in srcs.iter().enumerate() {
                if Self::is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let name = self.provider.item_name(src, names, i);
                // 宛先で名乗る名前（#1479）。**衝突検出もここから始める**——出所の名前で
                // 探すと、集中複写で `2024_a.txt` を置くのに `a.txt` の有無を尋ねることになる。
                let dest_name = crate::domain::file_system::dest_name_at(dest_names, i, &name);
                match self
                    .prepare_transfer(&http, conflict, src, &dest_name, dest)
                    .await?
                {
                    TransferPlan::Skip => continue,
                    TransferPlan::Send(new_name) => {
                        // 「両方残す」の別名が無くても、宛先名が出所と違えば付け直す（#1479）。
                        let new_name = new_name.or_else(|| {
                            crate::domain::file_system::dest_rename_at(dest_names, i, &name)
                        });
                        self.copy_item(&mut ctx, src, dest, new_name.as_deref(), &name)
                            .await?;
                        ctx.server_copied.push(src.clone());
                    }
                    TransferPlan::Replace { temp, existing } => {
                        // 上書きは一時名で運び、後始末の改名で目的の名前へ据える。**運ぶ前に採った
                        // 日時**を `commit_replace` まで持っていく必要があるので、`copy_item` が
                        // 実際に載せた値をそのまま受け取る（#1835）。
                        let modified = self
                            .copy_item(&mut ctx, src, dest, Some(&temp), &name)
                            .await?;
                        self.commit_replace(&http, dest, &temp, &existing, &dest_name, modified)
                            .await?;
                        ctx.server_copied.push(src.clone());
                    }
                }
            }
            Ok(())
        }
        .await;
        (ctx.dir_times, ctx.server_copied, result)
    }

    /// 転送 1 件ぶんのコピー。フォルダーを受け付けない provider ではここで階層を再現する（#1844）。
    ///
    /// 戻り値は**コピー先へ実際に載せた更新日時**。上書きの後始末（[`commit_replace`]）が同じ値を
    /// 改名の要求へ載せ直すために要る——渡さないと「同じコピーなのに、宛先に同名が有るかどうかで
    /// 結果が変わる」ことになる。フォルダーは常に `None`（下記）。
    ///
    /// `new_name` は**付け直す名前**（「両方残す」の別名・上書きの一時名）で、`None` なら
    /// 名前を変えない要求になる。`display_name` は進捗ダイアログへ出す名前で、`new_name` とは
    /// 別に受け取る——上書きは一時名（`a.txt.nextfiler-replacing`）で運ぶので、転送に使う綴りを
    /// そのまま表示すると利用者には見覚えの無い名前が出る。
    ///
    /// [`commit_replace`]: Self::commit_replace
    async fn copy_item(
        &self,
        ctx: &mut CopyCtx<'_>,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        display_name: &str,
    ) -> Result<Option<SystemTime>, AppError> {
        let item = self.copy_source(ctx.http, src).await;
        let is_dir = item.as_ref().is_some_and(FileItem::is_dir);
        if is_dir && !self.provider.copies_folders() {
            self.copy_tree(
                ctx,
                src,
                dest_parent,
                // 器の名前は**衝突検出が使った綴りと同じ**もの（`new_name` があればその別名、
                // 無ければ `item_name` が返した名前）にする。ここだけメタデータ由来の実名へ
                // 寄せると、`find_existing` が見た名前と実際に作る名前が割れる。
                new_name.unwrap_or(display_name),
                display_name,
                // 器へ**載せる**値ではなく、ジョブ層が後で書き戻すために控える値（#1854）。
                // すぐ下の `declared_modified` と違って
                // [`needs_source_modified`](Self::needs_source_modified) を通さないのは、
                // 問うていることが別だから——あちらは「コピー要求に日時を載せるか」で、
                // こちらは「この器の出所はいつだったか」。
                item.as_ref().and_then(|i| i.last_modified),
            )
            .await?;
            return Ok(None);
        }
        // フォルダーに日時を載せないのは #1835 の規約（運んだフォルダーの日時は #1486 の
        // `preserve_dir_timestamps` の担当で、サーバーサイド転送では宛先の実 id を持てないため
        // 意図的に外してある）。
        //
        // **この腕はどのテストにも掛からない**（変異させて確認済み）。ここへフォルダーが来るのは
        // 「`copies_folders()` が真」かつ「日時を宣言している」provider だけで、今はその組み合わせ
        // が無いため。それでも残すのは、上の階層再現へ回らないフォルダーについて**この規約を
        // 守っている場所が他に無い**から——移動側の同じ規約は `source_modified` にあり、そちらは
        // フォルダーの「両方残す」移動で実際に通る。
        let modified = if is_dir {
            None
        } else {
            item.and_then(|i| i.last_modified)
        };
        self.provider
            .copy_one(ctx.http, src, dest_parent, new_name, modified)
            .await?;
        ctx.progress.advance(display_name);
        Ok(modified)
    }

    /// フォルダーを**器の作成＋配下 1 件ずつのコピー**で再現する（#1844）。
    ///
    /// バイトはサーバー側に留まる（配下のファイルは [`CloudProvider::copy_one`] で複製する）ので、
    /// ストリーミング経路へ落とすより速い。配下ファイルの更新日時は**列挙が返した値をそのまま
    /// 使う**ので、#1835 の契約を往復ゼロで満たせる。
    ///
    /// **作った器自身には更新日時を載せない。** それは #1486 の `preserve_dir_timestamps` が扱う
    /// 別の話で、設定を見ずにここで復元すると設定 OFF でもフォルダーの日時が戻る経路が 1 つだけ
    /// できる。載せる代わりに `(実 id, 出所の日時)` を [`CopyCtx::dir_times`] へ控え、**設定を
    /// 見るジョブ層へ渡す**（#1854）。器の日時は配下を書いた時点で進むので、どのみち作った
    /// 直後に載せても消える。
    ///
    /// [`CopyCtx::reproduced`] は**この操作で作った器**を積んでいく。**自分の配下へのコピーを
    /// 終わらせるための終端条件**で、これが無いと `A` を `A\sub` へコピーしたときに、`sub` を
    /// 列挙した時点でさっき作った `A` の複製が現れて際限なく増え続ける（アプリの規約では copy を
    /// 自分の配下へ落とすのは許されている——`domain::drop_target::evaluate_drop` の self/child
    /// 制約は move 限定）。フラット id 系ではパスの包含関係を持てないので、S3 のように入口で
    /// 弾く形は採れない。照合を [`CloudProvider::is_same_item`] に通すのは、`gdrive://{id}` と
    /// 裸 id が混ざるため。結果は**開始時点のスナップショット**になる。
    ///
    /// 途中で失敗しても**巻き戻さない**。作った器と運べたぶんは残してエラーを返す——後始末の
    /// つもりの削除が、ごみ箱を経由しない FS（Google Drive）では取り返しのつかない消失になる
    /// （`commit_replace` が既存を転送成功まで消さないのと同じ理由）。
    async fn copy_tree(
        &self,
        ctx: &mut CopyCtx<'_>,
        src: &Path,
        dest_parent: &Path,
        dir_name: &str,
        display_name: &str,
        src_modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        // ここでキャンセルを見ないのは、**入口がどちらも直前に見ているから**——トップレベルは
        // `copy_all` のループ頭、再帰は下の子ループ。冒頭にもう 1 つ置くと、どの変異でも落ちない
        // 腕が増えるだけになる（実際に `if false &&` へ変異させて全テストが緑のままなのを確認した）。
        // 器を作った**後**の窓は `list_all_on` がページ境界で見る（レビュー P2）。
        ctx.visited.push(src.to_path_buf());
        let created = self
            .provider
            .create_dir(ctx.http, dest_parent, dir_name)
            .await?;
        ctx.reproduced.push(created.clone());
        // 器を作った直後に積むので、**親は必ず子より先**に並ぶ（配下へ降りるのはこの後）。
        if let Some(modified) = src_modified {
            ctx.dir_times.push((created.clone(), modified));
        }
        ctx.progress.advance(display_name);

        for child in self.list_all_on(ctx.http, src, ctx.cancel).await? {
            if Self::is_cancelled(ctx.cancel) {
                return Err(AppError::OperationCancelled);
            }
            if ctx
                .reproduced
                .iter()
                .any(|c| self.provider.is_same_item(c, &child.path))
            {
                continue;
            }
            if child.is_dir() {
                // 自分の祖先へ降りようとしていたら飛ばす（#1869）。フォルダーへの
                // ショートカットは参照先の子を返すので、A の中の「A へのショートカット」に
                // 降りると**Drive に無限にフォルダーを作り続ける**。器は既に作ってあるので、
                // 循環の入口はショートカット 1 つぶんの空フォルダーとして残る。
                if ctx
                    .visited
                    .iter()
                    .any(|seen| self.provider.is_same_item(seen, &child.path))
                {
                    continue;
                }
                Box::pin(self.copy_tree(
                    ctx,
                    &child.path,
                    &created,
                    &child.name,
                    &child.name,
                    // 列挙が返した値をそのまま使う＝出所を引き直す往復は増えない（#1854）。
                    child.last_modified,
                ))
                .await?;
                continue;
            }
            self.provider
                .copy_one(
                    ctx.http,
                    &child.path,
                    &created,
                    None,
                    self.declared_modified(&child),
                )
                .await?;
            ctx.progress.advance(&child.name);
        }
        ctx.visited.pop();
        Ok(())
    }

    /// コピーで出所のメタデータを引く（#1835 / #1844）。
    ///
    /// 引く理由は 2 つあり、**条件はここ 1 本にまとめる**——片方を呼び出し側へ散らすと、
    /// 宣言を変えた日に片方だけ直る形になる。
    ///
    /// 1. コピー先へ引き継ぐ**更新日時**（#1835）。宣言が `None` 以外の provider だけ。
    /// 2. **フォルダーかどうか**（#1844）。[`CloudProvider::copies_folders`] が偽の provider では
    ///    フォルダーかどうかで経路そのものが変わるので、日時を要さなくても引く。
    ///
    /// **今のところ 2 つの条件は同じ provider で揃っている**（唯一 `copies_folders()` が偽の
    /// Google Drive は `ModifiedOnly` も宣言している）ので、片方だけを見ても振る舞いは変わらない。
    /// それでも両方書くのは、**宣言どうしの暗黙の連結を作らない**ため——`copies_folders()` を
    /// 偽にする provider が日時を宣言しない日に、routing の材料が黙って消える。
    ///
    /// どちらの理由でも**ベストエフォート**。引けなければ `None` を返して
    /// [`CloudProvider::copy_one`] へ落とす——バイトはこれから運ぶのに、材料が揃わないことを
    /// 理由に転送そのものを失敗させるのは筋が違う（`transfer_timestamps::apply_modified` の
    /// 扱いに揃える）。フォルダーだったなら provider の API がそのまま拒むので、壊れるのは
    /// **元から壊れていた組み合わせだけ**で済む。
    async fn copy_source(&self, http: &CloudHttp<'_>, src: &Path) -> Option<FileItem> {
        // 日時の側の条件は [`needs_source_modified`](Self::needs_source_modified)（#1847）。
        // `accepts_timestamps()` だと、**サーバーが日時を保つ provider にまで往復を払わせる**
        // ——Box は `copies_folders()` が既定の `true` なので、ここが唯一の判定になる。
        if !self.provider.copies_folders() || self.needs_source_modified() {
            return self.provider.get_metadata(http, src).await.ok();
        }
        None
    }

    /// 既に手元にある一覧の項目から、コピー先へ載せる更新日時を採る（#1844）。
    ///
    /// 往復は増えない（列挙が返した値をそのまま使う）が、**値を要さない provider へは
    /// 渡さない**——判定は [`needs_source_modified`](Self::needs_source_modified) の 1 本を通す
    /// （宣言が `None` の provider に加え、サーバーが日時を保つ provider も対象・#1847）。
    fn declared_modified(&self, item: &FileItem) -> Option<SystemTime> {
        if !self.needs_source_modified() {
            return None;
        }
        item.last_modified
    }

    /// 移動先へ引き継ぐ**出所ファイルの更新日時**を採る（#1835）。
    ///
    /// 移動そのものは既存オブジェクトの付け替えなので日時を動かさないが、**名前を載せた要求は
    /// 改名でもある**——「両方残す」の別名と、上書きが使う一時名がこれ。ストリーミング経路
    /// （`cross_fs_copy_items`）は #1827 で書き戻すようになったが、同一アカウント内の転送は
    /// そこを通らない。
    ///
    /// **コピー側は [`copy_source`](Self::copy_source) を通る**（#1844）。あちらは日時に加えて
    /// 「フォルダーかどうか」も要るため、宣言を見る条件がここと違う。
    ///
    /// 引くのは**宛先が日時の変更を受け付けるときだけ**。判定は
    /// [`accepts_timestamps`](Self::accepts_timestamps) の 1 本だけを見る。ネイティブ転送は
    /// 同一インスタンス内でしか起きないので、出所と宛先の宣言は同じものになる。往復が
    /// 1 回増えるのも、宣言した provider だけで済む。
    ///
    /// **フォルダーは対象外**（`None` を返す）。運んだフォルダーの更新日時は #1486 の
    /// `preserve_dir_timestamps` が扱う別の話で、そちらはサーバーサイド転送では宛先の実 id を
    /// 持てないため意図的に外してある。
    ///
    /// **ベストエフォート**。取得に失敗しても `None` を返して転送は続ける——バイトはこれから
    /// 運ぶのに、日時の材料が揃わないことを理由に転送そのものを失敗させるのは筋が違う
    /// （`transfer_timestamps::apply_modified` の扱いに揃える）。
    async fn source_modified(&self, http: &CloudHttp<'_>, src: &Path) -> Option<SystemTime> {
        let item = self.declared_metadata(http, src).await?;
        if item.is_dir() {
            return None;
        }
        item.last_modified
    }

    /// 更新日時のために 1 往復払ってよいかを見て、よければメタデータを引く（#1835 / #1845）。
    ///
    /// 値を集める往復が無駄になる provider は
    /// [`needs_source_modified`](Self::needs_source_modified) で先に断つ。取得の失敗は `None`
    /// （ベストエフォート）。
    async fn declared_metadata(&self, http: &CloudHttp<'_>, path: &Path) -> Option<FileItem> {
        if !self.needs_source_modified() {
            return None;
        }
        self.provider.get_metadata(http, path).await.ok()
    }

    /// この provider が更新日時の書き換えを**受け付けるか**（#1835 / #1845 / #1844）。
    ///
    /// **[`CloudProvider::timestamp_change_support`] を読む腕はここ 1 本だけ**にする。宣言のたびに
    /// 呼び出し側へ条件が散ると、片方だけ直した日に食い違う。ここに「Google Drive か」のような
    /// provider 種別の検査を足すと、`transfer_timestamps::dest_accepts_timestamps` と同じ規則が
    /// 2 か所へ割れる。
    ///
    /// **これは「書けるか」であって「値を集めるか」ではない**（#1847）。両者が一致しない
    /// provider が出たため、値を集める腕（[`declared_metadata`] / [`declared_modified`] /
    /// [`copy_source`]）は直接ここを見ず、[`needs_source_modified`] を通す。
    ///
    /// [`declared_metadata`]: Self::declared_metadata
    /// [`declared_modified`]: Self::declared_modified
    /// [`copy_source`]: Self::copy_source
    /// [`needs_source_modified`]: Self::needs_source_modified
    fn accepts_timestamps(&self) -> bool {
        self.provider.timestamp_change_support() != TimestampSupport::None
    }

    /// 出所の更新日時を**集める価値があるか**（#1847）。
    ///
    /// [`accepts_timestamps`](Self::accepts_timestamps) とは**別の軸**であることに注意。あちらは
    /// 「日時を書けるか」で、こちらは「転送・改名のために値を用意する必要があるか」。
    /// [`CloudProvider::server_side_ops_preserve_modified_time`] が `true` の provider では
    /// サーバーが元の値を保つので、**書けるが集める必要は無い**——`true` を返す Box が
    /// まさにこれで、宣言は `ModifiedOnly` のまま往復は 1 回も払わない。
    ///
    /// **`accepts_timestamps` 側に畳んではいけない。** あちらはクロス FS の書き戻し
    /// （`transfer_timestamps::dest_accepts_timestamps` と同じ規則）が見る宣言で、Box でも
    /// `true` である必要がある——ローカルから運んだバイトの日時は `update_timestamps` で
    /// 書き戻すしかなく、そこを閉じると #1827 が Box だけ効かなくなる。
    ///
    /// 「値を集めるか」を判断する腕は**すべてここを通す**（[`declared_metadata`] の往復も、
    /// 既に手元にある値を載せる [`declared_modified`] も、コピーの [`copy_source`] も）。
    ///
    /// [`declared_metadata`]: Self::declared_metadata
    /// [`declared_modified`]: Self::declared_modified
    /// [`copy_source`]: Self::copy_source
    fn needs_source_modified(&self) -> bool {
        self.accepts_timestamps() && !self.provider.server_side_ops_preserve_modified_time()
    }

    /// 改名の前に、その項目が今持っている更新日時を採る（#1845）。
    ///
    /// [`source_modified`](Self::source_modified) と違って**フォルダーも対象**。あちらが
    /// フォルダーを外すのはサーバーサイド転送が宛先の実 id を持てないからで、改名は既存の
    /// 実体をそのまま指すのでその制約が無い。実測 2026-08-23: フォルダーの `PATCH {name}` も
    /// `modifiedTime` を現在時刻へ進め、同じ body に `modifiedTime` を載せれば保たれた。
    async fn rename_modified(&self, http: &CloudHttp<'_>, target: &Path) -> Option<SystemTime> {
        self.declared_metadata(http, target).await?.last_modified
    }

    /// 別名で移すときだけ [`source_modified`](Self::source_modified) を通す（#1835）。
    ///
    /// 名前を変えない移動は既存オブジェクトの付け替えだけで日時が動かないので、出所を引く
    /// 往復は無駄になる。**日時が動く操作にだけ費用を払う**という線を、`move_all` の腕の中に
    /// 埋めずにここで 1 か所にする。
    async fn renamed_move_modified(
        &self,
        http: &CloudHttp<'_>,
        src: &Path,
        new_name: &Option<String>,
    ) -> Option<SystemTime> {
        if new_name.is_none() {
            return None;
        }
        self.source_modified(http, src).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn move_all(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut crate::domain::job_ui::ConflictResolver<'_>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if Self::is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let name = self.provider.item_name(src, names, i);
            // 宛先で名乗る名前（#1479）。理由は `copy_all` と同じ。
            let dest_name = crate::domain::file_system::dest_name_at(dest_names, i, &name);
            match self
                .prepare_transfer(&http, conflict, src, &dest_name, dest)
                .await?
            {
                TransferPlan::Skip => continue,
                TransferPlan::Send(new_name) => {
                    let new_name = new_name.or_else(|| {
                        crate::domain::file_system::dest_rename_at(dest_names, i, &name)
                    });
                    // **名前を変える移動だけ出所を引く**（#1835）。「両方残す」で別名へ移すのは
                    // 改名でもあり、そのままだと日時が転送時刻へ進む。名前を変えない移動は
                    // 付け替えだけなので日時は動かず、往復を払う理由が無い。集中移動（#1479）で
                    // 名前が変わる場合も同じ理屈なので、この `new_name` の判定へ合流させてある。
                    let modified = self.renamed_move_modified(&http, src, &new_name).await;
                    self.provider
                        .move_one(&http, src, dest, new_name.as_deref(), modified)
                        .await?;
                }
                TransferPlan::Replace { temp, existing } => {
                    // 上書きは一時名で運ぶ＝ここも改名。さらに後始末の改名がもう一度日時を
                    // 進めるので、**運ぶ前に採った値**を `commit_replace` まで持っていく。
                    let modified = self.source_modified(&http, src).await;
                    self.provider
                        .move_one(&http, src, dest, Some(&temp), modified)
                        .await?;
                    self.commit_replace(&http, dest, &temp, &existing, &dest_name, modified)
                        .await?;
                }
            }
            emit_progress(progress_callback, &name, i + 1, total);
        }
        Ok(())
    }

    // ─── 衝突解決（#1153）────────────────────────────────────────────────

    /// 宛先の同名を検出し、ユーザーの選択に沿って**転送直前の準備まで**済ませる。
    ///
    /// 返り値の [`TransferPlan::Send`] が持つのは `copy_one` / `move_one` へ渡す `new_name`
    /// （`None` なら元の名前のまま）。上書きは [`TransferPlan::Replace`] を返し、既存には
    /// **まだ手を触れない**（後始末は [`commit_replace`](Self::commit_replace)）。
    async fn prepare_transfer(
        &self,
        http: &CloudHttp<'_>,
        conflict: &mut crate::domain::job_ui::ConflictResolver<'_>,
        src: &Path,
        name: &str,
        dest: &Path,
    ) -> Result<TransferPlan, AppError> {
        use crate::domain::job_ui::ConflictResolution;

        let Some(existing) = self.provider.find_existing(http, dest, name).await? else {
            return Ok(TransferPlan::Send(None));
        };
        // 見つかった「既存」が転送元自身なら、それは同じフォルダーへの転送＝何も起きない
        // 組み合わせなので飛ばす。ここで尋ねて上書きに進むと、上書きの後始末が
        // **コピー元を消す**ことになる（Google Drive の削除は trash を経由しないので
        // 取り返しがつかない）。
        //
        // UI 側の no-op ガード（`domain::drop_target::is_redundant_transfer`）は
        // `src.parent()` と宛先を比べるため、パスから親を導けないフラット id 系
        // （Box / Google Drive）では素通りする。つまりここが最後の砦になる。
        if self.provider.is_same_item(src, &existing.path) {
            return Ok(TransferPlan::Skip);
        }
        let info = self
            .conflict_info_for(http, conflict, src, name, &existing)
            .await;
        match conflict.resolve(&info) {
            ConflictResolution::Overwrite => {
                // 簡易REST三種はいずれも Graph の `@microsoft.graph.conflictBehavior=replace`
                // に相当する指定を持たない（Dropbox の copy_v2 / move_v2 は `autorename` だけ、
                // Box の copy は 409、Google Drive は同名を許して二重に作る）。上書きは
                // 「一時名で転送 → 既存を消す → 目的の名前へ直す」の 3 手で実現する。
                //
                // フォルダー同士だけは投げる前に止める。ここで消せるのは**既存フォルダーの
                // 中身ごと**で、Explorer やクロス FS コピー（`cross_fs_copy_items`）の
                // 「マージして中のファイルごとに尋ねる」とは結果が別物になってしまうため
                // （Graph 側で同じ判断をした #1102 / #1124 と揃える）。
                if existing.is_dir() {
                    return Err(AppError::OverwriteUnsupported(name.to_string()));
                }
                Ok(TransferPlan::Replace {
                    temp: self.replacement_name(http, dest, name).await?,
                    existing: existing.path,
                })
            }
            ConflictResolution::KeepBoth => Ok(TransferPlan::Send(Some(
                self.keep_both_name(http, dest, name).await?,
            ))),
            ConflictResolution::Skip => Ok(TransferPlan::Skip),
            ConflictResolution::Cancel => Err(AppError::OperationCancelled),
        }
    }

    /// 競合ダイアログへ渡す比較材料を組み立てる（#801）。
    ///
    /// 宛先側は競合検出でもう取れているので、増えるのはコピー元の 1 往復だけ。それも走るのは
    /// **尋ねるときだけ**——「すべて〜」が確定した後は
    /// [`ConflictResolver::needs_conflict_info`](crate::domain::job_ui::ConflictResolver::needs_conflict_info) が
    /// `false` になり、名前だけの `ConflictInfo` を返して往復を省く（省かないと多数選択で
    /// 件数ぶん無駄に払う）。取得に失敗しても名前だけで尋ねられるよう、空の側へ倒す。
    async fn conflict_info_for(
        &self,
        http: &CloudHttp<'_>,
        conflict: &crate::domain::job_ui::ConflictResolver<'_>,
        src: &Path,
        name: &str,
        existing: &FileItem,
    ) -> crate::domain::job_ui::ConflictInfo {
        use crate::domain::job_ui::{ConflictInfo, ConflictSide};
        if !conflict.needs_conflict_info() {
            return ConflictInfo::named(name);
        }
        ConflictInfo::new(
            name,
            self.provider
                .get_metadata(http, src)
                .await
                .ok()
                .as_ref()
                .map(ConflictSide::of)
                .unwrap_or_default(),
            ConflictSide::of(existing),
        )
        // `find_existing` は provider の `name_equivalence` で畳んで引き当てるため、
        // `existing` の実表記は `name` と違いうる（Box の `Test.txt` ↔ `tèst.txt` #1186）。
        // 上書きで消えるのは `existing` のほうなので、その実名を添える。
        .with_dest_name(&existing.name)
    }

    /// 上書きの後始末: 一時名で置いた新しい実体を、目的の名前へ据える（#1153）。
    ///
    /// **既存を消すのはここまで来てから**——転送より先に消すと、転送が認証切れ・通信障害・
    /// quota などで失敗したときに既存だけが失われる（Google Drive の削除は trash を経由しない
    /// ので取り返しがつかない）。上書きの承認は「転送に失敗したら消えてよい」の承認ではない。
    ///
    /// 途中で失敗しても**どの段階でも実体は残る**: 削除に失敗すれば新旧の 2 つが残り、改名に
    /// 失敗すれば新しい実体が一時名のまま残る。いずれもエラーを返して呼び出し元へ伝える。
    ///
    /// 一時名から実体を引き直すのは、`copy_one` / `move_one` が生成物のパス / id を返さないため
    /// （フラット id 系では合成できない）。`temp` は宛先で一意なので取り違えは起きない。
    ///
    /// `modified` は**出所の更新日時**（#1835）。最後の改名は名前を載せた要求なので、渡さないと
    /// 転送で揃えた日時をここで現在時刻へ進めてしまう——「同じコピーなのに、宛先に同名が
    /// 有るかどうかで結果が変わる」ことになる。[`CloudProvider::rename`] が同じ要求に載せるので
    /// 往復は増えない（#1845 より前は改名のあとに `update_modified_time` を撃つ 2 往復だった）。
    ///
    /// **`modified` は転送より前に採ったもの**でなければならない。「改名の直前に置かれている
    /// 実体を観測すればよい」は**移動では成り立たない**——一時名での移動は `move_one` が
    /// `name` を同じ PATCH に載せるので、**運び終えた時点でもう日時は飛んでいる**（実測: 実
    /// アカウントで上書き移動が転送時刻になった。モックは自分が書いた日時を返すので、この
    /// 食い違いは原理的に出ない）。移動そのものが日時を保つこと（親の付け替えだけの PATCH）と
    /// 混同しないこと。
    async fn commit_replace(
        &self,
        http: &CloudHttp<'_>,
        dest: &Path,
        temp: &str,
        existing: &Path,
        name: &str,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let placed = self
            .provider
            .find_existing(http, dest, temp)
            .await?
            .ok_or_else(|| AppError::PathNotFound(temp.to_string()))?;
        self.provider.delete_one(http, existing).await?;
        self.provider
            .rename(http, &placed.path, name, modified)
            .await?;
        Ok(())
    }

    /// 「両方残す」で使う宛先名を解決する（#801）。
    ///
    /// 名前の規則（`foo.txt` → `foo~1.txt`）は `application::unique_name` の単一ソースを使い、
    /// クロス FS コピーと同じ名前が出るようにする。
    async fn keep_both_name(
        &self,
        http: &CloudHttp<'_>,
        dest: &Path,
        name: &str,
    ) -> Result<String, AppError> {
        let taken = self.taken_names(http, dest).await?;
        let equivalence = self.provider.name_equivalence();
        Ok(crate::application::unique_name::resolve_duplicate_name(
            name,
            |candidate| taken.contains(&equivalence.name_key(candidate)),
        ))
    }

    /// 上書きで一時的に使う宛先名を解決する（#1153）。
    ///
    /// `foo.txt` → `foo.txt.nextfiler-replacing`（埋まっていれば ` (2)` … と進む）。見えても
    /// 何かは分かる名前にしてあるのは、改名の前で失敗するとこの名前のまま残るため。
    async fn replacement_name(
        &self,
        http: &CloudHttp<'_>,
        dest: &Path,
        name: &str,
    ) -> Result<String, AppError> {
        let taken = self.taken_names(http, dest).await?;
        let equivalence = self.provider.name_equivalence();
        Ok(crate::application::unique_name::resolve_unique_name(
            &format!("{}{}", name, REPLACING_SUFFIX),
            |candidate| taken.contains(&equivalence.name_key(candidate)),
        ))
    }

    /// 宛先フォルダー直下の名前を、FS の同一性規則で正規化した集合として集める。
    ///
    /// 判定に同期の `name_exists` を使えないため（ここは非同期文脈で、`block_on_async` の
    /// 入れ子はハングする）、宛先フォルダーを 1 度だけ列挙する。
    async fn taken_names(
        &self,
        http: &CloudHttp<'_>,
        dir: &Path,
    ) -> Result<std::collections::HashSet<String>, AppError> {
        let equivalence = self.provider.name_equivalence();
        let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let (items, next) = self.provider.list_page(http, dir, cursor.take()).await?;
            taken.extend(
                items
                    .into_iter()
                    .map(|item| equivalence.name_key(&item.name)),
            );
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        Ok(taken)
    }
}

/// 上書きで一時的に付ける名前の接尾辞（[`RestCloudFileSystem::replacement_name`]）。
const REPLACING_SUFFIX: &str = ".nextfiler-replacing";

/// [`ProgressInfo`] を組み立てて進捗コールバックへ渡す（件数ベース、バイトは 0）。
///
/// `processed` は**宛先で処理し終えた項目の走行合計**で、呼び出し側が数える（#1844）。
/// 「何件目か」を渡して中で `+ 1` しないのは、階層再現コピー
/// （[`RestCloudFileSystem::copy_tree`]）がトップレベル 1 件の中で複数の項目を作るため——
/// ここで `index + 1` に固定すると、フォルダー 1 個のコピーが最後まで `processed_items == 0` の
/// ままになり、**進捗ダイアログが最後まで現れない**（表示の条件が
/// `processed_items > 0 || total_bytes > 0` で、サーバーサイド転送にはバイトが無い）。
fn emit_progress(
    callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    name: &str,
    processed: usize,
    total: usize,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items: total,
            processed_items: processed,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

/// コピー中の進捗の座標（#1844）。
///
/// `total` はトップレベル件数のままで、`processed` は**宛先に作った項目**を数える。階層再現では
/// トップレベル 1 件が器と配下ぶんの複数項目を作るので `processed` が `total` を超えうるが、
/// これはストリーミング経路（`job_manager::copy_one_item` が配下のファイルごとに
/// `processed_items` を進める）が既に採っている数え方と同じ。木の総数を先に知るには配下を
/// 丸ごと 1 度余計に列挙するしかなく、同一アカウント内のコピーで最も高い費用がそれになる。
struct CopyProgress<'a> {
    callback: Option<&'a (dyn Fn(ProgressInfo) + Send + Sync)>,
    processed: usize,
    total: usize,
}

/// コピー 1 操作ぶんの文脈（#1844）。
///
/// 階層再現は木の深さぶん再帰するので、引き回す物を**1 つにまとめて再帰の呼び出しを短く保つ**。
struct CopyCtx<'a> {
    /// 1 操作につき 1 回だけ取ったトークンを使い回す HTTP コンテキスト。
    http: &'a CloudHttp<'a>,
    progress: CopyProgress<'a>,
    cancel: Option<&'a AtomicBool>,
    /// この操作で作った器（[`RestCloudFileSystem::copy_tree`] の終端条件）。
    ///
    /// **トップレベル項目をまたいで積み続ける。** ここに載るのはこの操作が新しく作った実体
    /// だけで、転送が始まる前から在った項目は決して一致しない——つまり「開始時点のスナップ
    /// ショットを運ぶ」という規則が、選択が複数件でもそのまま保たれる。
    reproduced: Vec<PathBuf>,
    /// 作った器の `(実 id, 出所の更新日時)`（#1854）。**親が必ず子より先**に並ぶ
    /// （器を作ってから配下へ降りるため）。
    ///
    /// 積むだけで**ここでは書き戻さない**。書き戻すのは設定
    /// `file_operations.preserve_dir_timestamps` を見るジョブ層で、この値は
    /// [`NativeCopyOutcome::reproduced_dir_times`] としてそこへ渡る。往復は増えない
    /// ——器を作るために元から引いているメタデータと、配下の列挙が返した値をそのまま使う。
    ///
    /// [`NativeCopyOutcome::reproduced_dir_times`]:
    ///     crate::domain::file_system::NativeCopyOutcome::reproduced_dir_times
    dir_times: Vec<(PathBuf, SystemTime)>,
    /// **今降りている経路の祖先**（[`RestCloudFileSystem::copy_tree`] の循環ガード、#1869）。
    ///
    /// [`reproduced`](Self::reproduced) では足りない。あちらに載るのは*この操作が作った*実体
    /// だけで、**元から在る循環**——フォルダー A の中に A を指すショートカットが在る形——は
    /// 1 件も一致しない。フラット id 系は包含関係を持てないので、S3 のように「宛先が出所の
    /// 配下か」を入口で弾くこともできない（#1844）。そこで祖先を控えて、**自分の祖先へ
    /// 降りようとしたら**飛ばす。
    ///
    /// **降り終えたら降ろす**（スタック）。「この操作で一度でも降りた場所」を積みっぱなしに
    /// すると、循環でない枝まで飛ばす——A の下に Z（さらに下に Y）と Z へのショートカットが
    /// 在るとき、ショートカット側を降りたときに Y が既に載っていて**中身が丸ごと欠ける**。
    /// 飛ばした結果は「コピーされなかった」だけで**エラーにならない**ので、静かに欠ける。
    ///
    /// 途中で `?` を返す腕は降ろさない。そこから先はこの操作自体が終わる（`copy_all` の
    /// ループも `?` で抜ける）ので、控えが残っていても誰も見ない。
    visited: Vec<PathBuf>,
    /// 実際に送れたトップレベル項目の出所（衝突でスキップした項目は入らない。#1387）。
    /// 途中で `Err` になっても、それまでの分は残して返す。
    server_copied: Vec<PathBuf>,
}

/// [`RestCloudFileSystem::copy_all`] の戻り値。再現した器の `(実 id, 出所の日時)`・実際に送った
/// トップレベル項目の出所・結果。
type CopyAllOutcome = (
    Vec<(PathBuf, SystemTime)>,
    Vec<PathBuf>,
    Result<(), AppError>,
);

impl CopyProgress<'_> {
    /// 1 項目ぶん進めて報告する。
    fn advance(&mut self, name: &str) {
        self.processed += 1;
        emit_progress(self.callback, name, self.processed, self.total);
    }
}

/// 1 件の転送を宛先の同名を見てどう投げるか（[`RestCloudFileSystem::prepare_transfer`] の結論）。
enum TransferPlan {
    /// 転送してよい。`Some(name)` は「両方残す」で決めた別名（#801）。
    Send(Option<String>),
    /// 上書き。まず `temp` の名前で転送し、成功したら
    /// [`commit_replace`](RestCloudFileSystem::commit_replace) で `existing` を消して
    /// 目的の名前へ直す。**この時点では既存にまだ手を触れていない**（#1153）。
    Replace { temp: String, existing: PathBuf },
    /// この項目は飛ばす（`Skip`）。
    Skip,
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl<P: CloudProvider> FileSystem for RestCloudFileSystem<P> {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let items = block_on_async(self.list_all(path))??;
        sink.push_batch(items);
        Ok(())
    }

    /// 共有リンク → 解決済みの正規パス（#1806）。**キャッシュを引くだけで往復しない。**
    ///
    /// 呼ぶのは `SharingUrlResolver`——ナビゲーションの確定点で、UI スレッドから走る。
    /// ここで API を叩くと「上へ」や履歴移動のたびにネットワークが UI を止める（#881 /
    /// #1192）。キャッシュを埋めるのは列挙（[`Self::resolve_sharing_path`]）だけで、一覧に
    /// 失敗したときは埋まらない——そのときは共有リンクのままの値が残るが、`parent()` /
    /// `join()` がそれを不透明な locator として扱うので壊れない（#1796 / #1808）。
    fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
        let url = path.to_string_lossy();
        if !P::is_sharing_url(url.as_ref()) {
            return None;
        }
        self.sharing_url_cache
            .read()
            .ok()
            .and_then(|cache| cache.get(url.as_ref()).map(PathBuf::from))
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// `get_metadata` の失敗を「無い」に畳まない（#2139）。「無い」は各 provider が
    /// `PathNotFound` に写している（Google Drive は `fetch_drive_file` の 404 と `get_metadata`
    /// のごみ箱内 `trashed: true`（#2165）、Dropbox は 409 `path/not_found`、Box は全族 404 の
    /// `item_not_found`）ので、それだけ `Ok(false)`。
    /// トークン取得の失敗・通信断・認証切れは `Err` のまま上げる。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.get_metadata(&http, path).await
        })?)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// **境界パスの綴りは表示名ではない**ので、名前は出せないと表明する（#1791）。
    ///
    /// この基盤が受け取るパスは 2 種類あって、どちらも見せられる形ではない——
    /// フラット ID のクラウド（Google Drive / Box）は `to_fs_path()` が返す**裸の id**、
    /// 階層 URL のクラウド（Dropbox）は各セグメントが**パーセントエンコード済み**の URL。
    /// トレイトの既定実装（`Path::file_name()`）はどちらもそのまま返してしまい、タブに
    /// `%E6%97%A5%E6%9C%AC%E8%AA%9E` や `0` が出る。
    ///
    /// 実名を持っているのはドメイン側で、`VirtualPath::file_name()` が id チェーンの
    /// 表示名も復号済みセグメントも既に返せる。`None` を返して**呼び出し元をそちらへ
    /// 落とす**のが、この基盤に乗る全サービス（＝これから増えるものも含む）を一度に
    /// 塞ぐ形になる。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        None
    }

    /// 名前の同一性規則は provider の宣言をそのまま公開する（#970 / #1153）。衝突検出と
    /// 一意名の解決も同じ宣言を見るので、判定がここと食い違うことはない。
    fn name_equivalence(&self) -> NameEquivalence {
        self.provider.name_equivalence()
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.get_metadata(&http, path).await
        })?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.provider.open_read(&http, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// 本体バイトを持たない項目の変換書き出しに対応する（#1874）。実際に変換するかは項目
    /// ごとに provider の [`CloudProvider::export_plan`] が決め、Dropbox / Box は常に `None`
    /// を返す（＝どの項目もそのまま運ぶ）。
    ///
    /// 能力の宣言を provider ごとに分けないのは、**同じ答えを返す 2 つ目の綴りを作らない**
    /// ため（#1842）。「この FS は変換しうるか」は「この項目の計画は在るか」を全項目について
    /// 集めた答えでしかなく、後者が単一ソースになる。
    fn as_exportable(&self) -> Option<&dyn crate::domain::file_system::ExportableFileSystem> {
        Some(self)
    }

    /// サーバーサイド検索に対応する（#1301）。実際に引き受けるかは provider の
    /// [`CloudProvider::supports_search`] 次第で、偽なら呼び出し元は再帰走査へ落ちる。
    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
        Some(self)
    }

    /// OS シェルで直接実行できない代わりに、ブラウザー経由の外部オープンに対応する（#858）。
    /// 実際に URL を出せるかは provider の [`CloudProvider::browser_url`] 次第で、
    /// 出せない場合は実行時に「開く先が無い」旨が通知される。
    fn as_web_openable(&self) -> Option<&dyn crate::domain::file_system::WebOpenableFileSystem> {
        Some(self)
    }

    fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
        self.provider.resolve_virtual_path(self, path)
    }
}

// ─── WebOpenableFileSystem トレイト実装（#858）────────────────────────────

impl<P: CloudProvider> crate::domain::file_system::WebOpenableFileSystem
    for RestCloudFileSystem<P>
{
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        self.provider.browser_url(self, path)
    }
}

// ─── ExportableFileSystem トレイト実装（#1874）────────────────────────────

impl<P: CloudProvider> ExportableFileSystem for RestCloudFileSystem<P> {
    /// 往復を伴わない純粋な写像。トークンも取らない——`export_plan` は
    /// `copy_one_item` がファイル 1 件ごとに呼ぶので、ここで認証を触ると**変換の対象で
    /// ないファイルにも**その分の待ちが乗る。
    fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
        self.provider.export_plan(name, subkind)
    }

    fn open_export(
        &self,
        path: &Path,
        plan: &ExportPlan,
    ) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.provider.open_export(&http, path, plan)
    }
}

// ─── SearchableFileSystem トレイト実装（#1301）────────────────────────────

impl<P: CloudProvider> SearchableFileSystem for RestCloudFileSystem<P> {
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        // 空フォルダー条件（#941）は配下の再帰的な構成を見ないと決まらず、どのサービスの
        // 検索 API でも表現できない。provider の宣言以前にここで落とす。
        !query.empty_folders && self.provider.supports_search(base, query)
    }

    /// ページを 1 つ取るたびに `sink` へ流し、キャンセルを見る。
    ///
    /// 全ページを溜めてから返す [`list_all`](RestCloudFileSystem::list_all) と違うのは、検索が
    /// 「いつ終わるか分からない長い列挙」だから。逐次表示とページ境界でのキャンセルは
    /// 再帰走査（#652）が既に持っている性質で、サーバーサイドへ移して失うわけにはいかない。
    ///
    /// ページごとに `block_on_async` を回すのは、`ListingSink` が `Send` ではなく非同期
    /// ブロックへ持ち込めないため。トークンもページごとに取り直すが、`get_token()` は
    /// キャッシュ済みトークンを返すだけなので往復は増えない。
    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let mut cursor: Option<String> = None;
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(AppError::OperationCancelled);
            }
            let (items, next) = block_on_async(async {
                let token = self.get_token()?;
                let http = self.http(&token);
                self.provider.search_page(&http, base, query, cursor).await
            })??;

            if !items.is_empty() {
                sink.push_batch(items);
            }
            match next {
                Some(c) => cursor = Some(c),
                None => return Ok(()),
            }
        }
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl<P: CloudProvider> WritableFileSystem for RestCloudFileSystem<P> {
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.create_dir(&http, parent_path, name).await
        })?
    }

    fn requires_create_before_write(&self) -> bool {
        self.provider.requires_create_before_write()
    }

    fn supports_exclusive_create(&self) -> bool {
        self.provider.supports_exclusive_create()
    }

    fn resolve_existing(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        self.provider.resolve_existing(self, dir, name)
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider
                .create_file(&http, parent_path, base_name)
                .await
        })?
    }

    /// 改名しても更新日時は動かさない（#1845）。
    ///
    /// ローカル・SFTP・FTP・WebDAV の改名は更新日時を変えないのに、名前を載せた要求を更新と
    /// みなす FS がある（実測 2026-08-23: Google Drive）。**同じ F2 の結果が FS によって割れる**
    /// のを、現在値を先に採って同じ要求へ載せることで揃える。
    ///
    /// 往復が 1 回増えるのは [`CloudProvider::timestamp_change_support`] が `None` 以外の
    /// provider だけ（判定は [`rename_modified`](Self::rename_modified) の 1 本）。
    /// 現在値が読めなくても改名そのものは通す——名前を変えられないほうが利用者の損が大きい。
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            let modified = self.rename_modified(&http, target).await;
            self.provider
                .rename(&http, target, new_name, modified)
                .await
        })?
    }

    /// 恒久削除の可否は provider の削除 API 次第（#862）。宣言は provider へ委譲する。
    fn supports_permanent_delete(&self) -> bool {
        self.provider.deletes_permanently()
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // 復元の鍵を返せるのは `trashes_restorably` の provider だけ（鍵は元パスと別物になりうる）。
        // それ以外は空 Vec を返す（Undo 対象外）。
        let (outcome, result) =
            self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token);
        result.map(|()| outcome.trashed)
    }

    /// 失敗しても消せた分の実績を返す（#1764）。復元の材料（ごみ箱内パス）を持てるのは
    /// `trashes_restorably` の provider だけ（#2712。鍵は元パスと別物になりうる）。
    /// それ以外は「消えたか」の印だけ——それでも要るのは、サーバー側ごみ箱へ移った実体が
    /// 履歴から落ちると直後の `Z` が一つ前の無関係な操作を取り消すから。
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        match block_on_async(self.delete_all(
            paths,
            names,
            false,
            progress_callback,
            cancellation_token,
        )) {
            // ランタイムを起こせなかった＝1 件も消していない。
            Err(e) => (DeleteOutcome::none(), Err(e)),
            Ok((deleted, keys, result)) => {
                // 消せた全項目が鍵を持つときだけ材料を載せる。1 件でも鍵が無ければ、その削除全体を
                // 戻せない記録にする——一部だけ材料を載せると `undo_controller::build_delete_record`
                // が鍵の無い項目を記録から落とし、戻せない項目が履歴から黙って消えるため。
                let all_keyed = self.provider.trashes_restorably()
                    && keys.len() == deleted.len()
                    && keys.iter().all(Option::is_some);
                let outcome = if all_keyed {
                    let trashed = deleted
                        .iter()
                        .zip(keys)
                        .filter_map(|(p, key)| {
                            key.map(|trash| TrashedItem {
                                src: p.clone(),
                                trash,
                            })
                        })
                        .collect();
                    DeleteOutcome::from_progress(paths, deleted, false, trashed, &result)
                } else {
                    DeleteOutcome::without_material(paths, deleted, false, &result)
                };
                (outcome, result)
            }
        }
    }

    /// `delete_all` を `permanent = true` で直接呼ぶ（#1764 / #2712）。
    ///
    /// 既定実装は非 partial 版へ委譲するため**部分実績を落とす**——`Shift+Delete` で途中まで
    /// 消えたことが履歴に載らず、直後の `Z` が一つ前の無関係な操作を取り消す。
    /// `delete_items_partial` へ委譲してはいけない（ごみ箱送りの provider では trash に化ける）。
    /// 恒久削除を宣言できているかの門は既定と同じくここで通す。
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if !self.supports_permanent_delete() {
            return (
                DeleteOutcome::none(),
                Err(crate::domain::file_system::unsupported_permanent_delete_err()),
            );
        }
        match block_on_async(self.delete_all(
            paths,
            names,
            true,
            progress_callback,
            cancellation_token,
        )) {
            Err(e) => (DeleteOutcome::none(), Err(e)),
            Ok((deleted, _keys, result)) => (
                DeleteOutcome::without_material(paths, deleted, false, &result),
                result,
            ),
        }
    }

    /// 既定は `delete_items` へ委譲するため、ごみ箱送りの provider では trash に化ける。
    /// [`Self::delete_items_permanently_partial`] の結果を返す（#2712）。
    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.delete_items_permanently_partial(
            paths,
            names,
            owner,
            progress_callback,
            cancellation_token,
        )
        .1
    }

    fn supports_trash_restore(&self) -> bool {
        self.provider.trashes_restorably()
    }

    /// 各項目を `untrash_one` で戻す。失敗しても残りを続け、最初の失敗を返す（#2712）。
    fn restore_trashed(
        &self,
        items: &[TrashedItem],
        names: Option<&[String]>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        let run = async {
            let token = self.get_token()?;
            let http = self.http(&token);
            let total = items.len();
            let mut outcome = TrashRestoreOutcome::default();
            let mut first_err: Option<AppError> = None;
            for (i, item) in items.iter().enumerate() {
                if Self::is_cancelled(cancellation_token) {
                    first_err.get_or_insert(AppError::OperationCancelled);
                    break;
                }
                // 実績は鍵（`trash`）で返す。履歴の照合が鍵で行われるため。
                match self
                    .provider
                    .untrash_one(&http, &item.src, &item.trash, cancellation_token)
                    .await
                {
                    Ok(()) => outcome.restored.push(item.trash.clone()),
                    // ごみ箱からも無い項目は「もう戻せない」と確定する（履歴を塞がない。#2712）。
                    Err(e @ AppError::PathNotFound(_)) => {
                        outcome.gone.push(item.trash.clone());
                        first_err.get_or_insert(e);
                    }
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
                // 表示名の既定は元パスから引く（鍵は ID 形式のことがある）。
                let name = self.provider.item_name(&item.src, names, i);
                emit_progress(progress_callback, &name, i + 1, total);
            }
            Ok::<_, AppError>((outcome, first_err))
        };
        match block_on_async(run) {
            Err(e) | Ok(Err(e)) => (TrashRestoreOutcome::default(), Err(e)),
            Ok(Ok((outcome, first_err))) => (outcome, first_err.map_or(Ok(()), Err)),
        }
    }

    /// 同一アカウント内のサーバーサイドコピー。`conflict` の扱いは
    /// [`prepare_transfer`](RestCloudFileSystem::prepare_transfer) を参照（#1153）。
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        // クラウドは実宛先を捕捉できないため空 Vec を返す（Undo 対象外）。再現した器の日時
        // （#1854）もここでは捨てる——ジョブ層が呼ぶのは
        // [`copy_items_partial`](Self::copy_items_partial) のほうで、そちらが実体。
        block_on_async(self.copy_all(
            srcs,
            names,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
        ))?
        .2
        .map(|()| Vec::new())
    }

    /// 失敗しても再現した器の日時を返す（#1854）。ジョブ層はこちらを呼ぶ。
    ///
    /// `dests` は空のまま——実宛先を捕捉できないのは非 partial 版と同じで、これは Undo の材料
    /// （#560）であって日時の書き戻しとは別の話。**片方が空でももう片方は返せる**。
    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        match block_on_async(self.copy_all(
            srcs,
            names,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
        )) {
            // ランタイムを起こせなかった＝1 件も運んでいない。
            Err(e) => (NativeCopyOutcome::default(), Err(e)),
            Ok((reproduced_dir_times, server_copied, result)) => (
                NativeCopyOutcome {
                    dests: Vec::new(),
                    reproduced_dir_times,
                    // サーバーサイド転送は項目ごとの顛末を返さない（#1904）。空は
                    // 「全部運べた」ではなく「取れなかった」——`copy_all` の `Err` が
                    // 何が起きたかを語る唯一の口で、そこを一覧が肩代わりすることはない。
                    unfinished: Vec::new(),
                    // サーバー内コピーはファイル単位の着地を名指せない（#1387）。
                    verify_pairs: None,
                    // 実際に送った項目だけ（スキップした項目は入らない）。
                    server_copied: Some(server_copied),
                },
                result,
            ),
        }
    }

    /// 同一アカウント内のサーバーサイド移動。衝突解決は copy と同じ（#1153）。
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        // クラウドは実宛先を捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(self.move_all(
            srcs,
            names,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
        ))?
        .map(|()| Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let parent = self.provider.duplicate_parent(src, dest_dir);
        let outcome = block_on_async(async {
            let token = match self.get_token() {
                Ok(t) => t,
                Err(e) => return (None, Err(e)),
            };
            let http = self.http(&token);
            // 複製もコピーと同じく新しいオブジェクトを作る（#1835）。ローカルの複製は
            // シェル転送が更新日時を保つので、揃えないと同じ「複製」が FS によって割れる。
            //
            // **`copy_all` と同じ `copy_item` を通す**（#1844）。ここだけ `copy_one` を直に
            // 呼んでいると、フォルダーを受け付けない provider でコピーは直ったのに複製だけ
            // 落ちる——`copy_one` にフォルダーが渡る経路は「コピー」「上書きの一時名」
            // 「複製」の 3 つで、動詞で数えると 2 つに見える。
            //
            // 進捗の器は捨てる（`duplicate_item` にコールバックが無い）。複製は 1 件の生成で、
            // 件数の進捗は呼び出し元の `DuplicateJob` が項目ごとに出している。
            // 中止の旗は `copy_item` の再帰へ渡す（#2066）——フォルダーの階層再現は子の間で
            // 止まれる。
            let mut ctx = CopyCtx {
                http: &http,
                progress: CopyProgress {
                    callback: None,
                    processed: 0,
                    total: 1,
                },
                cancel: cancellation_token,
                reproduced: Vec::new(),
                // 複製は `preserve_dir_timestamps`（#1486）の対象外——採っても渡す先が無い。
                dir_times: Vec::new(),
                visited: Vec::new(),
                server_copied: Vec::new(),
            };
            let res = self
                .copy_item(&mut ctx, src, parent, Some(new_name), new_name)
                .await
                .map(|_| ());
            // 器（フォルダー）は `copy_tree` が実 id を `reproduced` の先頭へ積む（親は必ず
            // 子より先に並ぶ）ので、それを合流点にする。`copy_one`（ファイル）は id を返さない
            // ので、成功したときだけ合成パスで代える（従来と同じ。合成パスはフラット ID の FS
            // では `exists` で解決できない——`resolve_existing` の doc——が、複製の Undo は
            // ごみ箱送りなのでローカル限定で、クラウドの記録は履歴の順序を守る印にしかならない）。
            // 中止・失敗で器も無ければ何も作っていない（#2066 PR#2067 レビュー P1）。
            let made = ctx.reproduced.first().cloned().or_else(|| {
                res.is_ok()
                    .then(|| crate::domain::fs_boundary_path::join_child(parent, new_name))
            });
            (made, res)
        });
        match outcome {
            Ok((made, res)) => (made, res),
            Err(e) => (None, Err(e)),
        }
    }

    /// 更新日時だけを書き換える（`created` / `accessed` は握り潰す）。
    ///
    /// 受け付けるかは provider 側の宣言で決まる（[`Self::timestamp_change_support`]）。宣言が
    /// `None` の provider では [`CloudProvider::update_modified_time`] の既定が
    /// [`AppError::Unsupported`] を返すため、呼び出し口の門番
    /// （`apply_timestamp_change` / `transfer_timestamps::dest_accepts_timestamps`）を抜けて
    /// 届いても**黙って成功したことにはならない**（#1846。接続型で #1828 が採ったのと同じ形）。
    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        if let Some(mtime) = modified {
            block_on_async(async {
                let token = self.get_token()?;
                let http = self.http(&token);
                self.provider.update_modified_time(&http, path, mtime).await
            })??;
        }
        Ok(())
    }

    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.provider.set_attributes(path, attributes)
    }

    fn remove_empty_dir(&self, path: &Path) -> Result<EmptyDirRemoval, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.remove_empty_dir(&http, path).await
        })?
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // provider 固有（GD と Box が ModifiedOnly、Dropbox は None。#939 / #1846 / #1847）。
        self.provider.timestamp_change_support()
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.provider.open_write(
            &http,
            path,
            size_hint,
            progress_callback,
            cancellation_token,
        )
    }
}

/// `finalize_listing` などで使う共通ソート: フォルダー優先、次に名前順（大文字小文字区別）。
pub fn sort_folders_first(items: &mut [FileItem]) {
    items.sort_by(|a, b| {
        let a_dir = a.file_type == FileType::Directory;
        let b_dir = b.file_type == FileType::Directory;
        b_dir.cmp(&a_dir).then_with(|| a.name.cmp(&b.name))
    });
}

#[cfg(test)]
mod trash_key_tests;
