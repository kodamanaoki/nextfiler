use super::models::{DriveFile, FOLDER_MIME, FileListResponse, ROOT_ID};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{ExportPlan, FileItem, ItemSubkind};
use crate::domain::google_export::ExportFormatCell;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{check_rest_response, display_name_at};
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

/// Google Drive REST API v3 のベース URL。
pub const BASE_URL: &str = "https://www.googleapis.com/drive/v3";

/// 一覧・メタデータ取得で要求するフィールド。作成日時（#1748）は `createdTime` で返る。
///
/// `shortcutDetails` を**一覧にも**含めるのが #1869 の要——フォルダーへのショートカットを
/// フォルダーとして並べる判定材料がこれで、**往復は 1 つも増えない**（`files.list` の
/// 応答に載る）。
///
/// `trashed` は [`get_metadata`](GoogleDriveProvider::get_metadata) のため（#2165）。一覧側は
/// `q` の `trashed = false` が先に絞るので常に偽で返り、値を見る腕は無い。
const FIELDS: &str = "id,name,mimeType,size,modifiedTime,createdTime,shortcutDetails(targetId,targetMimeType),trashed";
/// ショートカットの参照先を引くときだけのフィールド（#1869）。[`DriveFile`] は `id` / `name` /
/// `mimeType` を必須で持つため、`shortcutDetails` だけを要求すると復元に失敗する。
const SHORTCUT_FIELDS: &str = "id,name,mimeType,shortcutDetails(targetId,targetMimeType)";
/// 祖先チェーン補完（`resolve_virtual_path`）で要求するフィールド。
///
/// 所在の組み立てに要るのは名前と親だけなので、サイズ・日時は落としてある。`mimeType` は
/// [`DriveFile`] が必須で持つため（省くと復元に失敗する）残す。
const ANCESTOR_FIELDS: &str = "id,name,mimeType,parents";
/// 祖先を遡る往復の上限（#1778）。実際の深さはこれよりずっと浅いので、効くのは応答が
/// 循環した親を返したときだけ——**上限に当たったチェーンは使わない**（下記の「揃わなければ
/// 入力のまま」）ので、無限ループの保険として置く。
const MAX_ANCESTOR_HOPS: usize = 64;
/// 祖先の覚え書きの寿命（#1778）。
///
/// **一覧 1 回ぶんを共有するのが目的**なので長くしない。フォルダーの名前は外から変わりうる
/// 値で、長く抱えるほど「場所」列だけが古い綴りを出し続ける（一覧そのものは毎回 API から
/// 引くので、画面の中で食い違う）。
const ANCESTOR_CACHE_TTL: Duration = Duration::from_secs(60);
/// ブラウザーで開く URL を取るためのフィールド（#858）。`DriveFile` は `name` / `mimeType` を
/// 必須で持つため、`webViewLink` だけを要求すると復元に失敗する。
const FIELDS_WITH_WEB_VIEW_LINK: &str = "id,name,mimeType,webViewLink";
/// 1 ページあたりの取得件数（Google Drive の上限）。
const PAGE_SIZE: u64 = 1000;
/// 継続カーソルに**その列挙が実際に使った親 id** を綴じ込むための区切り（#1869）。
///
/// ショートカットの下を列挙しているとき、`pageToken` は**参照先の `q` に紐づく**。継続要求で
/// ショートカット自身の id から `q` を組み直すと、トークンと問い合わせが食い違う——参照先の
/// 子が [`PAGE_SIZE`] を超えたときだけ出る。
///
/// カーソルは [`GoogleDriveProvider::list_page`] が作って `list_page` が受け取るだけの
/// **不透明な値**（共通層は素通しするだけ）なので、ここに載せても外へは出ない。ショートカット
/// のときだけ綴じ込む形にはせず**常に綴じ込む**——場合分けすると、区切りを含むトークンが
/// 来たときに「素のトークン」と「綴じ込んだ値」が見分けられなくなる。
const CURSOR_SEP: char = '\u{1}';

// ─── HTTP ユーティリティ ──────────────────────────────────────────────────────

/// Google Drive API レスポンスのステータスを確認し、エラーの場合はエラーを返す。
pub(crate) async fn check_drive_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    check_rest_response(response, |r, status| async move {
        let body = r
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", e));
        // スコープ不足（制限付き `.../auth/drive` 未同意 or 旧トークンの狭いスコープ）は
        // 403 + reason=ACCESS_TOKEN_SCOPE_INSUFFICIENT で返る。サイレントリフレッシュでは
        // 解消しないため、生JSONではなく再ログイン（強制再同意）を促す専用エラーへ落とす。
        if status.as_u16() == 403 && body.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT") {
            return AppError::AuthorizationScopeInsufficient("Google Drive".to_string());
        }
        // 本体バイトを持たない項目のダウンロード拒否も 403 で返る（#1868）。**種別を確かめに
        // 行く往復は要らない**——サーバーが理由を名乗っている（実測 2026-08-26:
        // `"reason": "fileNotDownloadable"` / `"Only files with binary content can be
        // downloaded. Use Export with Docs Editors files."`）。Box の `web_link` は同型の
        // 欠陥でも引っ掛かる signal が無く、失敗した後に `/web_links/{id}` を撃って
        // 確かめる必要があった（#1864）が、こちらは事情が違う。
        //
        // **上のスコープ不足と同じ 403 なのが本題。** 生 JSON のまま出すと、直前の分岐が
        // 示唆する「再ログインすれば直る」に読めてしまい、何度ログインし直しても直らない。
        // 名前は `None` で組む。ここは `context` しか持たず**どの id の話か知らない**ので、
        // 名前を引ける [`super::reader::open_read`] が入れ替える（PR#1876 レビュー P2）。
        if status.as_u16() == 403 && body.contains("fileNotDownloadable") {
            return AppError::GoogleDriveNotDownloadable(None);
        }
        // 書き出し（`export`）の 10 MB 上限超過も 403 で、やはり理由を名乗る（#1874:
        // `"reason": "exportSizeLimitExceeded"`）。**上の 2 つと同じ 403 なので、分けないと
        // 生 JSON になる**——利用者の次の一手は「再ログイン」でも「持ち出せない種別だと
        // 諦める」でもなく、「ブラウザーから落とす」で、いずれとも違う。名前が `None` で
        // 組まれるのは上と同じ理由で、[`super::reader::open_export`] が入れ替える。
        if status.as_u16() == 403 && body.contains("exportSizeLimitExceeded") {
            return AppError::GoogleDriveExportTooLarge(None);
        }
        AppError::GoogleDriveError(format!("{}: HTTP {} - {}", context, status, body))
    })
    .await
}

