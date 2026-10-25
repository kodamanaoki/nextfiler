use crate::domain::archive_provider::is_archive_extension;
use std::path::{Path, PathBuf};

mod display;
mod location_key;
mod metadata_condition;
mod ops;
mod parser;
mod remote_scheme;
mod search_query;
mod unc;
mod url_normalizer;
mod wsl;

pub use display::{VirtualPathDisplay, encode_segment};
pub use location_key::{location_match_key, same_location};
pub use metadata_condition::{
    CountFilter, MetadataConditions, MetadataMatcher, TakenFilter, TakenPeriod,
};
pub use ops::VirtualPathOps;
pub use remote_scheme::{
    REMOTE_SCHEMES, RemoteFamily, RemoteScheme, find_remote_scheme, remote_scheme_name,
};
// `FileTypeGroup` の定義は domain 直下（#865 で描画側と共用するため引き上げた）。検索の
// `type=` フィルターと同じ名前空間から引けるよう、ここから再エクスポートし続ける。
pub use crate::domain::file_type_group::FileTypeGroup;
pub use search_query::{
    FileAttribute, RootError, SearchMatcher, SearchQuery, SizeFilter, TypeFilter, format_date,
};
pub use url_normalizer::{
    is_pseudo_root_path, normalize_path_buf, trim_url_body_trailing_slashes, url_scheme,
};
// FS 境界パスの連結・分解（`domain::fs_boundary_path`）にもクエリの割り方を配る（#1804）。
pub use unc::{NETWORK_SHELL_PARSING_NAME, unc_server_root, unc_share_parts, unc_share_root};
pub(crate) use url_normalizer::split_https_url_query;
pub use wsl::{WSL_UNC_PREFIX, WSL_UNC_PREFIX_LEGACY, is_wsl_distro_root, wsl_distro_name};

/// `archive://` スキームの接頭辞。`!/` を階層境界として解釈する
/// [`parser`] と、その境界を壊さずに末尾スラッシュを削る
/// [`url_normalizer::trim_url_body_trailing_slashes`] が**必ず同じスキームを見る**ための
/// 単一定義。片方だけが `archive://` と判定すると、境界の `/` を残したまま別スキームとして
/// 解析される（あるいはその逆）ため、この 2 者は必ずここを共有する。
const ARCHIVE_URL_PREFIX: &str = "archive://";

/// タグ（#1318）のスキーム接頭辞。**この 1 つの綴りが 2 つのものを表す**:
///
/// - `tag://` そのもの … ツリーの「タグ」セクション見出し（`Physical` の疑似ルート）。
///   [`TAG_ROOT_PATH`](crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH) が
///   この定数をそのまま使う。
/// - `tag://{id}` … そのタグの横断集約ロケーション（[`VirtualPath::TagQuery`]）。
///
/// 見出しと集約で別々の綴りを持たせない（`tags://` と `tag://` のような対）のは、
/// 「見出しの子＝集約」という関係が URL の形からそのまま読めるようにするため。分けると、
/// 判定・生成・ドキュメントのすべてで 2 つの綴りの対応表を持つことになる。
pub const TAG_URL_PREFIX: &str = "tag://";

/// 「デバイス」セクション見出し（`devices://`, #1401）の疑似パス。`Physical` の疑似ルートで、
/// 子は WPD デバイス（[`VirtualPath::Wpd`]）。[`VirtualPath::Wpd`] のルートの親でもあるので
/// domain に置く（infrastructure の `DEVICES_ROOT_PATH` がこの定数をそのまま使う）。
pub const DEVICES_URL_PREFIX: &str = "devices://";

/// Dropbox Web のホスト部。[`DROPBOX_HOME_URL`] の前半で、両者の関係は
/// `dropbox_home_url_is_the_host_plus_home` が縛る（片方だけを書き換えると、ホストのみの URL を
/// ルートへ潰す判定が別のホストを見る）。
pub(crate) const DROPBOX_HOST_URL: &str = "https://www.dropbox.com";

/// Dropbox のルート（アカウント直下）を表す Web URL。
///
/// **Dropbox でブラウズできる場所は、この綴りとその配下だけ**（#1800）。入口の判定
/// （`parser`）・ルート判定と親子の組み立て（`ops`）・API パスへの変換
/// （[`url_to_api_path`](crate::infrastructure::dropbox_filesystem::models::url_to_api_path)）が
/// **同じ 1 つの綴り**を見るための単一定義。ここが割れると、入口が受けた場所を FS が
/// 剥がせず——あるいはその逆に——**表示している場所と中身が食い違う**。
pub const DROPBOX_HOME_URL: &str = "https://www.dropbox.com/home";

/// ごみ箱（Recycle Bin）シェル名前空間のパース名（`CLSID_RecycleBin`）。
///
/// ツリーのごみ箱ノード（`main_window_initializer`）・シェル API へ渡す解析名
/// （`local_filesystem::shell_action`）・「いまごみ箱を開いているか」の判定
/// （[`VirtualPath::is_recycle_bin`]）が**同じ 1 つの文字列**を見るための単一定義。
/// 以前は 3 箇所に GUID リテラルが散っていた（#1326）。
///
/// # ごみ箱の解析名はこの 1 形だけ（#1604 の実測, 2026-08-13）
///
/// 配下の形（`::{645FF040-…}\<名前>`）は**カレントになりえない**。
///
/// - **シェルが解決しない。** `SHCreateItemFromParsingName`（アプリが列挙・存在確認に使う API）
///   がこの形に `E_FAIL` を返す（ごみ箱に実在する `$R…` 名を渡しても同じ）。
///   `Shell.Application.NameSpace` でも `null`。**この 1 点で十分**——どこかが文字列として
///   組み立てたとしても、列挙が `PathNotFound` で落ちるのでカレントにはならない。
/// - **一覧から降りる経路でも組み立てられない。** ごみ箱を列挙して得る子の解析名は
///   `C:\$Recycle.Bin\{SID}\$R…`＝**絶対パス**（`SIGDN_DESKTOPABSOLUTEPARSING`, #1564）なので、
///   [`child_for_listing_item`](VirtualPath::child_for_listing_item) が作るのは
///   [`Physical`](VirtualPath::Physical)。`item_location.rs` の `join` 経路は
///   `is_shell()` で早期 return するため通らない。
///
/// ただし `current.join(name)` を直接呼ぶ経路——**アドレス欄への相対名の直打ち**
/// （`keyboard::navigation` が相対入力をカレントへ連結する）——はこの形の文字列を
/// **組み立てる**。到達先が無い以上どちらにせよ開けないので、
/// [`is_recycle_bin_internal`](VirtualPath::is_recycle_bin_internal) が
/// `Physical` の内部表現と同じ結論（ごみ箱の項目は開かない, #1672）へ合流させる。
///
/// この前提は `shell_filesystem.rs` の `the_shell_does_not_resolve_a_path_below_the_bin` が
/// 実 API で等式に固定してある。**落ちたとき**（＝配下形が解決するようになったとき）が、
/// ここと [`VirtualPath::is_recycle_bin`] の判定を見直す合図。
pub const RECYCLE_BIN_PARSING_NAME: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

/// シェルの解析名が**ごみ箱そのもの**か。
///
/// [`VirtualPath::is_recycle_bin`] と比較の中身は同じで、**入力の型と `Search` の扱いが違う**。
/// あちらは [`VirtualPath`] を受けて `search://` の基点まで透過する「文脈」の述語。こちらは
/// FS 境界の生パス文字列しか持たない側（`ShellFileSystem::supports_search` /
/// `RecycleBinSearchBackend`, #1586）のための、**パスの形**を見る述語。
///
/// **検索の基点を引き受けてよいかは必ずこちらで決める。** 透過する側を使うと、解析名でない
/// `search://…` を `SHCreateItemFromParsingName` へ渡すことになる（入れ子の
/// `search://search://shell://…` は手打ちで到達できる）。
///
/// 解析名の GUID は Shell が大文字で返すが、config から復元したパスなど小文字で来る経路も
/// あるので大文字小文字を無視して比較し、末尾の区切りだけの違いはルートとして扱う。
pub fn is_recycle_bin_root_parsing_name(parsing_name: &str) -> bool {
    parsing_name
        .trim_end_matches(['\\', '/'])
        .eq_ignore_ascii_case(RECYCLE_BIN_PARSING_NAME)
}

/// ごみ箱の実体が置かれるボリューム直下のフォルダー名。NTFS / FAT32 のどちらでも同じ綴りで、
/// 大文字小文字だけが環境によって割れる（`$RECYCLE.BIN` を返すボリュームがある）。
const RECYCLE_BIN_DIR_NAME: &str = "$Recycle.Bin";