/// `PATCH /files/{id}` で `trashed` を切り替える（#2712）。ID は trash で変わらないので、
/// ごみ箱送りも復元も同じ ID を指す。
async fn set_trashed(http: &CloudHttp<'_>, path: &Path, trashed: bool) -> Result<(), AppError> {
    let resp = http
        .client
        .patch(format!("{}/files/{}", http.base_url, extract_file_id(path)))
        .bearer_auth(http.token)
        .json(&serde_json::json!({ "trashed": trashed }))
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
    // untrash の 404 だけ `PathNotFound` へ写す（ごみ箱からも消えた＝もう戻せない。Undo が
    // 履歴を塞がないよう呼び出し側が見分ける。#2712）。trash 側の 404 は従来どおり
    // `check_drive_response` のエラー（削除の部分失敗の扱いを変えないため）。
    if !trashed && resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(AppError::PathNotFound(format!(
            "gdrive://{}",
            extract_file_id(path)
        )));
    }
    check_drive_response(resp, if trashed { "trash" } else { "untrash" }).await?;
    Ok(())
}

/// 受け取ったパスから Google Drive の file_id を取り出す。
///
/// 一覧アイテムの `FileItem.path` は `gdrive://{id}` 形式（仮想パス）で生成されるため、
/// コピー元・削除・リネーム等でこの形式のまま渡ってくることがある。スキームを剥がして
/// 裸の file_id を返す。ナビゲーション経由（`VirtualPath::to_fs_path()`）の裸 id は
/// そのまま返す（no-op）。
pub(crate) fn extract_file_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix("gdrive://").unwrap_or(&s).to_string()
}

/// `SystemTime` を Drive の `modifiedTime`（RFC 3339）へ直す。表現できない値なら `None`。
///
/// 変換を 1 か所に集めるのは、**同じ日時が複数の経路から Drive へ渡る**ため（#1835 / #1845）
/// ——明示的なタイムスタンプ変更（`update_modified_time` の PATCH）と、転送・改名の body に
/// 載せる値。別々に書くと、片方だけ秒未満を落とすような差が黙って生まれる。
///
/// **秒未満まで渡すこと**（#1845 レビュー P2）。Drive の `modifiedTime` はミリ秒を持ち
/// （実測 2026-08-23: `2026-08-23T13:11:02.210Z`）、読み取り側の `parse_drive_time` は
/// `timestamp_subsec_nanos()` を `SystemTime` に保持している。ここで 0 に潰すと、値を
/// 読んで書き戻すだけの操作——**改名は日時を変えないという契約そのもの**——が秒未満を
/// 削り、日時を厳密に比較するバックアップ / 同期に差分として現れる。
/// `to_rfc3339()` は秒未満が 0 なら小数部を出さないので、秒精度の値の綴りは変わらない。
fn to_drive_time(t: SystemTime) -> Option<String> {
    let since_epoch = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    chrono::DateTime::from_timestamp(since_epoch.as_secs() as i64, since_epoch.subsec_nanos())
        .map(|dt| dt.to_rfc3339())
}

/// Google Drive の `q` に埋め込む文字列リテラルをエスケープする。
///
/// バックスラッシュを先に退避してからシングルクォートを処理する。順序を逆にすると、
/// クォート用に足したバックスラッシュ自身がもう一度エスケープされて `\\'` になり、
/// リテラルが閉じてクエリが壊れる。
pub(crate) fn escape_drive_literal(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

/// `file_id` の DriveFile メタデータを取得する（`fields` で要求フィールドを指定する）。
///
/// **404 は [`AppError::PathNotFound`] へ落とす（#1310）。** 呼び出し元にとって「その項目は
/// 無い」は他の失敗（通信断・認証切れ・クォータ）と意味が違い、表示中フォルダーの自己削除判定は
/// この区別だけを頼りに「畳んで祖先へ飛ぶ」という後戻りできない動作を決める。生の
/// `GoogleDriveError` のままだと「判定不能」に倒れて何も起きない。Graph / Dropbox / Box /
/// WebDAV / SFTP / FTP は既に同じ形で返しており、Google Drive だけが取り残されていた。
///
/// 一覧（`list_page`）は対象外。Google Drive の列挙は `q` クエリなので、**存在しない親 ID でも
/// 200 + 空リスト**が返り、そもそも 404 にならない。
///
/// **ごみ箱内の項目は 200 で返る**（`trashed: true`）。ここでは畳まない——「無い」に倒すのは
/// 通常の一覧・存在確認の文脈だけで、その判定は `trashed` を要求する
/// [`get_metadata`](GoogleDriveProvider::get_metadata) が持つ（#2165）。他の呼び出し
/// （ショートカット探索・祖先チェーン・`webViewLink`）は要求せず、既定の `false` のまま通る。
async fn fetch_drive_file(
    http: &CloudHttp<'_>,
    file_id: &str,
    fields: &str,
) -> Result<DriveFile, AppError> {
    let url = format!(
        "{}/files/{}?fields={}",
        http.base_url,
        file_id,
        urlencoding::encode(fields),
    );
    let resp = http
        .client
        .get(&url)
        .bearer_auth(http.token)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(AppError::PathNotFound(format!("gdrive://{}", file_id)));
    }
    let resp = check_drive_response(resp, "get_drive_file").await?;
    resp.json()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(format!("JSON parse error: {}", e)))
}