/// 物理パスが**ごみ箱の内部表現**を指しているか（#1672）。
///
/// ごみ箱を列挙して得る子の解析名は `C:\$Recycle.Bin\{SID}\$R…` という絶対パスで
/// （`SIGDN_DESKTOPABSOLUTEPARSING`, #1564）、これは「削除された項目の置き場所」であって
/// 利用者に見せる場所ではない。ごみ箱フォルダーそのもの（`C:\$Recycle.Bin`）も、その下の
/// 任意の深さも同じ 1 つの規則で真になる。
///
/// # 真になるのは**ローカルドライブのルート直下**だけ
///
/// `$Recycle.Bin` は**一般のディレクトリ名として作成できる**ので、判定を緩めるほど利用者の
/// フォルダーを巻き込む。ここが引き受けるのは #1564 で実測した 1 形——ごみ箱の列挙が返す
/// `SIGDN_DESKTOPABSOLUTEPARSING` は必ずローカルドライブの絶対パスなので、次の 3 つを順に
/// 満たすものだけを真にする（PR#1685 レビュー P2）:
///
/// 1. 先頭が**ドライブの [`Prefix`](std::path::Prefix)**（`C:` / verbatim の `\\?\C:`）。
///    **UNC は対象外**——`\\server\share\$Recycle.Bin` は共有のルートに利用者が作れる普通の
///    ディレクトリで、ごみ箱の列挙からこの形は出てこない。
/// 2. 続く [`RootDir`](std::path::Component::RootDir)。ドライブ相対（`C:$Recycle.Bin`）や
///    相対パスは「ルート直下」だと言えないので偽。
/// 3. その次の構成要素が `$Recycle.Bin`。`C:\work\$Recycle.Bin\notes.txt` は偽。
///
/// 前方一致でなく**構成要素**で見るのは、`C:\$Recycle.Bin.bak` のような普通の名前を
/// 巻き込まないため。大文字小文字はボリュームによって割れる（FAT32 は `$RECYCLE.BIN`）。
pub fn is_recycle_bin_internal_path(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};

    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return false;
    }
    if !matches!(components.next(), Some(Component::RootDir)) {
        return false;
    }
    matches!(
        components.next(),
        Some(Component::Normal(name))
            if name.to_string_lossy().eq_ignore_ascii_case(RECYCLE_BIN_DIR_NAME)
    )
}

/// シェルの解析名が**ごみ箱の配下**か（ルート自身は偽）。
///
/// [`RECYCLE_BIN_PARSING_NAME`] のとおりこの形はシェルが解決しないが、
/// `current.join(name)` で組み立てる経路（アドレス欄へ相対名を直打ちしたとき）が実際に
/// 作る。解決できずに `PathNotFound` のモーダルへ落ちるのを、ごみ箱の項目としての扱いへ
/// 合流させるために見る。
fn is_below_recycle_bin_parsing_name(parsing_name: &str) -> bool {
    if is_recycle_bin_root_parsing_name(parsing_name) {
        return false;
    }
    let Some(head) = parsing_name.get(..RECYCLE_BIN_PARSING_NAME.len()) else {
        return false;
    };
    head.eq_ignore_ascii_case(RECYCLE_BIN_PARSING_NAME)
        && parsing_name[RECYCLE_BIN_PARSING_NAME.len()..].starts_with(['\\', '/'])
}