/// `file_id` がショートカットなら参照先の id を返す（#1869）。ショートカットでない・参照先が
/// 辿れない（削除済み／権限が無い）なら `None`。
///
/// **ベストエフォート**。ここでの失敗（通信断・認証切れ・404）を呼び出し元へ伝えないのは、
/// どちらの呼び出し元も**既に手元に「本来の答え」を持っている**ため——列挙は空のページ、
/// 本体の読み取りは最初の失敗。ここで別のエラーへすり替えると、ショートカットでもない項目の
/// 診断が「参照先を引けなかった」に化ける。
///
/// 自分自身を指す応答は落とす。Drive がそう返すことは無いはずだが、通すと呼び出し元が
/// 同じ id で引き直して同じ結果を得る——**列挙なら空のまま 1 往復、読み取りなら同じ失敗**を
/// 繰り返すだけになる。
pub(crate) async fn shortcut_target(http: &CloudHttp<'_>, file_id: &str) -> Option<String> {
    let file = probe_item(http, file_id).await?;
    shortcut_target_of(&file, file_id).map(str::to_owned)
}

/// 失敗した後に 1 本だけ引く探索（#1869）。応答をそのまま返す。
///
/// **[`shortcut_target`] と分けてあるのは、`open_read` が同じ 1 本から「参照先」と「名前」の
/// 両方を要るため**（PR#1876 レビュー P2）。`SHORTCUT_FIELDS` は元から `name` を含んでいる
/// ので、名前のために往復を足す必要は無い——足すと、ショートカットでもない項目が落ちるたびに
/// 2 本飛ぶ。
pub(crate) async fn probe_item(http: &CloudHttp<'_>, file_id: &str) -> Option<DriveFile> {
    fetch_drive_file(http, file_id, SHORTCUT_FIELDS).await.ok()
}

/// 探索の応答から参照先 id を決める（#1869）。**自分自身を指す応答はここで落とす。**
///
/// 規則を関数 1 つに閉じてあるのは、`list_page` と `open_read` が別々に書くと**同じ答えを
/// 返す 2 つ目の綴り**になり、片方を壊しても出力が変わらないため（#1842）。
pub(crate) fn shortcut_target_of<'a>(file: &'a DriveFile, requested_id: &str) -> Option<&'a str> {
    file.shortcut_target_id().filter(|t| *t != requested_id)
}

/// 継続カーソルに、そのページを取った親 id を綴じ込む（#1869。[`CURSOR_SEP`]）。
fn encode_cursor(folder_id: &str, next: Option<String>) -> Option<String> {
    next.map(|token| format!("{folder_id}{CURSOR_SEP}{token}"))
}

/// フォルダー 1 ページぶんの列挙。`folder_id` は**裸の id**（スキームは剥がしてある）。
///
/// [`GoogleDriveProvider::list_page`] から**同じ操作の中で 2 回**呼ばれうる（親がショート
/// カットだったときの引き直し）ので、親を差し替えて呼べるように独立させてある。
async fn list_children_page(
    http: &CloudHttp<'_>,
    folder_id: &str,
    cursor: Option<String>,
) -> Result<(Vec<FileItem>, Option<String>), AppError> {
    let q = format!(
        "'{}' in parents and trashed = false",
        escape_drive_literal(folder_id)
    );
    let fields = format!("nextPageToken,files({})", FIELDS);
    let mut url = format!(
        "{}/files?q={}&fields={}&pageSize={}&orderBy=folder,name",
        http.base_url,
        urlencoding::encode(&q),
        urlencoding::encode(&fields),
        PAGE_SIZE,
    );
    // フラット id 系だが Google Drive のカーソルは nextPageToken を継続キーに使う。
    if let Some(pt) = &cursor {
        url.push_str(&format!("&pageToken={}", urlencoding::encode(pt)));
    }

    let resp = http
        .client
        .get(&url)
        .bearer_auth(http.token)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
    let resp = check_drive_response(resp, "list_children").await?;
    let page: FileListResponse = resp.json().await.map_err(|e: reqwest::Error| {
        AppError::GoogleDriveError(format!("JSON parse error: {}", e))
    })?;

    let items: Vec<FileItem> = page.files.iter().map(|f| f.to_file_item()).collect();
    Ok((items, page.next_page_token))
}

// ─── CloudProvider 実装 ──────────────────────────────────────────────────────

/// Google Drive 固有点を実装する provider。
///
/// Google Drive はフラット id 系（`gdrive://{id}`、ルート `"root"`）で、id だけで
/// file/folder を判別できる（`mimeType == FOLDER_MIME`）ため取得は単一 `/files/{id}`
/// エンドポイントで済む。ページングは nextPageToken カーソル、move は複数親モデル
/// （`addParents`/`removeParents` PATCH）、`size` は JSON 文字列（欠落するのはフォルダー。
/// ネイティブ形式にも返るが本体バイトの量ではない・#1868。[`DriveFile::size`] 参照）
/// という Box とは別の固有点を持つ。これらを provider 内に隠蔽し、共通ボディ
/// （件数ループ・全ページ収集・trait ブリッジ）は [`RestCloudFileSystem`] が担う。
pub struct GoogleDriveProvider {
    /// 祖先の id →（表示名, 直親の id）の覚え書き（#1778）。
    ///
    /// `resolve_virtual_path` はルートまで 1 段ずつ `files.get` を撃つので、**同じフォルダーに
    /// 入った項目どうしで祖先を共有できないと往復が件数×深さで効く**。タグの横断集約は
    /// 1 件ごとに補完を要求するため、ここが無いと一覧 1 回の体感が桁で変わる。
    ///
    /// 覚えるのは**祖先フォルダーだけ**で、補完の起点になった項目自身は入れない（1 回しか
    /// 使わないうえ、ファイルの改名を引きずる意味が無い）。
    ancestors: RwLock<HashMap<String, CachedAncestor>>,
    /// このアカウントのルートフォルダーの**実 id**（#1778）。アカウントごとに不変なので
    /// 寿命を付けない。取得できていなければ `None`。
    real_root: RwLock<Option<String>>,
    /// ネイティブ形式を書き出すときに選ばれている形式（#1885）。
    ///
    /// **設定そのものではなく解決済みの値を持つ**（#1375 / #1502 と同じ形）。ここに在ること
    /// が、コピー（`copy_one_item`）と外部 D&D（記述子収集）の 2 経路が同じ選択を見ることを
    /// 意味する——どちらも `export_plan` を呼ぶので、経路ごとに設定を運ぶ配線が要らない。
    ///
    /// 差し込みは [`set_export_formats`](Self::set_export_formats) で構築直後に 1 度だけ。
    /// 未設定のままなら [`GoogleExportFormats::default`] ＝ #1874 の固定値で動く。
    export_formats: ExportFormatCell,
}

/// 祖先 1 件の覚え書き。`fetched` は [`ANCESTOR_CACHE_TTL`] の判定に使う。
#[derive(Clone)]
struct CachedAncestor {
    name: String,
    /// 直親の id。ルート（親を持たない）なら `None`。
    parent: Option<String>,
    fetched: Instant,
}

impl GoogleDriveProvider {
    /// 書き出し形式の共有セルを差し込む（#1885）。**構築直後に 1 度だけ**呼ぶ。
    ///
    /// 以後の設定変更はセルの側（`ExportFormatCell::set`）で行うので、ここを呼び直す必要は
    /// ない——生きている FS インスタンスへ届けるにはセルを共有しているほうしか手が無い。
    pub fn set_export_formats(&mut self, formats: ExportFormatCell) {
        self.export_formats = formats;
    }

    /// 祖先チェーン補完の 1 段ぶん——`files.get` で名前と直親を引く（#1778）。
    ///
    /// `cacheable` が真なら [`ancestors`](Self::ancestors) を先に見て、無ければ引いた結果を
    /// 覚える。偽で呼ぶのは**補完の起点になった項目自身**で、1 回しか使わないうえ、
    /// 覚えるとファイルの改名を引きずるだけになる。
    ///
    /// 複数親モデル（Drive は 1 つの項目を複数フォルダーに置ける）では**先頭の親**を採る。
    /// 所在は 1 つしか出せないので、どれかに決めるしかない。
    fn fetch_ancestor(
        &self,
        fs: &RestCloudFileSystem<Self>,
        id: &str,
        cacheable: bool,
    ) -> Option<CachedAncestor> {
        if cacheable && let Some(hit) = self.cached_ancestor(id) {
            return Some(hit);
        }
        let file = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_drive_file(&http, id, ANCESTOR_FIELDS).await
        })
        .ok()
        .and_then(|r| r.ok())?;

        let entry = CachedAncestor {
            name: file.name,
            parent: file.parents.into_iter().next(),
            fetched: Instant::now(),
        };
        if cacheable && let Ok(mut cache) = self.ancestors.write() {
            cache.insert(id.to_string(), entry.clone());
        }
        Some(entry)
    }

    /// 期限内の覚え書きだけを返す。期限切れの項目は次の取得が上書きするので、ここでは
    /// 消さない（読み取りロックのままにする）。
    fn cached_ancestor(&self, id: &str) -> Option<CachedAncestor> {
        let cache = self.ancestors.read().ok()?;
        let hit = cache.get(id)?;
        (hit.fetched.elapsed() < ANCESTOR_CACHE_TTL).then(|| hit.clone())
    }

    /// 遡り着いた**親を持たない段**が、このアカウントのルートなら綴りをアプリ側へ揃える
    /// （#1778）。`chain` は遡り順（末尾が最上段）で受け取り、その場で書き換える。
    ///
    /// # なぜ要るか
    ///
    /// Drive の `parents` が返すのは `root` エイリアスではなく**ルートの実 id** なので、
    /// そのまま載せると頭が `(0AJ…, "マイドライブ")` になる。ところがツリーから降りて着いた
    /// 同じ場所の頭は `("root", "Google Drive")`——**同じ場所の綴りが 2 通り**になり、
    /// アドレス欄・パンくず・「場所」列が経路によって食い違う（#1779 と同型）。
    ///
    /// ルートの実 id は `files.get?fileId=root` の 1 往復で分かり、アカウントごとに不変なので
    /// 一度引けば以後は要らない。**引けなければ何もしない**——そのときの綴りは Drive 自身が
    /// 名乗る名前で、少なくとも嘘ではない。
    fn normalize_root_segment(
        &self,
        fs: &RestCloudFileSystem<Self>,
        chain: &mut [(String, String)],
    ) {
        let Some((top_id, top_name)) = chain.last_mut() else {
            return;
        };
        let Some(real_root) = self.real_root_id(fs) else {
            return;
        };
        if *top_id == real_root {
            *top_id = ROOT_ID.to_string();
            *top_name = "Google Drive".to_string();
        }
    }

    /// このアカウントのルートフォルダーの実 id。取れなければ `None`。
    fn real_root_id(&self, fs: &RestCloudFileSystem<Self>) -> Option<String> {
        if let Ok(cached) = self.real_root.read()
            && let Some(id) = cached.as_ref()
        {
            return Some(id.clone());
        }
        let file = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_drive_file(&http, ROOT_ID, "id,name,mimeType").await
        })
        .ok()
        .and_then(|r| r.ok())?;
        if let Ok(mut slot) = self.real_root.write() {
            *slot = Some(file.id.clone());
        }
        Some(file.id)
    }
}