/// 仮想パスを表す列挙型
/// 物理ファイルシステムのパスと、圧縮ファイル内のパスを統一的に扱う
#[derive(Debug, Clone)]
pub enum VirtualPath {
    /// 通常の物理ファイルシステム上のパス
    Physical(PathBuf),
    /// 圧縮ファイル内のパス
    /// archive_path: この圧縮ファイル自身の場所。物理パス(`Physical`)または
    ///   ネストした別アーカイブ(`Archive`)を指す（多段ネスト対応）。
    /// internal_path: 圧縮ファイル内の相対パス
    Archive {
        archive_path: Box<VirtualPath>,
        internal_path: PathBuf,
    },
    /// シェルネームスペース（仮想フォルダー）
    Shell(String),
    /// SharePoint Online のパス
    /// url は RFC 3986 準拠のパーセントエンコード済み https:// URL
    /// 例: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
    SharePoint { url: String },
    /// OneDrive のパス（Consumer / Business 共通、デコード済み）
    /// Consumer 例: "https://onedrive.live.com/Documents/folder"
    /// （ドライブルートは "https://onedrive.live.com"。`Documents` は直下の普通のフォルダー, #2790）
    /// Business 例: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
    OneDrive { url: String },
    /// Google Drive のパス（ルートからの file_id + 表示名のチェーン）
    /// ルート例: GoogleDrive { segments: vec![("root".into(), "Google Drive".into())] }
    /// フォルダー例: GoogleDrive { segments: vec![
    ///     ("root".into(), "Google Drive".into()),
    ///     ("abc123".into(), "フォルダー1".into()),
    /// ]}
    GoogleDrive { segments: Vec<(String, String)> },
    /// Dropbox のパス（Dropbox Web URL 形式）
    /// ルート例: "https://www.dropbox.com/home"
    /// フォルダー例: "https://www.dropbox.com/home/Work/Projects"
    Dropbox { url: String },
    /// Box のパス（ルートからの folder_id/file_id + 表示名のチェーン）。
    /// Google Drive と同じ ID ベース方式。ルートフォルダーの ID は `"0"`。
    /// ルート例: Box { segments: vec![("0".into(), "Box".into())] }
    /// フォルダー例: Box { segments: vec![
    ///     ("0".into(), "Box".into()),
    ///     ("12345".into(), "フォルダー1".into()),
    /// ]}
    Box { segments: Vec<(String, String)> },
    /// pCloud のパス（ルートからの folder_id/file_id + 表示名のチェーン、#2534）。
    /// Google Drive / Box と同じ ID ベース方式だが、**id は種別の接頭辞込み**
    /// （フォルダー `d<folderid>`、ファイル `f<fileid>`）。ID だけで種別が判る。
    /// ルート例: PCloud { segments: vec![("d0".into(), "pCloud".into())] }
    /// フォルダー例: PCloud { segments: vec![
    ///     ("d0".into(), "pCloud".into()),
    ///     ("d12345".into(), "フォルダー1".into()),
    /// ]}
    PCloud { segments: Vec<(String, String)> },
    /// SFTP サーバー上のパス（#539）。
    /// host / port / user はサーバー identity、path はサーバー上の絶対パス
    /// （`/` 区切り、ルートは `/`）。正規 URL は `sftp://user@host:port/path`。
    /// 認証情報（パスワード / 秘密鍵パスフレーズ）は URL に含めず、接続リポジトリ
    /// （DPAPI 暗号化）が保持する。
    /// 例: Sftp { host: "example.com".into(), port: 22, user: "alice".into(),
    ///           path: "/home/alice/docs".into() }
    Sftp {
        host: String,
        port: u16,
        user: String,
        path: String,
    },
    /// FTP / FTPS サーバー上のパス（#871）。
    /// host / port / user はサーバー identity、path はサーバー上の絶対パス
    /// （`/` 区切り、ルートは `/`）。`secure` が真なら Explicit FTPS（`ftps://`）、偽なら
    /// 平文 FTP（`ftp://`）。正規 URL は `ftp://user@host:port/path` /
    /// `ftps://user@host:port/path`。認証情報（パスワード）は URL に含めず、接続リポジトリ
    /// （DPAPI 暗号化）が保持する。FTPS のサーバー証明書は指紋 TOFU
    /// （`infrastructure::cert_tofu`）で検証する。SFTP（#539、SSH ベース）とは別プロトコル。
    /// 例: Ftp { host: "example.com".into(), port: 21, user: "alice".into(),
    ///          path: "/home/alice".into(), secure: true }
    Ftp {
        host: String,
        port: u16,
        user: String,
        path: String,
        secure: bool,
    },
    /// WebDAV サーバー上のパス（#870）。
    /// host / port / user はサーバー identity、path はサーバー上の絶対パス
    /// （`/` 区切り、ルートは `/`）。`secure` が真なら HTTPS（`davs://`）、偽なら
    /// 平文 HTTP（`webdav://`）。正規 URL は `davs://user@host:port/path` /
    /// `webdav://user@host:port/path`。認証情報（パスワード）は URL に含めず、接続リポジトリ
    /// （DPAPI 暗号化）が保持する。`davs://` のサーバー証明書は指紋 TOFU
    /// （`infrastructure::cert_tofu`）で検証するため、自己署名証明書の NAS にも接続できる。
    ///
    /// Nextcloud/ownCloud のようにベース URL が `/remote.php/dav/files/USER` の階層下にある
    /// 場合も、その絶対パスをそのまま `path` に持つ（FTP/SFTP と同じ「サーバー上の絶対パス」
    /// モデル）。
    /// 例: WebDav { host: "cloud.example.com".into(), port: 443, user: "alice".into(),
    ///             path: "/remote.php/dav/files/alice".into(), secure: true }
    WebDav {
        host: String,
        port: u16,
        user: String,
        path: String,
        secure: bool,
    },
    /// Amazon S3 / S3 互換ストレージ上のパス（#407）。
    ///
    /// host / port はエンドポイント identity（AWS なら `s3.ap-northeast-1.amazonaws.com`、
    /// Cloudflare R2 なら `{account}.r2.cloudflarestorage.com`、MinIO なら `localhost:9000`）、
    /// `user` はアクセスキー ID（非秘匿の識別子。同じエンドポイントを別アカウントで
    /// 使い分けられるよう identity に含める）。
    ///
    /// `path` は **`/バケット名/キー`** 形式で、ルート `/` はバケット一覧を指す。S3 のキー空間は
    /// フラットだが、`ListObjectsV2` の `delimiter=/` が返す `CommonPrefixes` をフォルダーとして
    /// 見せるため、UI からは通常の階層に見える。
    ///
    /// `secure` が真なら HTTPS（`s3://`）、偽なら平文 HTTP（`s3http://`）。**既定の短い
    /// スキーム側を HTTPS に割り当てている**のは、`s3://` が AWS のツール群で実サービス
    /// （常に TLS）を指す綴りとして定着しているため。平文は開発用の MinIO などに限られる
    /// ので、FTP / WebDAV とは逆に長い綴りを平文へ割り当てた。
    ///
    /// シークレットアクセスキーは URL に含めず、接続リポジトリ（DPAPI 暗号化）が保持する。
    ///
    /// 例: S3 { host: "s3.ap-northeast-1.amazonaws.com".into(), port: 443,
    ///          user: "AKIAEXAMPLE".into(), path: "/my-bucket/reports".into(), secure: true }
    S3 {
        host: String,
        port: u16,
        user: String,
        path: String,
        secure: bool,
    },
    /// Seafile（Web API）上のパス（#2537）。
    ///
    /// host / port はサーバーの identity、`user` は**ログイン名（メールアドレス）**。
    /// 同じサーバーを別アカウントで使い分けられるよう identity に含める。
    ///
    /// `path` は **`/<repo_id>/<ライブラリ内パス>`** 形式で、ルート `/` はライブラリ一覧を指す。
    /// ライブラリは名前でなく **repo_id（UUID）で識別する**——同名のライブラリが並ぶ
    /// （自分で同名を作れる・共有された物が自分の物と同名になる、実測）ため、名前では
    /// 一意にならない。名前は表示名（`get_display_name`）としてだけ使う。
    ///
    /// `secure` が真なら HTTPS（`seafile://`）、偽なら平文 HTTP（`seafilehttp://`）。
    /// S3 と同じ割り当てで、短い綴りを TLS 側に置いている。
    ///
    /// API トークンは URL に含めず、接続リポジトリ（DPAPI 暗号化）が保持する。
    ///
    /// 例: Seafile { host: "seafile.example.com".into(), port: 443,
    ///               user: "alice@example.com".into(),
    ///               path: "/0f3c…-repo-id/docs".into(), secure: true }
    Seafile {
        host: String,
        port: u16,
        user: String,
        path: String,
        secure: bool,
    },
    /// MEGA（mega.nz）上のパス（#2536）。
    ///
    /// ホストは固定（`mega.nz`）なので持たない。`user` は**ログイン名（メールアドレス。
    /// `MegaConnections::endpoint_profile` と同じ trim + 小文字の正規形）**で、同じ端末で
    /// 複数アカウントを使い分けられるよう identity に含める。
    ///
    /// `path` は**境界パス**で、`/`（Cloud Drive のルート）か `/<h>/<h>/…`（ルート直下から
    /// 順のノードハンドルの連鎖。ハンドルは base64url 8 文字）。MEGA は同じ親に同名のノードが
    /// 並びうるので名前では指せず、**全階層で表示名と区間が別物**（Seafile はルート直下だけ）。
    /// 表示名は FS の `get_display_name` が担う。
    ///
    /// 正規 URL は `mega://<ログイン名>/<h>/<h>`（authority 全体がログイン名で、`@` を含む
    /// メールアドレスをそのまま書く。host:port は無い）。セッションは URL に含めず、接続
    /// リポジトリ（DPAPI 暗号化）が保持する。
    ///
    /// 例: Mega { user: "alice@example.com".into(), path: "/AbCd1234/EfGh5678".into() }
    Mega { user: String, path: String },
    /// WPD（MTP/PTP）デバイス上のパス（#1401）。`wpd://<デバイス名>/<ストレージ>/…`。
    ///
    /// `device` は URL のホスト部＝利用者向けのデバイス名（空白・日本語・` (2)` を含みうる）。
    /// 照合は大文字小文字を無視する。`path` はデバイス内パスで、必ず `/` 始まり・`/` 区切り
    /// （ルートは `/`）。ポートも認証も無いので接続型の `RemoteFamily` には入れない。
    ///
    /// 例: Wpd { device: "Pixel 8".into(), path: "/内部共有ストレージ/DCIM".into() }
    Wpd { device: String, path: String },
    /// 検索結果のロケーション（#482）。
    /// base: 検索対象のルート（検索を開始したフォルダー）
    /// query: 検索条件
    /// 正規 URL 形式: `search://{base の正規 URL}?q={term}`。詳細フィルター（#650 / #800 / #941）を
    /// 指定した場合のみ `&type={種類}` / `&modified_since={YYYY-MM-DD}` / `&content={内容語}` /
    /// `&empty=folders` が続く。base の正規 URL 自身がクエリを持つとき（共有リンク等）のみ
    /// `search://?base={エンコード済み base}&q={term}` 形式になる（#1026）。
    ///
    /// `query` を箱に入れるのは、条件のフィールドが増えるたびに `VirtualPath` 全体が膨らむのを
    /// 止めるため（#1400 で `in:` / `exclude:` を足した時点で 216 バイトになり、`VirtualPath` を
    /// 素で持つ enum が軒並み `large_enum_variant` に掛かった）。パスは至る所で複製されるので、
    /// 検索でないパスが検索条件ぶんの大きさを払わないようにする。
    Search {
        base: Box<VirtualPath>,
        query: Box<SearchQuery>,
    },
    /// タグの横断集約ロケーション（#1318）。`id` は [`TagId`](crate::domain::tag::TagId) の
    /// 文字列（`t1` / `t2` …）。正規 URL 形式は `tag://{id}`。
    ///
    /// このロケーションが並べるのは、そのタグが付いた**あらゆる場所の実体**で、項目ごとに
    /// 出所 FS が違う（ローカルとクラウドが同じ一覧に並ぶ）。したがって「行ける場所」を
    /// 表す通常のパスとは違い、**配下に降りる操作を持たない**——[`join`] は子を完全な
    /// ロケーションとして解釈し、[`parent`] はタグ見出し（`tag://`）を返す。
    ///
    /// `tag://`（id が空）は**このバリアントにならない**。あちらはツリーの「タグ」セクション
    /// 見出しで、`pinned://` と同じ `Physical` の疑似ルートとして扱う（[`from_string`] は
    /// 非空の id のときだけこのバリアントを作る）。1 つのスキームで見出しと集約を兼ねる形に
    /// してあるので、綴りは 1 つしか無い。
    ///
    /// [`join`]: crate::domain::virtual_path::VirtualPathOps::join
    /// [`parent`]: crate::domain::virtual_path::VirtualPathOps::parent
    /// [`from_string`]: VirtualPath::from_string
    TagQuery { id: String },
}