impl CloudProvider for GoogleDriveProvider {
    fn create() -> Self {
        GoogleDriveProvider {
            ancestors: RwLock::new(HashMap::new()),
            real_root: RwLock::new(None),
            export_formats: ExportFormatCell::default(),
        }
    }

    fn base_url(&self) -> String {
        BASE_URL.to_string()
    }

    // ─── 読み取り操作 ─────────────────────────────────────────────────────

    /// **フォルダーへのショートカットの下へ降りられるようにする**（#1869）。
    ///
    /// ショートカットは子を持たないので、その id を親にした `q` は 200 + 空リストを返す
    /// ——`'{id}' in parents` はエラーにならない（存在しない id でも同じ）。つまり
    /// **空のページは「空のフォルダー」と「ショートカット」の両方を意味する**ので、空の
    /// ときだけ 1 回引いて確かめ、ショートカットなら参照先で引き直す。
    ///
    /// 引き金を「空だったら」に置くのは、**通常経路の往復を 1 つも増やさないため**。親が
    /// ショートカットかどうかは、その id を渡してくる側（タブの復元・ピン留め・argv・
    /// 階層再現コピー）が知りようがない以上、ここで判るまでは撃たない。覚え書き
    /// （キャッシュ）を置かないのは、フォルダーの中身が外から変わる値で
    /// **「さっきは空でなかった」を根拠にできない**から。増えるのは空のフォルダーへ
    /// 入ったときの 1 往復だけになる。
    ///
    /// 2 ページ目以降（`cursor` が在る）は確かめない。継続ページが返っている時点で
    /// 1 ページ目が空でなかった＝ショートカットではないと確定している。
    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let requested = extract_file_id(parent);
        // 継続なら、1 ページ目が実際に使った親 id をカーソルから取り出す（[`CURSOR_SEP`]）。
        let (folder_id, token) = match cursor {
            Some(c) => match c.split_once(CURSOR_SEP) {
                Some((id, token)) => (id.to_string(), Some(token.to_string())),
                None => (requested.clone(), Some(c)),
            },
            None => (requested, None),
        };
        let first_page = token.is_none();
        let (items, next) = list_children_page(http, &folder_id, token).await?;
        if first_page
            && items.is_empty()
            && let Some(target) = shortcut_target(http, &folder_id).await
        {
            let (items, next) = list_children_page(http, &target, None).await?;
            return Ok((items, encode_cursor(&target, next)));
        }
        Ok((items, encode_cursor(&folder_id, next)))
    }

    // ─── サーバーサイド検索（#1301）は引き受けない ──────────────────────
    //
    // Google Drive だけは [`CloudProvider::supports_search`] を既定（`false`）のままにして、
    // `search://` を従来どおり再帰走査に任せる。理由は 2 つあり、**どちらも実測で確定した**:
    //
    // 1. **サブツリーを限定できない。** `q` の `'{id}' in parents` は直下のみで、配下全体を
    //    絞る書き方が無い。ヒットごとに祖先を辿れば厳密にできるが、それは「速くするために
    //    検索 API を使う」目的を打ち消す。
    // 2. **ルート起点でも基底の外へ広がる。** 「マイドライブ全体なら限定が要らない」と考えたが、
    //    `files.list` が既定で見る `user` corpus は「利用者がアクセスできるファイル」で、
    //    マイドライブに無い共有アイテム（Shared with me）も含む。通常の列挙も再帰走査も
    //    `'root' in parents` から辿ってマイドライブ配下しか見ないため、サーバーサイド検索だけが
    //    基底の外の項目を返してしまう（実機で確認: 共有ファイル 1 件が結果に現れた）。
    //
    // 2 の絞り込みは次のどちらでも成立しなかった:
    //
    // - `q` に `sharedWithMe = false` → **400 Bad Request**。ドキュメントは `=` / `!=` を
    //   サポートと書いているが、実際には受け付けない。
    // - `q` に `'me' in owners` → 200 になり共有ファイルは外れるが、「マイドライブ配下」とは
    //   **厳密に一致しない**。他人所有でマイドライブに追加したファイルが逆に落ち、走査との
    //   不整合が別方向に生まれる。
    //
    // 保証できない絞り込みで宣言すると、「速いが結果が信用できない検索」になる。#652 の
    // 再帰走査は遅いが基底の外を返さない。ここでは正しさを取る。
    // 内容検索（`content:`）も従って非対応のまま（`CloudSearchBackend` が通知する）。

    /// **ごみ箱内の項目は [`AppError::PathNotFound`] に写す**（#2165）。`GET /files/{id}` は
    /// ごみ箱に入った項目にも 200 を返すが、一覧（[`list_children_page`]）と名前照合
    /// （[`find_existing`](Self::find_existing)）は `trashed = false` で絞っているので、ここだけ
    /// 「在る」と答えると、一覧から消えた項目のタグが掃除されず（`try_exists`）、表示中フォルダー
    /// の消滅判定（`try_exists` → `fs_path_presence`、#1310 / #2164）も「在る」に倒れる。404 と並ぶ
    /// 2 つ目の「無い」で、Box（ごみ箱内は 404）と同じ境界に揃う。
    ///
    /// 親フォルダーがごみ箱に入った子孫も `trashed` が真で返るので、往復はこの 1 本で足りる。
    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let file_id = extract_file_id(path);
        let file = fetch_drive_file(http, &file_id, FIELDS).await?;
        if file.trashed {
            return Err(AppError::PathNotFound(format!("gdrive://{file_id}")));
        }
        Ok(file.to_file_item())
    }

    // ─── 書き込み操作 ─────────────────────────────────────────────────────

    /// **名前は割り戻さない**（#1855）。Drive は項目名に `/` と `\` を許すので、親と名前を
    /// 連結した綴りから `Path::file_name()` / `Path::parent()` で読むと、`a/b` が名前 `b`・
    /// 親 `{PARENT_ID}/a`（実在しない id）に割れて 404 になる。同じ provider の
    /// [`create_file`](Self::create_file) が最初からそうしているように、親 id は
    /// `parent_path` から、名前は `name` からそれぞれ取る。
    ///
    /// **空名のガードは [`WritableFileSystem::create_dir`] の関門（#1871）と二重に見えるが、
    /// 守っている窓が違う。** `RestCloudFileSystem::copy_tree` は器を作るのにこの
    /// `create_dir` を**直に**呼ぶので、FS 層の関門はそこへ届かない。
    ///
    /// [`WritableFileSystem::create_dir`]: crate::domain::file_system::WritableFileSystem::create_dir
    async fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        name: &'a str,
    ) -> Result<PathBuf, AppError> {
        if name.is_empty() {
            return Err(AppError::InvalidPath(ErrorDetail::key(
                "error-detail-no-folder-name",
            )));
        }
        let parent_id = Some(extract_file_id(parent_path))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ROOT_ID.to_string());

        let body = serde_json::json!({
            "name": name,
            "mimeType": FOLDER_MIME,
            "parents": [parent_id],
        });
        let resp = http
            .client
            .post(format!("{}/files", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "create_dir").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        // 新しく割り当てられた実 id を返す（クロス FS コピーの親に使う）。
        Ok(PathBuf::from(file.id))
    }

    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let parent_id = extract_file_id(parent_path);
        let body = serde_json::json!({
            "name": base_name,
            "parents": [parent_id],
        });
        let resp = http
            .client
            .post(format!("{}/files", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "create_file").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        Ok(PathBuf::from(file.id))
    }

    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(target);
        let mut body = serde_json::json!({ "name": new_name });
        // **`name` を載せた PATCH は更新日時を進める**ので、改名の前の値を同じボディに載せて
        // 打ち消す（#1845。実測 2026-08-23: `{"name":...}` だけの PATCH で `modifiedTime` が
        // 現在時刻になり、`modifiedTime` を足すと保たれた。ファイルもフォルダーも同じ）。
        // 改名のあとに `update_modified_time` を撃つ形でも同じ結果になるが、1 往復増える。
        if let Some(rfc3339) = modified.and_then(to_drive_time) {
            body["modifiedTime"] = serde_json::Value::String(rfc3339);
        }
        let resp = http
            .client
            .patch(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "rename").await?;
        Ok(())
    }

    /// `DELETE /files/{id}` は trash を経由せず完全に削除する（#862）。`delete_one` は完全削除用で、
    /// 通常削除は `trash_one`（#2712）。
    fn deletes_permanently(&self) -> bool {
        true
    }

    fn trashes_restorably(&self) -> bool {
        true
    }

    async fn trash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<Option<PathBuf>, AppError> {
        // ID が変わらないので入力のパスがそのまま鍵になる。
        set_trashed(http, path, true)
            .await
            .map(|()| Some(path.to_path_buf()))
    }

    async fn untrash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        _src: &'a Path,
        trash: &'a Path,
        _cancel: Option<&'a AtomicBool>,
    ) -> Result<(), AppError> {
        set_trashed(http, trash, false).await
    }

    // `remove_empty_dir`（#2029）は実装しない。この API の削除は配下ごと消すので
    // 「空でなければ失敗する」を満たせない。
    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(path);
        let resp = http
            .client
            .delete(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "delete").await?;
        Ok(())
    }

    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(src);
        let parent_id = extract_file_id(dest_parent);
        let mut body = serde_json::json!({ "parents": [parent_id] });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        // 出所の更新日時をコピーと同じリクエストで載せる（#1835）。`files.copy` の body は
        // File リソースで `modifiedTime` は書き込み可能な項目であり、指定しなければ Drive が
        // コピー時刻を入れる。**実アカウントで実測**（2026-08-23）: 載せた `2001-02-03T04:05:06Z`
        // がそのままコピー先に付き、載せない対照はコピー時刻になった。コピー後に
        // `update_modified_time` を撃つ形でも同じ結果になるが、1 往復増えるので採らない。
        //
        // フォルダーには渡らない（[`copies_folders`](Self::copies_folders) が偽なので、共通層が
        // 器の作成＋配下のコピーへ置き換える。#1844）。
        if let Some(rfc3339) = modified.and_then(to_drive_time) {
            body["modifiedTime"] = serde_json::Value::String(rfc3339);
        }
        let resp = http
            .client
            .post(format!("{}/files/{}/copy", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "copy_item").await?;
        Ok(())
    }

    /// **`files.copy` はフォルダーを受け付けない**ので、共通層に階層再現を頼む（#1844）。
    ///
    /// 実測 2026-08-23（実アカウント）: `POST /files/{folderId}/copy` は
    /// `403 {"errors":[{"reason":"cannotCopyFile"}]}` を返す。Box の `/folders/{id}/copy` と
    /// Dropbox の `files/copy_v2` は受けるので、これは Google Drive 固有。
    ///
    /// **移動は別物**——[`move_one`](Self::move_one) の親の付け替え PATCH はフォルダーにも効く
    /// （実測済み）ので、そちらは何も変えない。
    fn copies_folders(&self) -> bool {
        false
    }

    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(src);
        let dest_id = extract_file_id(dest_parent);

        // 複数親モデル: 現在の親を GET し、`removeParents` で全て外して `addParents` で
        // 宛先を付ける（Box の単一親付け替えと異なる Google Drive 固有点）。
        let url = format!("{}/files/{}?fields=parents", http.base_url, file_id);
        let meta_resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let meta_resp = check_drive_response(meta_resp, "move: get parents").await?;
        let meta: serde_json::Value = meta_resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        let current_parents = meta["parents"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();

        let move_url = format!(
            "{}/files/{}?addParents={}&removeParents={}&fields=id",
            http.base_url,
            file_id,
            urlencoding::encode(&dest_id),
            urlencoding::encode(&current_parents),
        );
        let mut req = http.client.patch(&move_url).bearer_auth(http.token);
        // 「両方残す」（#801）の別名は同じ PATCH のボディに載せて 1 往復で済ませる。
        // 別名が無いときはボディを付けない（従来どおりのリクエストのまま）。
        if let Some(name) = new_name {
            let mut body = serde_json::json!({ "name": name });
            // **名前を載せた PATCH は更新日時を進める**（実測 2026-08-23: 親の付け替えだけなら
            // 保たれるのに、`name` を足すと現在時刻になる）。同じ body に `modifiedTime` を
            // 載せれば往復を増やさずに保てることも実測した（#1835）。
            if let Some(rfc3339) = modified.and_then(to_drive_time) {
                body["modifiedTime"] = serde_json::Value::String(rfc3339);
            }
            req = req.json(&body);
        }
        let resp = req
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "move").await?;
        Ok(())
    }

    /// フラット id 系なので合成パスは有効な id にならない。親フォルダー直下を name で
    /// 絞り込むクエリで引く（`resolve_existing` と同じ手段・#1153）。
    ///
    /// Google Drive は**同一フォルダー内の同名を許す**ため、ここで検出しないと衝突は
    /// エラーにすらならず黙って同名が 2 つできる。
    ///
    /// # リテラルのエスケープは [`escape_drive_literal`] へ（#1855）
    ///
    /// ここだけシングルクォートを手書きで潰しており、**バックスラッシュが素通り**していた。
    /// Drive は `q` の文字列リテラルで `\` をエスケープ文字として読むので、`x\y` は
    /// `name = 'x\y'` になり `\y` が不正なエスケープとして **400 Invalid Value**（実測
    /// 2026-08-25、実アカウント）。名前に `\` を持てるのはこの FS 自身の性質（#1855）なので、
    /// 到達するのは特殊な話ではない——**その名前のフォルダーをコピーしようとした最初の 1 回**で
    /// 出る。`list_page` は最初からこの関数を使っており、割れていたのは片側だけだった。
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        let parent_id = extract_file_id(dir);
        let q = format!(
            "'{}' in parents and name = '{}' and trashed = false",
            escape_drive_literal(&parent_id),
            escape_drive_literal(name),
        );
        let fields = format!("files({})", FIELDS);
        let url = format!(
            "{}/files?q={}&fields={}&pageSize=1",
            http.base_url,
            urlencoding::encode(&q),
            urlencoding::encode(&fields),
        );
        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "find_existing").await?;
        let page: FileListResponse = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        Ok(page.files.first().map(|f| f.to_file_item()))
    }

    async fn update_modified_time<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
        mtime: SystemTime,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(path);
        let rfc3339 = to_drive_time(mtime)
            .ok_or_else(|| AppError::InvalidPath("Invalid timestamp".to_string().into()))?;
        let body = serde_json::json!({ "modifiedTime": rfc3339 });
        let resp = http
            .client
            .patch(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "update_modified_time").await?;
        Ok(())
    }

    // ─── I/O ──────────────────────────────────────────────────────────────

    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        super::reader::open_read(http, path)
    }

    /// 一覧が運んできた細分種別（#1873 の枠）から書き出しの計画を組む（#1874 / #1885）。
    ///
    /// **`mimeType` を引き直さない。** `gdrive://{id}` からは種別が分からないが、
    /// [`DriveFile::to_file_item`] が `effective_mime`（ショートカットなら参照先）を見て
    /// 既に載せている。ここで `files.get` を撃つと、**変換の対象でない通常のファイル 1 件
    /// ごとにも**往復が増える。
    ///
    /// 形式は [`export_formats`](Self::export_formats) から読む（#1885）。設定を引くのでは
    /// なく解決済みの値を読むだけなので、項目 1 件ごとに呼ばれても実費は錠 1 回で済む。
    ///
    /// [`DriveFile::to_file_item`]: super::models::DriveFile::to_file_item
    fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
        match subkind {
            Some(ItemSubkind::GoogleNative(kind)) => {
                Some(kind.plan(name, self.export_formats.get()))
            }
            _ => None,
        }
    }

    fn open_export(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        plan: &ExportPlan,
    ) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
        super::reader::open_export(http, path, plan)
    }

    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        super::writer::open_write(http, path, size_hint, progress_callback, cancellation_token)
    }

    // ─── ポリシー hook（フラット id 系）───────────────────────────────────

    /// Google Drive は同一フォルダー内に大小違い（どころか完全な同名）を共存させられるため、
    /// 名前の同一性は**大小を区別する**（#1153 / #970）。`find_existing` の `name = '...'`
    /// クエリが大小を区別するのと揃える——ここを非区別にすると、空き名の判定だけが緩くなって
    /// 検出と食い違う。
    fn name_equivalence(&self) -> crate::domain::file_system::NameEquivalence {
        crate::domain::file_system::NameEquivalence::Exact
    }

    /// 同一判定は id で行う。`gdrive://{id}` と裸 id（ナビゲーション経由）が混在するため、
    /// パスの文字列比較では同じ項目を取り逃す（#1153）。
    fn is_same_item(&self, a: &Path, b: &Path) -> bool {
        extract_file_id(a) == extract_file_id(b)
    }

    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String {
        // フラット id のため実名は引き回した `names[index]` を使う（無ければ id, #467）。
        display_name_at(names, index, &extract_file_id(path))
    }

    fn duplicate_parent<'a>(&self, _src: &'a Path, dest_dir: &'a Path) -> &'a Path {
        // フラット id パスでは `src.parent()` が複製先を導けないため、呼び出し元が渡す
        // 複製先フォルダー（`dest_dir`）をそのまま親 id として使う。
        dest_dir
    }

    /// Google Drive は id ベースで同名を許すため、`create_file`（`POST /files`）は同名があっても
    /// **別の新しい id の実体を作って**そのハンドルを返し、既存は変えない（実測 2026-10-13: 同名で
    /// 2 回 POST → どちらも 200 で別 id）。契約の (b)（既存と別の新しい実体）の側。#2627。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn requires_create_before_write(&self) -> bool {
        // Google Drive はファイル本体への書き込み前に、`create_file` で実 id を取得する必要がある。
        true
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // Google Drive は modifiedTime の PATCH に対応（作成/アクセス日時は不可, #939）。
        crate::domain::file_system::TimestampSupport::ModifiedOnly
    }

    fn resolve_existing(
        &self,
        fs: &RestCloudFileSystem<Self>,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        // 合成パスは有効な id にならず `exists` が常に false になるため、name フィルター
        // クエリで親フォルダー直下の同名アイテムを引き、その **実 id** を返す。判定手段を
        // 1 つに保つため探索そのものは非同期版の `find_existing` に持たせ、こちらはその
        // 同期ラッパーにする（#1153）。要求フィールドが `files(id)` から一覧と同じ [`FIELDS`]
        // に増えるが、応答は `DriveFile` としてそのまま復元できる（`files(id)` だけだと
        // name/mimeType 欠落で復元できなかった）。
        block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            Ok(self
                .find_existing(&http, dir, name)
                .await?
                .map(|i| PathBuf::from(extract_file_id(&i.path))))
        })?
    }

    /// 単一セグメントの Google Drive パス（アドレスバー直接入力・タグの付与キー）に
    /// **ルートまでの祖先チェーン**を補完する（#1778）。
    ///
    /// # 段の数だけ往復する
    ///
    /// `files.get` の `parents` は直親の **id だけ**を返すので、名前を得るには 1 段ごとに
    /// もう一度引くしかない（`path_collection` が 1 応答で全段返る Box とはここが違う）。
    /// 祖先は [`GoogleDriveProvider::ancestors`] で共有するので、同じフォルダーに入った
    /// 項目どうしでは実効 1 往復に落ちる。
    ///
    /// # 揃わなければ入力のまま返す
    ///
    /// 途中の `files.get` が失敗しても、そこまでのチェーンは返さない。**部分的な絶対所在は
    /// 自己整合してしまう**——「場所」列の照合（`tag_aggregate_filesystem::item_location_of`）は
    /// 遡って組んだ表示とアドレス欄を突き合わせるだけなので、頭が欠けたチェーンでも一致して
    /// しまい、上の階層が消えた所在がそのまま画面に出る。
    ///
    /// 親を 1 つも持たない段に着いたら、そこで**完全なチェーン**とみなす。それがアカウントの
    /// ルートなら綴りを `("root", "Google Drive")` へ揃え（[`normalize_root_segment`]）、
    /// 「共有アイテム」の孤児ならそのまま返す（後者は自分 1 段なので所在は出ない——実体のある
    /// 置き場所が無いのだから正しい）。
    ///
    /// [`normalize_root_segment`]: GoogleDriveProvider::normalize_root_segment
    fn resolve_virtual_path(
        &self,
        fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        let VirtualPath::GoogleDrive { ref segments } = path else {
            return path;
        };
        if segments.len() != 1 {
            return path;
        }
        let (item_id, _) = &segments[0];
        if item_id == ROOT_ID {
            return path;
        }
        let item_id = item_id.clone();

        let item = match self.fetch_ancestor(fs, &item_id, false) {
            Some(item) => item,
            None => return path,
        };
        let mut chain = vec![(item_id, item.name)];
        let mut next = item.parent;

        for _ in 0..MAX_ANCESTOR_HOPS {
            let Some(parent_id) = next else {
                // 親を持たない段に着いた＝ルートか「共有アイテム」の孤児。前者なら綴りを揃える。
                self.normalize_root_segment(fs, &mut chain);
                chain.reverse();
                return VirtualPath::GoogleDrive { segments: chain };
            };
            // `root` は Drive がエイリアスとして受け付ける綴り。ここへ来たら実体を引かずに
            // アプリ側の表示名（ツリー・アドレス欄と同じ `Google Drive`）で閉じる。
            if parent_id == ROOT_ID {
                chain.push((ROOT_ID.to_string(), "Google Drive".to_string()));
                chain.reverse();
                return VirtualPath::GoogleDrive { segments: chain };
            }
            let Some(ancestor) = self.fetch_ancestor(fs, &parent_id, true) else {
                return path;
            };
            chain.push((parent_id, ancestor.name));
            next = ancestor.parent;
        }
        // 上限に当たった＝チェーンが閉じていない。部分は返さない。
        path
    }

    /// `files.get` の `webViewLink`（Google が発行するブラウザー用の正式な URL）を返す（#858）。
    ///
    /// ID から `https://drive.google.com/open?id={id}` を合成することもできる（クリップボード
    /// コピーの [`crate::domain::cloud_web_url::google_drive_web_url`] はそうしている）が、
    /// あちらは API 往復を許さない best-effort。実行経路は 1 往復を許せるので、
    /// ドキュメント種別ごとの正しいエディター URL を返す `webViewLink` を使う。
    /// **ショートカットも何も変えない**（#1869）。実測 2026-08-26（実アカウント）:
    /// ショートカットの `files.get` は `webViewLink` を返し、その値は
    /// `https://drive.google.com/file/d/{ショートカットの id}/view?usp=drivesdk`
    /// ——つまり**参照先ではなくショートカット自身**を指す。返らない前提で参照先へ
    /// 落ちる腕を書きかけたが、**その腕は到達しない**うえ「Drive が参照先へ転送する」と
    /// いう根拠も測れていなかったので置かない。
    fn browser_url(&self, fs: &RestCloudFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        let file_id = extract_file_id(path);
        let file = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_drive_file(&http, &file_id, FIELDS_WITH_WEB_VIEW_LINK).await
        })??;

        file.web_view_link
            .ok_or_else(|| AppError::GoogleDriveError(format!("No webViewLink for: {file_id}")))
    }
}