impl PartialEq for VirtualPath {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Physical(a), Self::Physical(b)) => a == b,
            (
                Self::Archive {
                    archive_path: ap1,
                    internal_path: ip1,
                },
                Self::Archive {
                    archive_path: ap2,
                    internal_path: ip2,
                },
            ) => ap1 == ap2 && ip1 == ip2,
            (Self::Shell(a), Self::Shell(b)) => a == b,
            (Self::SharePoint { url: a }, Self::SharePoint { url: b }) => a == b,
            (Self::OneDrive { url: a }, Self::OneDrive { url: b }) => a == b,
            // file_id チェーンのみで比較（表示名は無視）
            (Self::GoogleDrive { segments: a }, Self::GoogleDrive { segments: b }) => {
                a.iter().map(|(id, _)| id).eq(b.iter().map(|(id, _)| id))
            }
            (Self::Dropbox { url: a }, Self::Dropbox { url: b }) => a == b,
            // file_id チェーンのみで比較（表示名は無視）
            (Self::Box { segments: a }, Self::Box { segments: b }) => {
                a.iter().map(|(id, _)| id).eq(b.iter().map(|(id, _)| id))
            }
            // file_id チェーンのみで比較（表示名は無視）
            (Self::PCloud { segments: a }, Self::PCloud { segments: b }) => {
                a.iter().map(|(id, _)| id).eq(b.iter().map(|(id, _)| id))
            }
            (
                Self::Sftp {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                },
                Self::Sftp {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2,
            (
                Self::Ftp {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                    secure: s1,
                },
                Self::Ftp {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                    secure: s2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2 && s1 == s2,
            (
                Self::WebDav {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                    secure: s1,
                },
                Self::WebDav {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                    secure: s2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2 && s1 == s2,
            (
                Self::S3 {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                    secure: s1,
                },
                Self::S3 {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                    secure: s2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2 && s1 == s2,
            (
                Self::Seafile {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                    secure: s1,
                },
                Self::Seafile {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                    secure: s2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2 && s1 == s2,
            // デバイス名は大文字小文字を区別しない（`WpdDevices::resolve` の照合と同じ）。
            (
                Self::Wpd {
                    device: d1,
                    path: p1,
                },
                Self::Wpd {
                    device: d2,
                    path: p2,
                },
            ) => d1.eq_ignore_ascii_case(d2) && p1 == p2,
            (
                Self::Mega {
                    user: u1,
                    path: pa1,
                },
                Self::Mega {
                    user: u2,
                    path: pa2,
                },
            ) => u1 == u2 && pa1 == pa2,
            (
                Self::Search {
                    base: b1,
                    query: q1,
                },
                Self::Search {
                    base: b2,
                    query: q2,
                },
            ) => b1 == b2 && q1 == q2,
            (Self::TagQuery { id: a }, Self::TagQuery { id: b }) => a == b,
            _ => false,
        }
    }
}

impl Eq for VirtualPath {}

impl VirtualPath {
    // ─── コンストラクタ ───────────────────────────────────────────────────

    /// 物理パスから生成
    pub fn from_physical(path: PathBuf) -> Self {
        Self::Physical(path)
    }

    /// 圧縮ファイル内パスを生成（物理アーカイブを前提とした後方互換コンストラクタ）
    pub fn from_archive(archive_path: PathBuf, internal_path: PathBuf) -> Self {
        Self::Archive {
            archive_path: Box::new(Self::Physical(archive_path)),
            internal_path,
        }
    }

    /// 現在のパス `current` 内にあるアーカイブファイル（`item_path`）へ侵入した
    /// `VirtualPath`（そのアーカイブの中身ルート）を返す。
    /// - `current` が `Archive` の場合は `item_path` をアーカイブ内相対パスとして扱い、
    ///   ネスト（アーカイブ内アーカイブ）として構築する。
    /// - それ以外（物理など）は `item_path` を物理パスとして扱う。
    pub fn enter_archive(current: &VirtualPath, item_path: PathBuf) -> Self {
        let archive_file = match current {
            VirtualPath::Archive { archive_path, .. } => VirtualPath::Archive {
                archive_path: archive_path.clone(),
                internal_path: item_path,
            },
            _ => VirtualPath::Physical(item_path),
        };
        Self::Archive {
            archive_path: Box::new(archive_file),
            internal_path: PathBuf::new(),
        }
    }

    /// 物理パスに含まれるアーカイブ成分を解決して構築する（#1199）。
    ///
    /// `C:\work\src.zip\Report.txt` のように**アーカイブファイルの先にコンポーネントが続く**
    /// 形を [`Archive`](Self::Archive) へ組み立てる。一覧から Enter で入る経路は
    /// [`enter_archive`](Self::enter_archive) を通るので `Archive` になるが、argv / IPC のように
    /// 外から来たパスはこの関数を通さないと `Physical` のまま `LocalFileSystem` へ落ち、
    /// アーカイブファイルをディレクトリとして列挙しようとして `ERROR_DIRECTORY_INVALID` で
    /// 失敗する。
    ///
    /// ネスト（アーカイブ内アーカイブ、#526 / #1094）も同じ規則で多段に組み立てる。結果は
    /// `enter_archive` や `archive://` の解析（[`parser`]）が作る形と一致する。
    ///
    /// `is_archive_file` は「その候補が**実体としてアーカイブファイル**か」の判定で、拡張子で
    /// 足切りしたうえで実体を問い合わせる（本番は `FileSystemRouter::is_archive_file`）。
    /// **拡張子だけで決めてはいけない。**
    ///
    /// - 物理側: `foo.zip` という名前の**ディレクトリ**は作れる。誤認すると、今まで開けていた
    ///   場所が開けなくなる。
    /// - アーカイブ内側: ZIP の中に `assets.zip/` という**ディレクトリ**があり得る。一覧経路は
    ///   `entry.is_dir` を拡張子より先に見て `Directory` として扱う（`ArchiveFileSystem`）ので、
    ///   ここで拡張子だけを見ると**一覧では開けるパスが argv からだけ開けなくなる**（PR#1205 レビュー）。
    ///
    /// 末尾コンポーネントがアーカイブの場合（`C:\work\src.zip` 自体を渡した形）は分割しない。
    /// これは「アーカイブファイルという 1 項目」を指しており、親フォルダーを開いてそれを選択する
    /// 従来の扱いが正しい。末尾も「場所」として中へ入りたい入口（アドレスバー）は
    /// [`from_physical_entering_archives`](Self::from_physical_entering_archives) を使う。
    pub fn from_physical_resolving_archives<F>(path: PathBuf, is_archive_file: F) -> Self
    where
        F: Fn(&Self) -> bool,
    {
        Self::resolve_physical_archives(path, is_archive_file, false)
    }

    /// [`from_physical_resolving_archives`](Self::from_physical_resolving_archives) の変種で、
    /// **末尾コンポーネントがアーカイブファイルならその中身ルートへ入る**（#1212）。
    ///
    /// アドレスバーの編集初期値は [`address_bar_path`](Self::address_bar_path) のネイティブ表記
    /// （`C:\work\src.zip` / `C:\work\src.zip\docs`）で、Enter 側はこれを再解釈して「その場所へ
    /// 行く」必要がある。アーカイブのルートを表示中は初期値が**アーカイブファイル自身のパス**に
    /// なるため、末尾を分割対象外とする argv / IPC 向けの規則のままだと `Physical` に残り、
    /// `LocalFileSystem` がファイルをディレクトリとして列挙して `ERROR_DIRECTORY_INVALID` になる。
    ///
    /// 判定規則そのものは共通で、`is_archive_file` が実体を確かめる（`foo.zip` という名前の
    /// ディレクトリは昇格しない）。
    pub fn from_physical_entering_archives<F>(path: PathBuf, is_archive_file: F) -> Self
    where
        F: Fn(&Self) -> bool,
    {
        Self::resolve_physical_archives(path, is_archive_file, true)
    }

    /// [`from_physical_resolving_archives`](Self::from_physical_resolving_archives) /
    /// [`from_physical_entering_archives`](Self::from_physical_entering_archives) の共通本体。
    /// `enter_trailing` は「末尾コンポーネントがアーカイブファイルのとき中身ルートへ入るか」。
    fn resolve_physical_archives<F>(path: PathBuf, is_archive_file: F, enter_trailing: bool) -> Self
    where
        F: Fn(&Self) -> bool,
    {
        let components: Vec<_> = path.components().collect();
        // 最外の物理アーカイブを探す。末尾は `enter_trailing` のときだけ対象。
        let split_candidates = if enter_trailing {
            components.len()
        } else {
            components.len().saturating_sub(1)
        };
        let split = (0..split_candidates).find(|&i| {
            is_archive_extension(&components[i].as_os_str().to_string_lossy())
                && is_archive_file(&Self::Physical(components[..=i].iter().collect()))
        });
        let Some(split) = split else {
            return Self::Physical(path);
        };

        // `archive_file` は「今いるアーカイブファイル自身」を指す VirtualPath、`internal` は
        // その中の相対パス。内側のアーカイブに当たるたびに 1 段深くする。
        let mut archive_file = Self::Physical(components[..=split].iter().collect());
        let mut internal = PathBuf::new();
        let last = components.len() - 1;
        for (i, component) in components.iter().enumerate().skip(split + 1) {
            internal.push(component);
            if (i < last || enter_trailing)
                && is_archive_extension(&component.as_os_str().to_string_lossy())
            {
                // 「アーカイブ拡張子だが実体はディレクトリ」なら昇格せず、内部パスとして積み続ける。
                let nested = Self::Archive {
                    archive_path: Box::new(archive_file.clone()),
                    internal_path: internal.clone(),
                };
                if is_archive_file(&nested) {
                    archive_file = nested;
                    internal = PathBuf::new();
                }
            }
        }
        Self::Archive {
            archive_path: Box::new(archive_file),
            internal_path: internal,
        }
    }

    /// ネストの最外にある物理アーカイブファイルのパスを返す。
    /// `archive_path` チェーンを辿り、最初に到達した `Physical` の `PathBuf` を返す。
    /// アイコン取得など「実体ファイルの場所」が必要な箇所で使う。
    pub fn outermost_physical_path(&self) -> Option<&PathBuf> {
        match self {
            VirtualPath::Physical(p) => Some(p),
            VirtualPath::Archive { archive_path, .. } => archive_path.outermost_physical_path(),
            _ => None,
        }
    }

    /// シェルパスを生成
    pub fn from_shell(parsing_name: String) -> Self {
        Self::Shell(parsing_name)
    }

    // ─── 型チェック ───────────────────────────────────────────────────────

    /// [`Physical`](Self::Physical) バリアントかどうか（#882）。
    ///
    /// **「ローカルの実体パス」とは限らない**。疑似ルート（`drives://` / `pinned://` /
    /// `onedrive-root://` 等）も `Physical` に URL 形の文字列を入れて表される。実体のフォルダーか
    /// どうかは、これに加えて **FS がローカル実体 FS そのものか**を見て判定すること。
    pub fn is_physical(&self) -> bool {
        matches!(self, Self::Physical(_))
    }

    /// 圧縮ファイル内かどうか
    pub fn is_in_archive(&self) -> bool {
        matches!(self, Self::Archive { .. })
    }

    /// Shell関連かどうか
    pub fn is_shell(&self) -> bool {
        matches!(self, Self::Shell(_))
    }

    /// **ごみ箱の文脈にいるか**（#1326 / #1586）。復元・全復元・ごみ箱を空にする、および
    /// 一覧のコンテキストメニューの出し分けは、すべてこの 1 つの述語に乗る。
    ///
    /// 真になるのは 2 つ:
    ///
    /// - ごみ箱（シェル名前空間）**そのもの**（[`is_recycle_bin_root_parsing_name`]）。
    ///   配下は見ない。[`RECYCLE_BIN_PARSING_NAME`] のとおり配下の解析名は存在せず、**ごみ箱の
    ///   中のフォルダーはそもそもカレントになれない**——遷移は
    ///   [`is_recycle_bin_internal`](Self::is_recycle_bin_internal) で止まる（#1672）。
    ///   仮に届いたとしても偽であるべきで、それは復元の実体である `undelete` verb がごみ箱
    ///   **直下**のエントリにしかなく、中身に「元に戻す」を出しても実らないため（#1586）。
    ///   以前は「降りられるから」と配下を含む比較にしていたが、その理由づけは実測で成り立た
    ///   なかった（#1604）し、いまは降りられもしない。
    /// - **ごみ箱を基点にした検索結果**（`search://shell://::{645FF040-…}?q=…`, #1586）。
    ///   検索結果のカレントは [`Search`](Self::Search) なので、ここを透過させないと
    ///   ごみ箱の中を検索して目的の項目を見つけても復元へ到達できない。
    ///
    /// **判定対象は「場所」であって「パスの形」ではない。** 真だからといって
    /// [`to_fs_path`](Self::to_fs_path) がシェルの解析名を返すとは限らない——検索結果では
    /// `search://…` の URL が返る。シェル API へ渡す解析名が要る場面では
    /// [`search_base`](Self::search_base) で基点まで降りること。
    pub fn is_recycle_bin(&self) -> bool {
        match self {
            Self::Shell(s) => is_recycle_bin_root_parsing_name(s),
            Self::Search { base, .. } => base.is_recycle_bin(),
            _ => false,
        }
    }

    /// **ごみ箱の内部表現を指しているか**（#1672）。ごみ箱の項目を開こうとしたときに作られる
    /// パスがこれで、[`is_recycle_bin`](Self::is_recycle_bin)（＝ごみ箱という場所にいるか）とは
    /// **真になる対象が重ならない**——ごみ箱そのものは前者が真・後者が偽で、削除済み項目は逆。
    ///
    /// 真になる形は 2 つある:
    ///
    /// - [`Physical`](Self::Physical) の `C:\$Recycle.Bin\{SID}\$R…`
    ///   （[`is_recycle_bin_internal_path`]）。ごみ箱の一覧・ツリーが持つ子のパスで、そのまま
    ///   開くと `$Recycle.Bin` の内部表現がアドレスバーに出る。リンク切れのシンボリック
    ///   リンクなら列挙が `ERROR_PATH_NOT_FOUND` で落ちてエラーになる。
    /// - [`Shell`](Self::Shell) の `::{645FF040-…}\<名前>`
    ///   （[`is_below_recycle_bin_parsing_name`]）。`current.join(name)` が作る形＝ごみ箱を
    ///   開いた状態でアドレス欄へ相対名を直打ちしたとき。
    ///
    /// [`Search`](Self::Search) と [`Archive`](Self::Archive) は基底へ再帰する。**ごみ箱を基点に
    /// した検索そのもの（`search://shell://::{645FF040-…}?q=…`）は偽**——基底がごみ箱ルートなので
    /// 上の 2 形のどちらでもなく、検索結果を開く導線（#1586）はここで塞がらない。真になるのは
    /// その検索結果の項目を開いたとき（基底が `Physical` の内部表現）。
    ///
    /// **判定対象は「遷移先」であって「いまいる場所」ではない。** ナビゲーションの合流点
    /// （`Navigator::prepare_set_path`）とファイル実行の合流点
    /// （`FileExecuteController::open_file_item`）がこれを見るので、一覧・ツリー・アドレスバー
    /// 直打ち・履歴のどこから来ても同じ結論になる。
    pub fn is_recycle_bin_internal(&self) -> bool {
        match self {
            Self::Physical(p) => is_recycle_bin_internal_path(p),
            Self::Shell(s) => is_below_recycle_bin_parsing_name(s),
            Self::Archive { archive_path, .. } => archive_path.is_recycle_bin_internal(),
            Self::Search { base, .. } => base.is_recycle_bin_internal(),
            _ => false,
        }
    }

    /// SharePoint関連かどうか
    pub fn is_sharepoint(&self) -> bool {
        matches!(self, Self::SharePoint { .. })
    }

    /// OneDrive関連かどうか
    pub fn is_onedrive(&self) -> bool {
        matches!(self, Self::OneDrive { .. })
    }

    /// Google Drive 関連かどうか
    pub fn is_google_drive(&self) -> bool {
        matches!(self, Self::GoogleDrive { .. })
    }

    /// Dropbox 関連かどうか
    pub fn is_dropbox(&self) -> bool {
        matches!(self, Self::Dropbox { .. })
    }

    /// Box 関連かどうか
    pub fn is_box(&self) -> bool {
        matches!(self, Self::Box { .. })
    }

    /// pCloud 関連かどうか
    pub fn is_pcloud(&self) -> bool {
        matches!(self, Self::PCloud { .. })
    }

    /// SFTP（`sftp://`）かどうか
    pub fn is_sftp(&self) -> bool {
        matches!(self, Self::Sftp { .. })
    }

    /// FTP / FTPS（`ftp://` / `ftps://`）かどうか
    pub fn is_ftp(&self) -> bool {
        matches!(self, Self::Ftp { .. })
    }

    /// WebDAV（`webdav://` / `davs://`）かどうか
    pub fn is_webdav(&self) -> bool {
        matches!(self, Self::WebDav { .. })
    }

    /// Amazon S3 / S3 互換（`s3://` / `s3http://`）かどうか
    pub fn is_s3(&self) -> bool {
        matches!(self, Self::S3 { .. })
    }

    /// Seafile（`seafile://` / `seafilehttp://`、#2537）かどうか
    pub fn is_seafile(&self) -> bool {
        matches!(self, Self::Seafile { .. })
    }

    /// MEGA（`mega://`、#2536）かどうか
    pub fn is_mega(&self) -> bool {
        matches!(self, Self::Mega { .. })
    }

    /// WPD デバイス（`wpd://`、#1401）かどうか
    pub fn is_wpd(&self) -> bool {
        matches!(self, Self::Wpd { .. })
    }

    /// 書庫ルート（圧縮ファイル自身）か。`internal_path` が文字列として空か `"."`（`./` は含まない。
    /// `parent()` の Archive 枝が元から見ていた集合と同じ）。
    ///
    /// **書庫 FS の天井**である。`parent()` はここで `archive_path.parent()`＝書庫ファイルが
    /// 置かれた場所（物理フォルダー、ネストなら親書庫内のフォルダー）へ抜け、別の FS の
    /// 管轄に入る（#2174）。`parent()` の Archive 枝はこの述語で判定する（対）。
    ///
    /// `is_root_location()` とは別物: 書庫ルートは親フォルダーの中の 1 項目なので転送でき、
    /// ファイル操作で消える（`is_root_location` は偽のまま）。
    pub fn is_archive_root(&self) -> bool {
        match self {
            Self::Archive { internal_path, .. } => {
                internal_path.as_os_str().is_empty() || internal_path.as_os_str() == "."
            }
            _ => false,
        }
    }

    /// 検索結果ロケーション（`search://`）かどうか
    pub fn is_search(&self) -> bool {
        matches!(self, Self::Search { .. })
    }

    /// タグの横断集約ロケーション（`tag://{id}`）かどうか（#1318）。
    ///
    /// **「タグ」セクション見出し（`tag://`）は含まない。** あちらは `Physical` の疑似ルート
    /// で、判定はセクションレジストリ（`is_section_root`）が持つ。
    pub fn is_tag_query(&self) -> bool {
        matches!(self, Self::TagQuery { .. })
    }

    /// サブフォルダー平坦化表示（`search://…?flatten=1`、#1424）か。メニューのチェック表示と
    /// トグルの向き（入る / 戻る）が同じ判定を引くよう、形の判定をここ 1 本に置く。
    pub fn is_flattened_search(&self) -> bool {
        matches!(self, Self::Search { query, .. } if query.flatten)
    }

    /// **実体を持たない合成ビュー**（`search://` / `tag://{id}`）か（#482 / #1318）。
    ///
    /// どちらも「別の場所にある実体を集めて見せている」ロケーションで、そこ自身に物を
    /// 置く場所が無い。転送・貼り付けの**宛先にできない**判定はこの 1 つを見る。
    ///
    /// 2 つを個別に並べる（`is_search() || is_tag_query()`）形にしないのは、宛先ガードが
    /// 複数あり、片方だけ足した日に「検索へは貼れないのにタグの一覧へは貼れる」という
    /// 食い違いが出るため（#1753 と同じ型）。
    ///
    /// セクション見出し（`pinned://` 等）はここに含めない。あちらは読み取り専用の疑似 FS
    /// として `as_writable()` が `None` を返すので、通常の書き込みガードが受け持つ。
    pub fn is_synthetic_view(&self) -> bool {
        match self {
            Self::Search { .. } | Self::TagQuery { .. } => true,
            Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            | Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. } => false,
        }
    }

    /// 検索ロケーション（`search://`）の検索起点 `base` を返す。検索でなければ `None`。
    /// 検索結果の「場所」列（#653）が、各項目の実体パスを base 基準の相対パスへ
    /// 変換するために base の実体パスを引く用途。
    pub fn search_base(&self) -> Option<&VirtualPath> {
        match self {
            Self::Search { base, .. } => Some(base),
            _ => None,
        }
    }

    // ─── 構造的判別子・ケイパビリティ（#777） ───────────────────────────────
    // presentation が FS インスタンス無しで問い合わせられる純粋述語。散在する
    // `matches!(VirtualPath::{SharePoint|OneDrive|...})` の手書きグループ（定義が
    // 食い違いがち）の単一置換先。いずれも全バリアント網羅 match で `_ =>` を避け、
    // 新バリアント追加時にコンパイルエラーで検出漏れを防ぐ。

    /// クラウドストレージ（SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud）か。
    /// 「クラウドか」の手書き `matches!` グループの単一定義。
    pub fn is_cloud(&self) -> bool {
        match self {
            Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. } => true,
            Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. }
            | Self::Search { .. }
            // タグ集約はクラウドではない。**中身にクラウド項目が並ぶこと**とは別の話で、
            // ここが真になると「このロケーションはクラウド上にある」を前提にした分岐
            // （認証・URL 区切り・サービス解決）が一斉に効いてしまう（#1318）。
            | Self::TagQuery { .. } => false,
        }
    }

    /// 接続型（SFTP / FTP・FTPS / WebDAV / S3 / Seafile / MEGA / WPD）か。
    ///
    /// [`is_cloud`](Self::is_cloud) と別の述語にしてあるのは、両者が**認証・列挙の作法の違う
    /// 別系統**だから（接続型は OAuth を持たず、接続プロファイルと資格情報で繋ぐ。WPD は
    /// プロファイルも資格情報も持たず、解決のたびに接続中のデバイスを名前で引く）。
    /// どちらも真になるバリアントは無い。アドレスは `/` 始まりの境界パスを持つ——SFTP / FTP /
    /// WebDAV / WPD は名前のパス（`/home/...`）、S3 は `/バケット/キー`、Seafile はルート直下が
    /// リポジトリ ID、MEGA は全階層がノードハンドルの連鎖で、名前のパスとは限らない。FS 境界の表記は [`to_fs_path`](Self::to_fs_path) が返すその 1 本。
    pub fn is_connection(&self) -> bool {
        match self {
            Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. } => true,
            Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            | Self::Search { .. }
            | Self::TagQuery { .. } => false,
        }
    }

    /// クラウドバリアントに対応する認証サービス種別。非クラウドは `None`。
    /// OneDrive は URL で Personal（MSA: `onedrive.live.com` / `1drv.ms`）と
    /// Business（`-my.sharepoint.com`）を判別する（`parser` の URL 判定と同基準）。
    pub fn service_type(&self) -> Option<crate::domain::auth::ServiceType> {
        use crate::domain::auth::ServiceType;
        match self {
            Self::SharePoint { .. } => Some(ServiceType::SharePoint),
            Self::OneDrive { url } => Some(if is_onedrive_personal_url(url) {
                ServiceType::OneDrivePersonal
            } else {
                ServiceType::OneDriveBusiness
            }),
            Self::GoogleDrive { .. } => Some(ServiceType::GoogleDrive),
            Self::Dropbox { .. } => Some(ServiceType::Dropbox),
            Self::Box { .. } => Some(ServiceType::Box),
            Self::PCloud { .. } => Some(ServiceType::PCloud),
            // SFTP / FTP / WebDAV / S3 / Seafile / MEGA は接続型（ConnectionProfile + Credential）
            // で認証し、WPD は認証を持たない。どちらも OAuth 前提の ServiceType とは別系統のため None。
            Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. }
            | Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::Search { .. }
            | Self::TagQuery { .. } => None,
        }
    }

    /// 不透明 ID ベースのロケーション（Google Drive / Box / pCloud）か。
    /// segments 継承や `vpath_to_dir` の ID 特例（最終セグメントの file_id を渡す）判定に使う。
    pub fn is_id_based(&self) -> bool {
        match self {
            Self::GoogleDrive { .. } | Self::Box { .. } | Self::PCloud { .. } => true,
            Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::Dropbox { .. }
            | Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. }
            | Self::Search { .. }
            // タグの**付与キー**はフラット ID を採る（#1317）が、それは項目側の話。
            // ロケーションとしての `tag://{id}` は ID チェーンを持たない。
            | Self::TagQuery { .. } => false,
        }
    }

    /// FS 境界（宛先/転送）でパス文字列として渡す形を返す。
    /// `file_operation_controller` の `vpath_to_dir` を VirtualPath メソッド化したもの
    /// （SharePoint は生 URL、Archive は internal_path、ID ベースは最終セグメントの
    /// file_id、その他は正規 URL）。将来 4〜5 箇所の重複 match を一本化する土台。
    /// 本 Issue では定義追加のみで消費側の全置換は P2（#778）。
    pub fn fs_boundary_path(&self) -> PathBuf {
        match self {
            Self::Physical(p) => p.clone(),
            Self::SharePoint { url } => PathBuf::from(url),
            Self::Archive { internal_path, .. } => internal_path.clone(),
            // 接続型は境界パスをそのまま FS 操作へ渡す。SFTP / FTP / WebDAV / WPD は名前の
            // パス（`/home/...`）、S3 は `/バケット/キー`、Seafile はルート直下がリポジトリ ID、
            // MEGA はノードハンドルの連鎖。いずれも `/` 区切りの絶対パス。
            Self::Sftp { path, .. }
            | Self::Ftp { path, .. }
            | Self::WebDav { path, .. }
            | Self::Seafile { path, .. }
            | Self::Mega { path, .. }
            | Self::Wpd { path, .. }
            | Self::S3 { path, .. } => PathBuf::from(path),
            Self::GoogleDrive { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            | Self::OneDrive { .. }
            | Self::Dropbox { .. }
            | Self::Shell(_)
            | Self::Search { .. }
            | Self::TagQuery { .. } => self.to_path_buf(),
        }
    }

    /// SMB/UNCパス（\\server\share 形式）かどうかを返す
    pub fn is_smb(&self) -> bool {
        match self {
            VirtualPath::Physical(p) => {
                use std::path::{Component, Prefix};
                matches!(
                    p.components().next(),
                    Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _))
                )
            }
            _ => false,
        }
    }

    // ─── 変換 ─────────────────────────────────────────────────────────────

    /// 物理パスとして取得できる場合は取得
    pub fn as_physical_path(&self) -> Option<&PathBuf> {
        match self {
            VirtualPath::Physical(p) => Some(p),
            VirtualPath::Archive { .. }
            | VirtualPath::Shell(_)
            | VirtualPath::SharePoint { .. }
            | VirtualPath::OneDrive { .. }
            | VirtualPath::GoogleDrive { .. }
            | VirtualPath::Dropbox { .. }
            | VirtualPath::Box { .. }
            | VirtualPath::PCloud { .. }
            | VirtualPath::Sftp { .. }
            | VirtualPath::Ftp { .. }
            | VirtualPath::WebDav { .. }
            | VirtualPath::S3 { .. }
            | VirtualPath::Seafile { .. }
            | VirtualPath::Mega { .. }
            | VirtualPath::Wpd { .. }
            | VirtualPath::Search { .. }
            | VirtualPath::TagQuery { .. } => None,
        }
    }

    /// Google Drive 専用: 現在のパスに子フォルダーを追加した新しい VirtualPath を返す
    pub fn google_drive_child(&self, file_id: &str, display_name: &str) -> Option<Self> {
        if let Self::GoogleDrive { segments } = self {
            let mut new_segments = segments.clone();
            new_segments.push((file_id.to_string(), display_name.to_string()));
            Some(Self::GoogleDrive {
                segments: new_segments,
            })
        } else {
            None
        }
    }

    /// Box 専用: 現在のパスに子フォルダーを追加した新しい VirtualPath を返す
    pub fn box_child(&self, file_id: &str, display_name: &str) -> Option<Self> {
        if let Self::Box { segments } = self {
            let mut new_segments = segments.clone();
            new_segments.push((file_id.to_string(), display_name.to_string()));
            Some(Self::Box {
                segments: new_segments,
            })
        } else {
            None
        }
    }

    /// pCloud 専用: 現在のパスに子（`d<id>` / `f<id>`）を追加した新しい VirtualPath を返す
    pub fn pcloud_child(&self, id: &str, display_name: &str) -> Option<Self> {
        if let Self::PCloud { segments } = self {
            let mut new_segments = segments.clone();
            new_segments.push((id.to_string(), display_name.to_string()));
            Some(Self::PCloud {
                segments: new_segments,
            })
        } else {
            None
        }
    }

    /// ID ベースのクラウド（Google Drive / Box / pCloud）で、子項目の生パス
    /// （`gdrive://<id>` / `box://<id>` / `pcloud://<id>` 断片）と表示名から子 VirtualPath を構築する。
    ///
    /// scheme 接頭辞の除去とバリアント別 child 構築（[`google_drive_child`](Self::google_drive_child)
    /// / [`box_child`](Self::box_child)）を一本化する（#780）。非 ID ベース、または child 構築に
    /// 失敗した場合は `None`（呼び出し側は `from_string` フォールバックする）。
    pub fn id_based_child(&self, raw_child_path: &str, display_name: &str) -> Option<Self> {
        match self {
            Self::GoogleDrive { .. } => {
                let file_id = raw_child_path
                    .strip_prefix("gdrive://")
                    .unwrap_or(raw_child_path);
                self.google_drive_child(file_id, display_name)
            }
            Self::Box { .. } => {
                let file_id = raw_child_path
                    .strip_prefix("box://")
                    .unwrap_or(raw_child_path);
                self.box_child(file_id, display_name)
            }
            Self::PCloud { .. } => {
                let id = raw_child_path
                    .strip_prefix("pcloud://")
                    .unwrap_or(raw_child_path);
                self.pcloud_child(id, display_name)
            }
            _ => None,
        }
    }

    /// リスティング項目（`FileItem`）の生パス文字列と表示名から、その項目を指す子
    /// `VirtualPath` を構築する。一覧の活性化（ダブルクリック / Enter）・中クリックの
    /// 「新しいタブで開く」・`IDM_FILE_OPEN` が共有する、導出規則の単一ソース:
    ///
    /// 0. 現在地が検索結果（`search://`）なら、生パスは基底 FS の境界パス。基点から
    ///    [`sibling_from_fs_path`](Self::sibling_from_fs_path) で復元する（#1774）。
    ///    タグ集約（`tag://{id}`）なら、生パスがそのままロケーション。
    /// 1. 生パスがシェルパス（`::{...}`）または絶対パスなら、そのまま `from_string`。
    ///    （物理ファイル/シェル項目は `FileItem.path` が完全な絶対パス／パースネーム。）
    /// 2. ID ベースのクラウド（Google Drive / Box）なら `id_based_child`（`gdrive://` /
    ///    `box://` 断片から file_id を取り出し child を構築）。
    /// 3. それ以外（SharePoint / OneDrive / Dropbox など URL チェーン系）は表示名で `join`。
    /// 4. `join` が `None`（＝配下を持たない場所＝不透明な共有リンク、#1808）なら、行が持つ
    ///    `webUrl` をそのままロケーションとして使う。
    ///
    /// # 検索結果を先に見る理由（#1715）
    ///
    /// 検索の行は「現在地の子」ではなく**任意の場所にある実体**で、`item.path` はその実体を
    /// 指す（ピン留め・タグのキー導出
    /// [`item_canonical_url`](crate::application::navigator::item_canonical_url) が合成一覧に
    /// ついて置いているのと同じ規則）。パスの形は基点の FS で変わる——ローカルなら
    /// 絶対パスなので 1 で通るが、**クラウド基底の検索（#652）では URL やフラット ID** で、
    /// 1 の `Path::is_absolute()` は Windows のパス判定なので偽になる。2 も `self` が
    /// `Search` なので `None`。結果 3 の `Search::join` ＝ `base.join(表示名)` へ落ち、
    /// `/Work` を基点に `/Work/Sub/Hit` を見つけても `/Work/Hit` を開く（Google Drive / Box
    /// では表示名を file_id として積んだ無効なパスになる）。
    ///
    /// **行の値は「完全なロケーション」ではなく基底 FS の境界パス**（#1774）。同じに見えるのは
    /// 境界形と正規 URL が一致する FS だけで、SFTP / FTP / WebDAV / S3 / アーカイブでは別物に
    /// なる。基点からの復元は [`sibling_from_fs_path`](Self::sibling_from_fs_path) に集約する。
    ///
    /// サブツリー一括適用ジョブ（#485）の再帰走査が、後で同フォルダーへナビゲートした
    /// ときと同じ `to_canonical_url()` キーを得るために使う（キー整合の単一ソース）。
    pub fn child_for_listing_item(&self, raw_child_path: &str, display_name: &str) -> Self {
        // 合成一覧（検索結果 #482 / タグ集約 #1318）の行は別の場所の実体を指す。以降の分岐
        // （カレントを基点に子を組み立てる形）はどれも当てはまらないので、ここで抜ける。
        //
        // 検索は基点から復元する（#1774）。行が持つのは**基底 FS の境界パス**で、スキームを
        // 境界へ持ち込まない FS（SFTP / FTP / WebDAV / S3 / アーカイブ）では `from_string` が
        // `Physical` と読み、実在しないローカルパスを開くことになる。
        if let Self::Search { base, .. } = self {
            return base.sibling_from_fs_path(Path::new(raw_child_path));
        }
        // 残る合成一覧はタグ集約（`tag://{id}`）。項目ごとに出所 FS が違うので復元する基点が
        // 無い代わりに、行の値がすでに完全なロケーションになっている。
        if self.is_synthetic_view() {
            return Self::from_string(raw_child_path);
        }
        // Seafile のルート（ライブラリ一覧）の行は、表示名がライブラリ名で境界パスの区間が
        // repo_id（同名ライブラリが並ぶため ID で識別する、#2537）。名前で join すると表示名を
        // repo_id として組んでしまうので、**行の境界パス**から組む。ライブラリ内の行は名前と
        // 区間が一致するので、どの階層でも同じ規則でよい。
        //
        // MEGA（#2536）は**全階層で**表示名≠区間（区間は常にノードハンドル）なので、同じく
        // 行の境界パスから組む。
        if let Self::Seafile { .. } | Self::Mega { .. } = self {
            return self.sibling_from_fs_path(Path::new(raw_child_path));
        }
        // 「デバイス」見出し（`devices://`, #1401）の行は `wpd://<名前>/` の正規 URL で、
        // それ自体が完全なロケーション。Windows の `Path::is_absolute()` は `wpd://…` に偽を返す
        // ので、素通しすると名前で join した `devices://\名前` のゴミパスになる。
        if let Self::Physical(p) = self
            && p.to_string_lossy() == DEVICES_URL_PREFIX
        {
            return Self::from_string(raw_child_path);
        }
        // `\\HOST`（シェルの「ネットワーク」一覧の行、#1489）は std では相対扱いだが、それ自体が
        // 完全なロケーション。名前で join するとネットワークノードの下のシェルパスに化ける。
        if raw_child_path.starts_with("::{")
            || std::path::Path::new(raw_child_path).is_absolute()
            || unc_server_root(std::path::Path::new(raw_child_path)).is_some()
        {
            Self::from_string(raw_child_path)
        } else if let Some(child) = self.id_based_child(raw_child_path, display_name) {
            child
        } else {
            // 4. 配下を持たない場所（不透明な共有リンク、#1808）は名前で子を組めない。共有
            //    リンク経由の一覧（`list_sharing_url`）の行は Graph の `webUrl` を持っており、
            //    **行の値がそれ自体で完全なロケーション**なのでそちらを使う。上の 1 で拾えない
            //    のは `Path::is_absolute()` が Windows のパス判定で `https://…` に偽を返すから
            //    （#1715 の検索結果・#1774 の境界パスと同じ取りこぼし方）。
            self.join(display_name)
                .unwrap_or_else(|| Self::from_string(raw_child_path))
        }
    }

    /// FileSystem トレイトの各操作（list_directory 等）に渡すパスを返す。
    /// Archive の場合は internal_path のみを返す点が to_path_buf() と異なる。
    pub fn to_fs_path(&self) -> PathBuf {
        match self {
            VirtualPath::Physical(p) => p.clone(),
            VirtualPath::Archive { internal_path, .. } => internal_path.clone(),
            VirtualPath::Shell(s) => PathBuf::from(s),
            VirtualPath::SharePoint { url }
            | VirtualPath::OneDrive { url }
            | VirtualPath::Dropbox { url } => PathBuf::from(url),
            VirtualPath::GoogleDrive { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_default(),
            VirtualPath::Box { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_default(),
            VirtualPath::PCloud { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_default(),
            // 接続型は境界パスをそのまま FS 操作へ渡す。SFTP / FTP / WebDAV / WPD は名前の
            // パス（`/home/...`）、S3 は `/バケット/キー`、Seafile はルート直下がリポジトリ ID、
            // MEGA はノードハンドルの連鎖。
            VirtualPath::Sftp { path, .. }
            | VirtualPath::Ftp { path, .. }
            | VirtualPath::WebDav { path, .. }
            | VirtualPath::Seafile { path, .. }
            | VirtualPath::Mega { path, .. }
            | VirtualPath::Wpd { path, .. }
            | VirtualPath::S3 { path, .. } => PathBuf::from(path),
            // FS 側で base とクエリを復元できるよう正規 URL を丸ごと渡す
            VirtualPath::Search { .. } => PathBuf::from(self.to_canonical_url()),
            // タグ集約も同じ。FS（`TagAggregateFileSystem`）は渡されたパスが
            // 自ロケーションかどうかを**この文字列の形**で判別するので、id だけを
            // 渡すと「実体のパス」と区別が付かなくなる（#1318）。
            VirtualPath::TagQuery { .. } => PathBuf::from(self.to_canonical_url()),
        }
    }

    /// **[`to_fs_path`](Self::to_fs_path) の逆**。この場所と同じ FS 上の別の場所を、その FS の
    /// 境界パス表記——列挙が [`FileItem.path`](crate::domain::file_system::FileItem::path) に
    /// 載せる形——から作る（#1774）。
    ///
    /// # なぜ `from_string` では足りないか
    ///
    /// 検索結果（`search://`）の行が持つ `path` は**基底 FS の境界パス**であって、その項目自身の
    /// 正規 URL ではない。境界形と正規 URL が同じ FS（ローカル・URL 系クラウド）なら素の
    /// [`from_string`](Self::from_string) で戻せるが、**スキームを境界へ持ち込まない FS** では
    /// 戻せない——SFTP / FTP / WebDAV / S3 の境界は `/home/alice/a.txt`、アーカイブの境界は
    /// 書庫内の内部パスで、どちらも `from_string` は [`Physical`](Self::Physical) と解釈する。
    /// 結果、通常閲覧では `sftp://host:22/home/alice/a.txt` になる同じ項目が、検索結果では
    /// `file:///%2Fhome%2Falice%2Fa.txt` という別のロケーションになる。
    ///
    /// 戻せるのは、**基点が 1 つに決まっている**から（検索の基底 FS は 1 つ）。基点の側から
    /// スキームと接続先を与え直せば、境界パスは元のロケーションへ復元できる。項目ごとに出所 FS が
    /// 違う一覧（`pinned://` / `tag://{id}`）は行の `path` が最初から完全なロケーションなので、
    /// そもそもこの復元を通さない。
    ///
    /// # 全域関数にしてある
    ///
    /// 「この FS は差し替えが要る／要らない」を呼び出し側で分けると、対象 FS が増えたときに
    /// **入口の数だけ取りこぼす**（`item_location` が導出を 1 関数に閉じているのと同じ理由）。
    /// 差し替えの要らない FS は `from_string` へ落ちるだけで、値は今までと変わらない。
    ///
    /// フラット ID のクラウド（Google Drive / Box）が `from_string` 側で正しいのは、列挙が載せる
    /// のが `gdrive://{id}` という**スキーム付き**の形だから——`to_fs_path()` が返す裸の id とは
    /// 別物で、`from_string` はこれをそのまま ID として解釈する。ごみ箱（`Shell`）も同じで、
    /// 列挙が返す子は `C:\$Recycle.Bin\…` という絶対パス（#1564）であってシェルの解析名ではない。
    ///
    /// 組み立ては [`join`](VirtualPathOps::join) と同じ規則——接続型 FS の `path` にはサーバー上の
    /// 表記をそのまま置き、符号化はしない。
    pub fn sibling_from_fs_path(&self, fs_path: &Path) -> Self {
        let raw = fs_path.to_string_lossy();
        match self {
            Self::Archive { archive_path, .. } => Self::Archive {
                archive_path: archive_path.clone(),
                internal_path: fs_path.to_path_buf(),
            },
            Self::Sftp {
                host, port, user, ..
            } => Self::Sftp {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
            },
            Self::Ftp {
                host,
                port,
                user,
                secure,
                ..
            } => Self::Ftp {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
                secure: *secure,
            },
            Self::WebDav {
                host,
                port,
                user,
                secure,
                ..
            } => Self::WebDav {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
                secure: *secure,
            },
            Self::S3 {
                host,
                port,
                user,
                secure,
                ..
            } => Self::S3 {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
                secure: *secure,
            },
            Self::Seafile {
                host,
                port,
                user,
                secure,
                ..
            } => Self::Seafile {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
                secure: *secure,
            },
            Self::Mega { user, .. } => Self::Mega {
                user: user.clone(),
                path: raw.into_owned(),
            },
            Self::Wpd { device, .. } => Self::Wpd {
                device: device.clone(),
                path: raw.into_owned(),
            },
            // 以下は境界形がそのまま正規 URL へ戻る（あるいは戻せない）。**ワイルドカードに
            // しない**——バリアントが増えたときに黙ってここへ落ちると、まさに「入口の数だけ
            // 取りこぼす」形になる。名指しにしておけば追加した側がコンパイルエラーで気付く。
            Self::Physical(_)
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            // 検索・タグ集約は「同じ FS 上の別の場所」という関係を持たない（基点にならない）。
            | Self::Search { .. }
            | Self::TagQuery { .. } => Self::from_string(&raw),
        }
    }

    pub fn to_path_buf(&self) -> PathBuf {
        match self {
            VirtualPath::Physical(p) => p.clone(),
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                // This is a lossy conversion if treated as a physical path.
                // For display or some APIs, we might want the full path string.
                // But for FileSystem operations expecting a physical path, this is dangerous.
                // However, to satisfy compilation where PathBuf is expected (e.g. logging, simple display),
                // we can return a constructed path.
                let mut p = archive_path.to_path_buf();
                p.push(internal_path);
                p
            }
            VirtualPath::Shell(s) => PathBuf::from(s),
            VirtualPath::SharePoint { .. } => PathBuf::from(self.to_canonical_url()),
            VirtualPath::OneDrive { .. } => PathBuf::from(self.to_canonical_url()),
            VirtualPath::Dropbox { .. } => PathBuf::from(self.to_canonical_url()),
            VirtualPath::GoogleDrive { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_else(|| PathBuf::from("root")),
            VirtualPath::Box { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_else(|| PathBuf::from("0")),
            VirtualPath::PCloud { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_else(|| PathBuf::from("d0")),
            // URL 系クラウドと同じく正規 URL を丸ごと保持する（表示・ログ用）。
            VirtualPath::Sftp { .. }
            | VirtualPath::Ftp { .. }
            | VirtualPath::WebDav { .. }
            | VirtualPath::Seafile { .. }
            | VirtualPath::Mega { .. }
            | VirtualPath::Wpd { .. }
            | VirtualPath::S3 { .. } => PathBuf::from(self.to_canonical_url()),
            VirtualPath::Search { .. } | VirtualPath::TagQuery { .. } => {
                PathBuf::from(self.to_canonical_url())
            }
        }
    }

    pub fn to_string_lossy(&self) -> String {
        self.to_canonical_url()
    }

    // ─── 後方互換ラッパー（display trait） ───────────────────────────────
    // これらのメソッドは VirtualPathDisplay trait の実装に委譲する。
    // 既存の呼び出し元がトレイトをインポートせずに使えるようにするため残す。

    /// 永続化・シリアライズ用の正規 URL 文字列を返す（`scheme://path` 形式）。
    /// すべてのバリアントを統一スキームで表現する:
    /// `file://` / `archive://` / `shell://` / `https://`(SharePoint/OneDrive/Dropbox) / `gdrive://`
    /// `to_canonical_url()` → `from_string()` の往復で元の `VirtualPath` が復元できる。
    pub fn to_canonical_url(&self) -> String {
        display::VirtualPathDisplay::to_canonical_url(self)
    }

    /// アドレスバー表示用のパス文字列を返す。
    /// SharePoint / OneDrive URL のパスセグメントをデコードして人が読みやすい形式にする。
    /// 例: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents"
    ///    → "https://tenant.sharepoint.com/sites/Team/Shared Documents"
    pub fn address_bar_path(&self) -> String {
        display::VirtualPathDisplay::address_bar_path(self)
    }

    /// パス入力ダイアログの初期値用文字列を返す。
    /// ローカルパス(`Physical`)はネイティブ表記（`C:\folder`）、それ以外は
    /// `from_string()` で復元可能な正規 URL を返す。
    /// クラウド系（`gdrive://` 等）やアーカイブ（`archive://`）は `address_bar_path()` の
    /// 表示用文字列だと round-trip できないため、正規 URL を保持する。
    pub fn to_input_default(&self) -> String {
        match self {
            VirtualPath::Physical(_) => self.address_bar_path(),
            _ => self.to_canonical_url(),
        }
    }

    // ─── 後方互換ラッパー（ops trait） ───────────────────────────────────
    // これらのメソッドは VirtualPathOps trait の実装に委譲する。

    /// 親パスを取得
    pub fn parent(&self) -> Option<Self> {
        ops::VirtualPathOps::parent(self)
    }

    /// この場所自体が「ルート」か（ドライブ／クラウドサービスのルート／セクション見出し）。
    /// 真ならコピー・移動の**転送元にできない**（#1164）。判定根拠は
    /// [`VirtualPathOps::is_root_location`](ops::VirtualPathOps::is_root_location) を参照。
    pub fn is_root_location(&self) -> bool {
        ops::VirtualPathOps::is_root_location(self)
    }

    /// 子パスを結合。**配下を持たない場所では `None`**（不透明な共有リンク、#1808）。
    /// 理由と、`None` を受けた側が採るべき形は
    /// [`VirtualPathOps::join`](ops::VirtualPathOps::join) の実装を参照。
    pub fn join(&self, child: &str) -> Option<Self> {
        ops::VirtualPathOps::join(self, child)
    }

    /// ファイル名（ディレクトリ名）を取得
    pub fn file_name(&self) -> Option<String> {
        ops::VirtualPathOps::file_name(self)
    }

    /// パスを正規化して新しいインスタンスを返す
    /// - `.` (カレントディレクトリ) の削除
    /// - `..` (親ディレクトリ) の解決
    pub fn normalize(&self) -> Self {
        ops::VirtualPathOps::normalize(self)
    }
}

/// OneDrive URL が Personal（MSA）か。`onedrive.live.com` / `1drv.ms` を Personal と
/// みなし、それ以外（`-my.sharepoint.com` 等）は Business とする（`parser::is_onedrive_url`
/// の Consumer 判定基準に一致）。
fn is_onedrive_personal_url(url: &str) -> bool {
    url.contains("onedrive.live.com") || url.contains("1drv.ms")
}

#[cfg(test)]
mod tests;
