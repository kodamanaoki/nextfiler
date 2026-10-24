use super::models::{
    BoxEntry, BoxFolderItems, BoxParent, BoxSearchResults, BoxUploadResult, BoxUploadSession,
    ROOT_ID,
};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{EmptyDirRemoval, FileItem, NameEquivalence, RelativeLocation};
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{check_rest_response, display_name_at};
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use crate::infrastructure::search_filesystem::CLOUD_LOCATION_SEPARATOR;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// Box Content API v2 のベース URL
pub const BASE_URL: &str = "https://api.box.com/2.0";
/// アップロード用のベース URL（本番のみ置換される）。
const UPLOAD_BASE_URL: &str = "https://upload.box.com/api/2.0";

/// 一覧・メタデータ取得で要求するフィールド。
///
/// `modified_at` と `content_modified_at` の**両方**を要求する。読むのは後者だが、
/// `web_link` はそれを持たず前者へフォールバックするため（#1847。`models.rs` 参照）。
const ITEM_FIELDS: &str = "id,name,type,size,modified_at,content_modified_at,created_at";
/// [`CloudProvider::resolve_virtual_path`] の祖先チェーン補完で要求するフィールド（#1778）。
///
/// **一覧（[`ITEM_FIELDS`]）とは分ける。** `path_collection` は 1 件ごとに祖先の配列を抱えるので、
/// 1 ページ 1000 件返る `list_page` に足すと応答が丸ごと膨らむ。補完は 1 件ずつの要求なので、
/// そちらにだけ載せる。サイズ・日時は所在の組み立てに要らないので落としてある。
const ANCESTOR_FIELDS: &str = "id,name,type,path_collection";
/// 外部オープン（[`CloudProvider::browser_url`]）が要求するフィールド（#1859）。
///
/// **要るのは種別だけ。** URL は id と種別だけで決まり、名前・サイズ・日時は使わない。
/// `path_collection` を積んだ [`ANCESTOR_FIELDS`] を使い回すと、1 回開くたびに祖先の配列を
/// 引くことになる。
const BROWSER_FIELDS: &str = "id,type";
/// 1 ページあたりの取得件数（Box の上限）。
const PAGE_LIMIT: u64 = 1000;
/// 検索（#1301）で要求するフィールド。
///
/// 一覧と違い **`path_collection` を足す**。検索は任意の深さから項目を返すので、
/// 「場所」列（#1303）に出す所在を `parent` 1 段だけでは組み立てられない。
const SEARCH_FIELDS: &str =
    "id,name,type,size,modified_at,content_modified_at,created_at,path_collection";

/// 検索（#1301）の 1 ページあたり取得件数。`/search` の上限は 200 で、一覧の 1000 より小さい。
const SEARCH_PAGE_LIMIT: u64 = 200;
/// 検索の offset 上限。これを超える要求は Box が 400 で拒否する。
const SEARCH_MAX_OFFSET: u64 = 10_000;

/// アカウントのルート（id [`ROOT_ID`]）のアプリ側の綴り。ツリー・アドレス欄・タグ集約が
/// 出しているのと同じ値で、Box が返すロケール依存の名前はここへ揃える
/// （[`account_root_display_name`]）。
const ROOT_DISPLAY_NAME: &str = "Box";

// ─── HTTP ユーティリティ ──────────────────────────────────────────────────────

/// Box API レスポンスのステータスを確認し、エラーの場合はエラーを返す。
pub(crate) async fn check_box_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    check_rest_response(response, |r, status| async move {
        let body = r
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", e));
        AppError::BoxError(format!("{}: HTTP {} - {}", context, status, body))
    })
    .await
}

/// 受け取ったパスから Box の item_id を取り出す。
///
/// 一覧アイテムの `FileItem.path` は `box://{id}` 形式で生成されるため、コピー元・削除・
/// リネーム等でこの形式のまま渡ってくることがある。スキームを剥がして裸の id を返す。
/// ナビゲーション経由（`VirtualPath::to_fs_path()`）の裸 id はそのまま返す（no-op）。
pub(crate) fn extract_file_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix("box://").unwrap_or(&s).to_string()
}

/// [`SystemTime`] を Box の `content_modified_at`（RFC 3339）へ直す。表現できない値なら `None`。
///
/// **秒未満を落とすこと**（#1847）。Box は秒未満を含む綴りを受け付けず、`2019-07-08T09:10:11.123Z`
/// のような値に 400 `not a valid rfc 3339 formatted date` を返す（実測 2026-08-24）。Google Drive の
/// [`to_drive_time`] が逆に秒未満まで渡すのは、あちらの `modifiedTime` がミリ秒を持ち読み側が
/// それを保持するため（#1845）——**同じ「保つ」でも、丸めるべき側と丸めてはいけない側がある**。
///
/// 読み取り側（`parse_box_time`）が受ける Box の値は常に秒精度なので、読んで書き戻すだけの操作で
/// 値が変わることはない。丸めが効くのは、利用者がタイムスタンプ変更ダイアログで秒未満を持つ値を
/// 指定した場合と、ローカルから運んだ日時を書き戻す場合（#1827）。
///
/// 丸めるのは**書式の側 1 か所**（`SecondsFormat::Secs`）。`from_timestamp` にも 0 を渡して
/// 二重に落とすと、どちらを壊しても出力が変わらない——変異が両方とも素通りする。秒未満は
/// ここまで運んでおいて、綴りにするところで落とす。
///
/// [`to_drive_time`]: crate::infrastructure::google_drive_filesystem
fn to_box_time(t: SystemTime) -> Option<String> {
    let since_epoch = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    chrono::DateTime::from_timestamp(since_epoch.as_secs() as i64, since_epoch.subsec_nanos())
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// `upload.box.com` のアップロード用ベース URL を導出する。
///
/// 本番では `https://api.box.com/2.0` → `https://upload.box.com/api/2.0` に置換する。
/// テストでは `base_url` がモックサーバー URL のため置換は no-op となり、同一サーバーへ
/// アップロードが向かう（Google Drive writer と同方針）。
pub(crate) fn upload_base(base_url: &str) -> String {
    base_url.replace(BASE_URL, UPLOAD_BASE_URL)
}

/// Box のアイテム種別＝**エンドポイントの族**（#1858）。
///
/// Box の id は種別を持たず、取得も更新も削除もコピーも族ごとに URL が分かれる。しかも
/// アプリが受け取るのは `box://{id}` だけで種別を運んでいないので、**当たるまで順に試す**しかない。
/// 試す順と「最後まで 404 だったときの答え」を 1 か所に集めたのが [`try_item_kinds`]。
#[derive(Clone, Copy)]
enum ItemKind {
    File,
    Folder,
    /// ブックマーク。Box Web から普通に作れて一覧に並ぶ（#1858）。
    WebLink,
}

impl ItemKind {
    /// URL のリソース部（`/{segment}/{id}`）。
    fn segment(self) -> &'static str {
        match self {
            ItemKind::File => "files",
            ItemKind::Folder => "folders",
            ItemKind::WebLink => "web_links",
        }
    }

    /// `DELETE` に付けるクエリ。フォルダーだけ配下ごと消す指定が要る。
    ///
    /// **ワイルドカードで受けない。** 族を足したときに「配下を持つか」を既定で答えてしまうと、
    /// 配下を持たない種別へ `recursive=true` を引きずるか、その逆になる。網羅させて、
    /// 新しい族はここで決めさせる。
    fn delete_query(self) -> &'static str {
        match self {
            ItemKind::Folder => "?recursive=true",
            ItemKind::File | ItemKind::WebLink => "",
        }
    }
}

/// 種別不明の id に対して試す順（`files` 先行）。更新・削除・コピーが使う。
///
/// **`WebLink` は必ず最後**（#1858）。ブックマークは稀なので、ここに 3 族目を足しても
/// ファイル 1 往復・フォルダー 2 往復は据え置きで、増えるのは web_link のときだけ。
const KINDS_FILE_FIRST: [ItemKind; 3] = [ItemKind::File, ItemKind::Folder, ItemKind::WebLink];
/// 種別不明の id に対して試す順（`folders` 先行）。[`fetch_entry`] が使う。
const KINDS_FOLDER_FIRST: [ItemKind; 3] = [ItemKind::Folder, ItemKind::File, ItemKind::WebLink];
/// 更新日時の書き換え（[`CloudProvider::update_modified_time`]）だけが使う 2 族（#1858）。
///
/// **`WebLink` を入れてはならない。** `PUT /web_links/{id}` に `content_modified_at` を載せると
/// **200 を返すが黙って無視される**（実測 2026-08-24・#1847）ので、ここに足すと「成功と出るのに
/// 変わらない」という #1828 と同じ形になる。web_link は
/// [`CloudProvider::update_modified_time`] が [`AppError::Unsupported`] へ落とす。
const KINDS_TIMESTAMP: [ItemKind; 2] = [ItemKind::File, ItemKind::Folder];

/// `kinds` の順に要求を撃ち、**404 なら次の族へ**進む（#1858）。
///
/// 404 で次へ進むのは「その族の URL では見つからない」だけで、他の族で見つかる余地があるため。
/// **最後の族まで 404 なら [`AppError::PathNotFound`]** を返す——ここを
/// [`check_box_response`] に通すと Box の生 JSON を載せた `BoxError` になり、「消えた項目」と
/// 「Box 側の異常」が同じ顔をする。
///
/// 載せるのは裸の id ではなく `box://{id}`。この値は「パスが見つかりません: {message}」として
/// **利用者にそのまま出る**ので、[`FileItem::path`](crate::domain::file_system::FileItem::path) と
/// 同じ綴りにする——裸の数字だけでは何を指しているのか読み取れない。
///
/// 継続の判定は**残りがあるかどうか**で行う。先頭の族名を決め打ちで書くと（3 族に増える前の形）、
/// 族を足したときに最後の腕が黙って握り潰される。
fn item_not_found(id: &str) -> AppError {
    AppError::PathNotFound(format!("box://{id}"))
}

async fn try_item_kinds<F, Fut>(
    kinds: &[ItemKind],
    id: &str,
    context: &str,
    send: F,
) -> Result<reqwest::Response, AppError>
where
    F: Fn(ItemKind) -> Fut,
    Fut: Future<Output = Result<reqwest::Response, AppError>>,
{
    let mut rest = kinds.iter();
    while let Some(&kind) = rest.next() {
        let resp = send(kind).await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            if !rest.as_slice().is_empty() {
                continue; // その族には無い → 次の族で試す
            }
            return Err(item_not_found(id));
        }
        return check_box_response(resp, context).await;
    }
    // 空の `kinds` を渡されたときの終端。「全族 404」の答えはループの中にある。
    Err(item_not_found(id))
}

/// `kinds` の順に `GET /{kind}/{id}` を試して `BoxEntry` を返す。
///
/// Box は id だけでは種別を判別できず取得エンドポイントが分かれるため、当たるまで順に試す
/// （[`try_item_kinds`]）。`web_link` は `fields=` に `size` / `content_modified_at` を含めても
/// 返さないが、[`BoxEntry`] の既定（0 / `None` → `modified_at` へフォールバック）で吸収できる
/// （実測 2026-08-24・#1858）。`path_collection` は返るので所在の補完もそのまま効く。
///
/// **試す族は呼び出し側が渡す**（#1859）。一覧・メタデータは折り返しの多いフォルダーを
/// 先に当てたいが、外部オープン（[`CloudProvider::browser_url`]）はディレクトリを弾いた
/// 後から呼ばれるのでファイル先行のほうが往復が減る。既定を持たせると、増えた呼び出し口が
/// 自分に合わない順を黙って引く。
async fn fetch_entry(
    http: &CloudHttp<'_>,
    kinds: &[ItemKind],
    id: &str,
    fields: &str,
) -> Result<BoxEntry, AppError> {
    let resp = try_item_kinds(kinds, id, "get_entry", |kind| {
        let url = format!(
            "{}/{}/{}?fields={}",
            http.base_url,
            kind.segment(),
            id,
            urlencoding::encode(fields),
        );
        async move {
            http.client
                .get(&url)
                .bearer_auth(http.token)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))
        }
    })
    .await?;
    resp.json()
        .await
        .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))
}

/// `kinds` の順に `PUT /{kind}/{id}` を試し、JSON ボディで属性を更新する。
/// rename（`name`）・move（`parent.id`）・更新日時（`content_modified_at`）で共用する。
///
/// **試す族は呼び出し側が渡す**（#1858）。rename / move は 3 族すべてに効くが、更新日時だけは
/// `web_links` を外さなければならない（[`KINDS_TIMESTAMP`] 参照）。
async fn update_item(
    http: &CloudHttp<'_>,
    kinds: &[ItemKind],
    id: &str,
    body: &serde_json::Value,
    context: &str,
) -> Result<(), AppError> {
    try_item_kinds(kinds, id, context, |kind| {
        let url = format!("{}/{}/{}", http.base_url, kind.segment(), id);
        async move {
            http.client
                .put(url)
                .bearer_auth(http.token)
                .json(body)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))
        }
    })
    .await
    .map(|_| ())
}

/// その id が `web_link`（Box のブックマーク）か（#1847 レビュー P2）。
///
/// 本命の要求が失敗したときだけ呼ぶ。**存在しない id と「在るが files でも folders でもない
/// id」を区別する**ためのもので、前者は元のエラーのまま、後者は `Unsupported` へ落とす。
///
/// 判定できないとき（通信失敗・その他のステータス）は `false`。元のエラーを保つほうが安全で、
/// 「非対応」と言い切るには web_link だと確かめられている必要がある。
///
/// **[`CloudHttp`] ではなく素の 3 つを取る**（#1864）。`open_read` の判定はダウンロード
/// スレッド（`'static` のクロージャ）で走るので、借用の束を持ち込めない。同じ判定を 2 つ
/// 書き分けると、片方だけ綴りが変わっても出力が同じで気付けない。
pub(crate) async fn is_web_link(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    id: &str,
) -> bool {
    let Ok(resp) = client
        .get(format!("{}/web_links/{}", base_url, id))
        .bearer_auth(token)
        .send()
        .await
    else {
        return false;
    };
    resp.status().is_success()
}

/// 409 の本文が `code == "item_name_in_use"`（同じ親に同名の項目がある）か（#2627）。
/// 文字列の部分一致ではなく JSON の `code` フィールドで判定する。
fn is_item_name_in_use_body(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["code"].as_str().map(|c| c == "item_name_in_use"))
        .unwrap_or(false)
}

/// ごみ箱の項目を元の親へ戻す（`POST /{kind}/{id}`、#2713）。
///
/// 実測 2026-10-21: 成功は 201（id 不変・フォルダーは中身ごと）。元の親に同名があれば 409
/// `item_name_in_use`、親もごみ箱にあれば 400、すでに生きている項目へは 403。
/// [`try_item_kinds`] は 404 以外を [`check_box_response`] へ通して 409 / 403 を区別できないので、
/// 「404 なら次の族、全族 404 なら [`item_not_found`]」の規則だけを守る専用ループにしている。
async fn restore_trashed_item(http: &CloudHttp<'_>, id: &str) -> Result<(), AppError> {
    let mut rest = KINDS_FILE_FIRST.iter();
    while let Some(&kind) = rest.next() {
        let resp = http
            .client
            .post(format!("{}/{}/{}", http.base_url, kind.segment(), id))
            .bearer_auth(http.token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            if !rest.as_slice().is_empty() {
                continue; // その族には無い → 次の族で試す
            }
            return Err(item_not_found(id));
        }
        if status.is_success() {
            return Ok(());
        }
        if status == reqwest::StatusCode::CONFLICT {
            let body = resp.text().await.unwrap_or_default();
            if is_item_name_in_use_body(&body) {
                // 元の親に同名がある。ごみ箱側の名前を添える（取れなければ id）。
                let name = trashed_item_name(http, kind, id)
                    .await
                    .unwrap_or_else(|| format!("box://{id}"));
                return Err(AppError::AlreadyExists(name));
            }
            return Err(AppError::BoxError(format!(
                "restore: HTTP {status} - {body}"
            )));
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            // 外で戻された項目へ POST すると 403。いま生きているなら目的は達している。
            if item_is_active(http, kind, id).await {
                return Ok(());
            }
        }
        return check_box_response(resp, "restore").await.map(|_| ());
    }
    Err(item_not_found(id))
}

/// `GET /{kind}/{id}/trash?fields=name` でごみ箱内の項目名を取る。
async fn trashed_item_name(http: &CloudHttp<'_>, kind: ItemKind, id: &str) -> Option<String> {
    let resp = http
        .client
        .get(format!(
            "{}/{}/{}/trash?fields=name",
            http.base_url,
            kind.segment(),
            id
        ))
        .bearer_auth(http.token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: serde_json::Value = resp.json().await.ok()?;
    v["name"].as_str().map(str::to_string)
}

/// `GET /{kind}/{id}?fields=item_status` が 200 で `active`（ごみ箱の外で生きている）か。
async fn item_is_active(http: &CloudHttp<'_>, kind: ItemKind, id: &str) -> bool {
    let Ok(resp) = http
        .client
        .get(format!(
            "{}/{}/{}?fields=item_status",
            http.base_url,
            kind.segment(),
            id
        ))
        .bearer_auth(http.token)
        .send()
        .await
    else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    resp.json::<serde_json::Value>()
        .await
        .ok()
        .is_some_and(|v| v["item_status"].as_str() == Some("active"))
}

/// マルチパート simple upload を実行し、作成・更新されたファイルのレスポンスを返す。
/// `attributes` を渡すと multipart の `attributes` パートとして先に送る（新規作成用）。
///
/// 新規作成（`attributes` あり）で同名が既にあると Box は 409 `item_name_in_use` を返し、既存の
/// 中身は変わらない（実測 2026-10-13）。これは `AppError::AlreadyExists(name)` にする（#2627）。
async fn multipart_upload(
    http: &CloudHttp<'_>,
    url: &str,
    attributes: Option<serde_json::Value>,
    bytes: Vec<u8>,
) -> Result<BoxUploadResult, AppError> {
    let created_name = attributes
        .as_ref()
        .and_then(|a| a["name"].as_str())
        .map(str::to_string);
    let mut form = reqwest::multipart::Form::new();
    if let Some(attrs) = attributes {
        form = form.text("attributes", attrs.to_string());
    }
    form = form.part(
        "file",
        reqwest::multipart::Part::bytes(bytes).file_name("file"),
    );
    let resp = http
        .client
        .post(url)
        .bearer_auth(http.token)
        .multipart(form)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
    let resp = if resp.status() == reqwest::StatusCode::CONFLICT {
        let body = resp
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", e));
        return Err(match created_name {
            Some(name) if is_item_name_in_use_body(&body) => AppError::AlreadyExists(name),
            _ => AppError::BoxError(format!("upload: HTTP 409 Conflict - {}", body)),
        });
    } else {
        check_box_response(resp, "upload").await?
    };
    resp.json()
        .await
        .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))
}

/// chunked upload セッションを開始し、セッション情報（id・part_size・実エンドポイント）を返す。
pub(crate) async fn create_upload_session(
    http: &CloudHttp<'_>,
    file_id: &str,
    file_size: u64,
) -> Result<BoxUploadSession, AppError> {
    let url = format!(
        "{}/files/{}/upload_sessions",
        upload_base(http.base_url),
        file_id
    );
    let body = serde_json::json!({ "file_size": file_size });
    let resp = http
        .client
        .post(&url)
        .bearer_auth(http.token)
        .json(&body)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
    let resp = check_box_response(resp, "create_upload_session").await?;
    resp.json()
        .await
        .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))
}

// ─── CloudProvider 実装 ──────────────────────────────────────────────────────

/// 検索ヒットの所在を、検索起点から見た相対表示パスへ組む（#1301 / #1303）。
/// 起点直下なら `None`（「場所」列は空欄）。
///
/// Box の検索結果は id しか返さず、`path_collection`（ルートから直接の親まで）が唯一の
/// 手掛かり。**起点 id より後ろの名前だけ**を繋ぐ——起点自身とその上を含めると、利用者が
/// 見ている場所より上の階層まで列に出る。
///
/// **名前をそのままセグメントとして渡す**（#1645）。`path_collection` は名前が既に離散して
/// いるので、連結してから割り直す必要がない——連結した文字列を割る形は、名前に区切りを含める
/// FS で境界を失う（[`RelativeLocation`] を参照）。
///
/// # 起点がチェーンに無いときは「絶対所在」にする（#1819）
///
/// `ancestor_folder_ids` の外から返る結果は、実アカウントへのプローブでは**一度も観測でき
/// なかった**——`ancestor_folder_ids=X` は X 自身すら返さず、返る結果はすべてルート
/// （id `0`）から起点を通るチェーンを持ち、`path_collection.total_count` と `entries` の
/// 長さも一致した（切り詰め無し）。Box の API リファレンスは `path_collection` を
/// "starting at the root" とだけ書き、切り詰めやコラボレーターでの見え方は**何も保証して
/// いない**ので、腕そのものは残す。
///
/// **残すが `None` にはしない。** `None` は「場所＝検索起点そのもの」を表す既存の契約
/// （`item_model::compute_roles`）なので、起点の配下でない項目にそれを返すと「起点直下に
/// ある」と黙って言うことになる。綴りが違うより悪い。
///
/// 返すのは [`RelativeLocation::absolute`] の**絶対所在**で、相対所在
/// （[`RelativeLocation::new`]）にはしない。理由は 2 つあり、どちらも表示だけの話ではない。
///
/// 1. **頭はフォルダー名ではない。** Box が `path_collection` の先頭に返すルート名は
///    アカウントのロケール依存で（実測では `すべてのファイル`、英語アカウントでは
///    `All Files`）、ツリー・アドレス欄・タグ集約が出す `Box` と食い違う。
///    [`account_root_display_name`] を通して綴りを 1 つに揃える。**頭がアカウントのルート
///    とは限らない**（ごみ箱 = id `1`。#1821）が、そのときは Box が返した名前をそのまま置く
///    ——`None` は「所在＝起点そのもの」で塞がっており、揃える相手のアプリ側の綴りも無い。
///    名前が空の頭は id で代替する。空文字の頭は絶対所在を相対所在へ落としてしまい、
///    同じ「起点そのもの」の嘘へ回り込むため。
/// 2. **相対のまま渡すと階層再現コピーが宛先に作ってしまう。** 相対所在は表示専用ではなく、
///    階層再現コピー / 移動（#1645）が宛先の下に切るサブフォルダーの列そのもの
///    （`TransferSource::with_rel_dir`）。ルートから始まる絶対チェーンを相対として渡すと、
///    宛先に `すべてのファイル\…` というフォルダーが実際に作られる。絶対所在は
///    `placement_segments` が明示的に落とすので、この誤配置が構造として起きない（#1772）。
fn search_relative_dir(entry: &BoxEntry, base_id: &str) -> Option<RelativeLocation> {
    let entries = &entry.path_collection.as_ref()?.entries;
    let names_from = |from: usize| -> Vec<Arc<str>> {
        entries[from.min(entries.len())..]
            .iter()
            .map(|p| p.name.as_str())
            .filter(|n| !n.is_empty())
            .map(Arc::from)
            .collect()
    };
    // 所在フォルダーの正規ロケーション（#1947）。名前の列とは別の材料で、`id:name` の対が
    // 要る場所の限定（#1455）の判定に使う。組めなければ `None` のままでよい——後段は
    // 基点で代表する側へ倒れる。
    let location = search_parent_location(entries);
    match entries.iter().position(|p| p.id == base_id) {
        Some(i) => RelativeLocation::new(names_from(i + 1), CLOUD_LOCATION_SEPARATOR)
            .map(|r| r.with_location(location)),
        None => {
            let head = entries.first()?;
            let head_name = match account_root_display_name(head) {
                Some(app_name) => app_name,
                // 空文字を渡すと [`RelativeLocation::absolute`] は**相対所在へ落ちる**
                // （`new` と同じ扱い）。頭より下が無ければそのまま `None`＝「所在は起点
                // そのもの」に化けるので、綴りが違うどころではない嘘になる（#1819）。
                // `name` は `#[serde(default)]` なので応答が欠けば空になりうる。名乗れない
                // ときは id を出して、**絶対所在であること**だけは保つ。
                None if head.name.is_empty() => head.id.as_str(),
                None => head.name.as_str(),
            };
            RelativeLocation::absolute(head_name, names_from(1), CLOUD_LOCATION_SEPARATOR)
                .map(|r| r.with_location(location))
        }
    }
}

/// 検索ヒットの**所在フォルダー**の正規ロケーション（#1947）。組めないなら `None`。
///
/// `path_collection` はルートから直接の親までなので、チェーンの全体がそのまま所在フォルダー
/// を指す。[`BoxProvider::resolve_virtual_path`] と同じ規則で組む——**頭がアカウントのルート
/// であることまで確かめる**（#1821。ごみ箱は id `1` を頭に持ち、同じ形のチェーンが返る）。
/// ルートまで揃わないチェーンは組まない: 途中から始まる絶対パスは自己整合してしまい、
/// 受け取り側の照合では気付けないまま「そこにある」と嘘をつく（#1778）。
///
/// 頭の綴りを [`account_root_display_name`] で揃えるのは表示のためではない。この値は
/// 場所の限定（#1455）と**接頭辞一致で突き合わせる**ので、ロケール依存の
/// `すべてのファイル` が混ざると一致しなくなる。
fn search_parent_location(entries: &[BoxParent]) -> Option<VirtualPath> {
    let root_name = account_root_display_name(entries.first()?)?;
    let mut chain: Vec<(String, String)> = Vec::with_capacity(entries.len());
    chain.push((ROOT_ID.to_string(), root_name.to_string()));
    chain.extend(entries[1..].iter().map(|p| (p.id.clone(), p.name.clone())));
    Some(VirtualPath::Box { segments: chain })
}

/// Box 固有点を実装する provider。
///
/// Box はフラット id 系（`box://{id}`、ルート `"0"`）で、id だけでは file/folder を判別
/// できないため、取得・更新・削除・コピーの各操作で `/folders`↔`/files` の 404
/// フォールバックを行う。ページングは offset + total_count、アップロードは
/// session API（可変 part_size）＋ [`BoxChunkStrategy`](crate::infrastructure::chunk_uploader::BoxChunkStrategy)。
/// これらの差異を provider 内に隠蔽し、共通ボディ（件数ループ・全ページ収集・ブリッジ）は
/// [`RestCloudFileSystem`] が担う。
pub struct BoxProvider;

impl CloudProvider for BoxProvider {
    fn create() -> Self {
        BoxProvider
    }

    fn base_url(&self) -> String {
        BASE_URL.to_string()
    }

    // ─── 読み取り操作 ─────────────────────────────────────────────────────

    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let folder_id = extract_file_id(parent);
        // フラット id 系の cursor は offset を文字列で載せる（None は最初のページ = 0）。
        let offset: u64 = cursor.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);

        let url = format!(
            "{}/folders/{}/items?fields={}&limit={}&offset={}",
            http.base_url,
            folder_id,
            urlencoding::encode(ITEM_FIELDS),
            PAGE_LIMIT,
            offset,
        );
        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        let resp = check_box_response(resp, "list_children").await?;
        let page: BoxFolderItems = resp
            .json()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))?;

        let items: Vec<FileItem> = page.entries.iter().map(|e| e.to_file_item()).collect();
        let fetched = page.offset + page.entries.len() as u64;
        let next = if page.entries.is_empty() || fetched >= page.total_count {
            None
        } else {
            Some(fetched.to_string())
        };
        Ok((items, next))
    }

    /// `GET /2.0/search` は `ancestor_folder_ids` で配下限定検索ができるので、起点は問わない。
    fn supports_search(&self, _base: &Path, query: &SearchQuery) -> bool {
        query.server_search_needle().is_some()
    }

    /// 検索の 1 ページ（offset ページネーション）。
    ///
    /// **`content_types` を内容条件の有無で切り替える。** 既定は名前・説明・本文・コメント・
    /// タグの全部が対象で、名前だけの検索でも本文一致が混ざる。名前条件は `SearchMatcher` で
    /// 再照合されるため誤って出ることはないが、無駄な往復とページ送りが増える。
    ///
    /// **offset は 10000 で頭打ち**（超えると Box が 400 を返す）。そこまで来たら打ち切る——
    /// 400 を出して検索全体を失敗させるより、取れた分を返して止まるほうが実害が小さい。
    async fn search_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        base: &'a Path,
        query: &'a SearchQuery,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let offset: u64 = cursor.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);
        let needle = query.server_search_needle().unwrap_or_default();
        let content_types = if query.content.is_empty() {
            "name"
        } else {
            "name,file_content"
        };

        let url = format!(
            "{}/search?query={}&ancestor_folder_ids={}&content_types={}&fields={}&limit={}&offset={}",
            http.base_url,
            urlencoding::encode(needle),
            urlencoding::encode(&extract_file_id(base)),
            urlencoding::encode(content_types),
            urlencoding::encode(SEARCH_FIELDS),
            SEARCH_PAGE_LIMIT,
            offset,
        );
        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        let resp = check_box_response(resp, "search").await?;
        let page: BoxSearchResults = resp
            .json()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))?;

        let base_id = extract_file_id(base);
        let items: Vec<FileItem> = page
            .entries
            .iter()
            .map(|e| {
                let item = e.to_file_item();
                item.with_relative_dir(search_relative_dir(e, &base_id))
            })
            .collect();
        let fetched = page.offset + page.entries.len() as u64;
        let next = if page.entries.is_empty()
            || fetched >= page.total_count
            || fetched > SEARCH_MAX_OFFSET
        {
            None
        } else {
            Some(fetched.to_string())
        };
        Ok((items, next))
    }

    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let id = extract_file_id(path);
        let entry = fetch_entry(http, &KINDS_FOLDER_FIRST, &id, ITEM_FIELDS).await?;
        Ok(entry.to_file_item())
    }

    // ─── 書き込み操作 ─────────────────────────────────────────────────────

    /// **名前は割り戻さない**（#1855）。Box は名前に `/` `\` を許さないので Drive のような
    /// 実害は無いが、**弾くのはサーバーの仕事**——連結した綴りを割り戻す形だと、その名前が
    /// 400 で拒まれる代わりに黙って別の親（存在しない id）を指すことになる。名前は
    /// [`create_file`](Self::create_file) と同じくそのまま送る。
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
            "parent": { "id": parent_id },
        });
        let resp = http
            .client
            .post(format!("{}/folders", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        let resp = check_box_response(resp, "create_dir").await?;
        let entry: BoxEntry = resp
            .json()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))?;
        // 新しく割り当てられた実 id を返す（クロス FS コピーの親に使う）。
        Ok(PathBuf::from(entry.id))
    }

    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        // Box はメタデータのみのファイル作成エンドポイントを持たないため、空の本体を
        // simple upload して実 id を得る（その後 `open_write` が新バージョンを送る）。
        let parent_id = extract_file_id(parent_path);
        let url = format!("{}/files/content", upload_base(http.base_url));
        let attributes = serde_json::json!({
            "name": base_name,
            "parent": { "id": parent_id },
        });
        let result = multipart_upload(http, &url, Some(attributes), Vec::new()).await?;
        let entry =
            result.entries.into_iter().next().ok_or_else(|| {
                AppError::BoxError("create_file: empty upload response".to_string())
            })?;
        Ok(PathBuf::from(entry.id))
    }

    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        // `server_side_ops_preserve_modified_time()` が `true` なので常に `None` が渡る（#1847）。
        // 呼び出し側は現在値を引く往復も払わない——`PUT {name}` は読み側の
        // `content_modified_at` を保つ（進むのは読まない `modified_at` だけ。実測 2026-08-24）。
        // Google Drive はここが逆で、`name` を載せた PATCH が `modifiedTime` を現在時刻へ
        // 進めるため値を載せ直す必要がある（#1845）。
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let id = extract_file_id(target);
        let body = serde_json::json!({ "name": new_name });
        // 3 族すべてに効く。`PUT /web_links/{id}` に `name` を載せると 200（実測 2026-08-24・#1858）。
        update_item(http, &KINDS_FILE_FIRST, &id, &body, "rename").await
    }

    // `deletes_permanently` は既定の false のまま。Box の `DELETE /files|folders|web_links/{id}` は
    // trash 行き（enterprise 設定次第）で、恒久削除には trash の purge が別途要るため（#862）。
    // **web_link も同じ**（実測 2026-08-24・#1858: `DELETE /web_links/{id}` の 204 のあと
    // `GET /web_links/{id}/trash` が `item_status:"trashed"` と 30 日後の `purged_at` を返す）。
    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        let id = extract_file_id(path);
        try_item_kinds(&KINDS_FILE_FIRST, &id, "delete", |kind| {
            let url = format!(
                "{}/{}/{}{}",
                http.base_url,
                kind.segment(),
                id,
                kind.delete_query(),
            );
            async move {
                http.client
                    .delete(url)
                    .bearer_auth(http.token)
                    .send()
                    .await
                    .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))
            }
        })
        .await
        .map(|_| ())
    }

    /// `DELETE` はごみ箱行きで、復元は id 不変の `POST /{kind}/{id}`（実測 2026-10-21）。
    /// 復元の鍵は入力パスそのもの。
    fn trashes_restorably(&self) -> bool {
        true
    }

    /// `delete_one` と同じ DELETE（ごみ箱行き）。id が変わらないので入力パスが鍵になる。
    async fn trash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<Option<PathBuf>, AppError> {
        self.delete_one(http, path).await?;
        Ok(Some(path.to_path_buf()))
    }

    async fn untrash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        _src: &'a Path,
        trash: &'a Path,
        _cancel: Option<&'a AtomicBool>,
    ) -> Result<(), AppError> {
        restore_trashed_item(http, &extract_file_id(trash)).await
    }

    /// `recursive=true` を付けない `DELETE /folders/{id}` は空でないと 409 `folder_not_empty`
    /// を返す（#2029）ので、そのまま原語に乗る。ファイル id を渡された場合は `folders` の
    /// URL では見つからず 404 になり、フォルダー以外を消さない。
    async fn remove_empty_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        let id = extract_file_id(path);
        let resp = http
            .client
            .delete(format!("{}/folders/{}", http.base_url, id))
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        check_box_response(resp, "remove_empty_dir").await?;
        Ok(EmptyDirRemoval::Removed)
    }

    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        // `server_side_ops_preserve_modified_time()` が `true` なので常に `None` が渡る（#1847）。
        // **載せる必要が無い**——実測 2026-08-24: コピー先の `content_modified_at`（読み側が採る値）
        // はコピー元から自動継承され、`POST /files/{id}/copy` の body に別の日時を載せても
        // 201 で受理されたうえで**無視される**（継承が勝つ）。フォルダーのコピーでも同じ。
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let id = extract_file_id(src);
        let parent_id = extract_file_id(dest_parent);
        let mut body = serde_json::json!({ "parent": { "id": parent_id } });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        // 族ごとに撃ち直すので、ボディは借用で渡す（`Fn` クロージャからは動かせない）。
        let body = &body;
        try_item_kinds(&KINDS_FILE_FIRST, &id, "copy_item", |kind| {
            let url = format!("{}/{}/{}/copy", http.base_url, kind.segment(), id);
            async move {
                http.client
                    .post(url)
                    .bearer_auth(http.token)
                    .json(body)
                    .send()
                    .await
                    .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))
            }
        })
        .await
        .map(|_| ())
    }

    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        // `copy_one` と同じ理由で常に `None` が渡る（#1847）。別名での移動が送る
        // `PUT {parent, name}` でも `content_modified_at` は保たれる（実測 2026-08-24）。
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let id = extract_file_id(src);
        let dest_id = extract_file_id(dest_parent);
        // 移動は親 id の付け替え。Box は単一親のため `parent.id` を更新するだけ。
        // 「両方残す」（#801）の別名は同じ PUT の `name` に載せて 1 往復で済ませる。
        let mut body = serde_json::json!({ "parent": { "id": dest_id } });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        // 3 族すべてに効く。`PUT /web_links/{id}` は `parent` 単独でも `parent`+`name` でも
        // 200（実測 2026-08-24・#1858）。
        update_item(http, &KINDS_FILE_FIRST, &id, &body, "move").await
    }

    /// フラット id 系なので合成パスは有効な id にならない。子を列挙して名前一致を引く
    /// （`resolve_existing` と同じ手段・#1153）。
    ///
    /// 照合は完全一致ではなく [`name_equivalence`](CloudProvider::name_equivalence) の規則
    /// （Box は大小非区別）で行う。完全一致だと、既存 `Report.txt` に `report.txt` を送っても
    /// 「衝突なし」と読んでしまい、確認を出さないまま Box 側の 409（`item_name_in_use`）で
    /// 失敗する——つまり**普通の衝突で確認が迂回される**。
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        let equivalence = self.name_equivalence();
        let key = equivalence.name_key(name);
        let mut cursor: Option<String> = None;
        loop {
            let (page, next) = self.list_page(http, dir, cursor.take()).await?;
            if let Some(found) = page
                .into_iter()
                .find(|i| equivalence.name_key(&i.name) == key)
            {
                return Ok(Some(found));
            }
            match next {
                Some(c) => cursor = Some(c),
                None => return Ok(None),
            }
        }
    }

    /// 更新日時を書き換える（#1847）。
    ///
    /// 読み側が採っている `content_modified_at`（`models.rs`）をそのまま `PUT` する。#1846 の
    /// 時点で「書き込む口はあるが読んでいる値は動かせない」として非対応だったのは、読み側が
    /// `modified_at`（クライアントから指定できないサーバー側の最終更新時刻）だったため。
    /// 読み側を移したことで、**書ける口と読む値が同じフィールドになった**。
    ///
    /// [`update_item`] を通すのでファイル・フォルダーの両方に効く（`PUT /files/{id}` → 404 →
    /// `PUT /folders/{id}`）。フォルダーにも効くことは実測済み（2026-08-24）。
    ///
    /// **`web_link`（Box のブックマーク）だけは対応できないので `Unsupported` へ落とす**
    /// （レビュー P2）。`timestamp_change_support()` は FS 単位でしか宣言できないため、一覧に
    /// 混ざる web_link を選んでもダイアログは更新日時を有効にする。そこで
    /// [`update_item`] の files→folders は**両方 404**（実測: `f_{id}` / `d_{id}` が見つからない）
    /// になり、実体は在るのに「見つからない」という**嘘のエラー**で終わっていた。
    ///
    /// **ここだけ試す族が 2 つ**（[`KINDS_TIMESTAMP`]）。改名・移動・削除・コピーは #1858 で
    /// `web_links` を 3 族目に足したが、更新日時は足せない——理由は次の段落のとおりで、
    /// **同じ `update_item` を通る操作でも「web_link に届くか」は操作ごとに違う**。
    ///
    /// 判定は失敗した後にだけ走るので、成功経路の往復は増えない。
    ///
    /// **`/web_links/{id}` へ振り分ける案は採らない。** 実測 2026-08-24: `content_modified_at` を
    /// 載せた `PUT /web_links/{id}` は **200 を返すが応答にそのフィールドが無く、`modified_at` は
    /// その PUT で「今」へ進む**——つまり黙って無視される。ここへ通すと「成功と出るのに変わらない」
    /// になり、#1828 が `Ok(())` を捨てたのと同じ形（しかも指定と逆向きに進む）になる。
    /// **書ける口があるかではなく、読んでいる値が動くかで決める**（#1846）。
    async fn update_modified_time<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
        mtime: SystemTime,
    ) -> Result<(), AppError> {
        let id = extract_file_id(path);
        let rfc3339 = to_box_time(mtime)
            .ok_or_else(|| AppError::InvalidPath("Invalid timestamp".to_string().into()))?;
        let body = serde_json::json!({ "content_modified_at": rfc3339 });
        match update_item(http, &KINDS_TIMESTAMP, &id, &body, "update_modified_time").await {
            // 成功経路には 1 往復も足さない。種別を見に行くのは**失敗した後**だけ。
            //
            // **エラーの型では絞らない。** 最後の族まで 404 だと `PathNotFound` になるが、
            // それは #1858 で `try_item_kinds` へ寄せた結果であって、ここが頼ってよい契約ではない
            // ——族の並びが変われば型も変わる。文字列に "404" を探す形も Box のエラー本文の
            // 綴りに依存する。**失敗したこと**だけを条件にして、種別の確認そのものに判定させる。
            Err(e) => {
                if is_web_link(http.client, http.base_url, http.token, &id).await {
                    Err(AppError::Unsupported)
                } else {
                    Err(e)
                }
            }
            ok => ok,
        }
    }

    // ─── I/O ──────────────────────────────────────────────────────────────

    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        super::reader::open_read(http, path)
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

    /// Box は同一フォルダー内の名前を**大小に加えて分音記号も非区別**で一意にする（#1162）。
    ///
    /// 根拠は Box Community の Box スタッフによる明言:
    /// 「File/folder names are case-insensitive (no distinction between "a" and "A") and
    /// accent-insensitive (no distinction between "a" and "ă")」
    /// <https://community.box.com/end-user-forum-26/using-pinyin-in-filenames-3217>
    ///
    /// 大小だけの宣言（#1153 の到達点）では、既存 `Test.txt` に `tèst.txt` を送っても
    /// 「衝突なし」と読み、**上書き確認を出さないまま** Box の 409（`item_name_in_use`）で
    /// 失敗していた。畳む範囲は
    /// [`NameEquivalence::IgnoreCaseAndAccents`](crate::domain::file_system::NameEquivalence)
    /// の注記どおり結合分音記号のみで、Box の実装より粗くならないようにしてある。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::IgnoreCaseAndAccents
    }

    /// 同一判定は id で行う。`box://{id}` と裸 id（ナビゲーション経由）が混在するため、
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

    /// `create_file` は同名があると 409 `item_name_in_use` を返し、既存の中身を変えない
    /// （実アカウントの生 API プローブ、2026-10-13）。#2627。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn requires_create_before_write(&self) -> bool {
        // Box はファイル本体への書き込み前に、`create_file` で実 id を取得する必要がある。
        true
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // 読み側が `content_modified_at` を採るようになり、その値は `PUT` で動かせる（#1847）。
        // 作成日時は不可——`content_created_at` はフォルダーで `content_modified_at` に連動して
        // 動いてしまい、独立に指定できるものではない（`models.rs` の `created_at` 参照）。
        crate::domain::file_system::TimestampSupport::ModifiedOnly
    }

    fn server_side_ops_preserve_modified_time(&self) -> bool {
        // `content_modified_at` は copy で元の値が自動継承され、`PUT {name}`（改名）でも
        // `PUT {parent, name}`（別名での移動）でも保たれる（実測 2026-08-24）。出所を引く
        // 往復は無用なので、`copy_one` / `move_one` / `rename` には `None` が渡る。
        true
    }

    /// `box://{id}` から Box Web の URL を合成する（#858 / #1859）。
    ///
    /// **種別をサーバーに訊いてから組む。** Box の Web URL は id だけで決まるが、経路は
    /// 種別ごとに厳密で、取り違えると Box 内の 404 ページになる（実測 2026-08-26・#1859:
    /// ブックマークの id を `/file/` に載せると「お探しのページが見つかりません。」）。
    /// `box://{id}` は種別を運ばないので、**この経路には**1 往復で確かめる以外に区別する手が
    /// 無い——Google Drive の同名メソッドが `webViewLink` を引くのと同じ判断で、**実行経路は
    /// 1 往復を払える**。往復を持てないパスコピー（#863）は列挙が載せた
    /// [`FileItem::subkind`](crate::domain::file_system::FileItem::subkind) を読む（#1873）。
    /// 綴りへの写像はどちらも
    /// [`BoxItemKind::from_item`](crate::domain::cloud_web_url::BoxItemKind::from_item) 1 つ。
    ///
    /// 族の順は**ファイル先行**。ここへ来るのは `open_directly` がディレクトリを弾いた後
    /// なので、ほぼ常に 1 往復で当たる。ブックマークだけ 3 往復になるが、
    /// 「稀な族を最後に置く」のは #1858 が置いた順そのもの。
    ///
    /// **UI スレッドが 1 往復ぶん止まる**のは承知のうえ（`open_directly` から同期で呼ばれる）。
    /// Google Drive の `browser_url` が既に同じ形で、利用者が明示的に Enter / ダブルクリック
    /// した直後の 1 要求に限られる。合成へ戻すと種別を知る手が無くなる。
    ///
    /// **`false` 決め打ちをやめたことで前提が 1 つ減る。** 以前は「実行経路にディレクトリは
    /// 来ない」という*呼び出し側の性質*に寄りかかっており、`.url` 解決（#1063）のような
    /// 別経路が Box を扱い始めた途端にフォルダーが `/file/{id}` に化ける形だった。
    fn browser_url(&self, fs: &RestCloudFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        let id = extract_file_id(path);
        if id.is_empty() {
            return Err(AppError::BoxError(format!(
                "No Box item id in path: {}",
                path.display()
            )));
        }
        let entry = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_entry(&http, &KINDS_FILE_FIRST, &id, BROWSER_FIELDS).await
        })??;
        Ok(crate::domain::cloud_web_url::box_web_url(
            &id,
            entry.web_url_kind(),
        ))
    }

    fn resolve_existing(
        &self,
        fs: &RestCloudFileSystem<Self>,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        // 合成パスは有効な id にならず `exists` が常に false になるため、子を列挙して名前
        // 一致を引き、その **実 id** を返す。判定手段を 1 つに保つため探索そのものは
        // 非同期版の `find_existing` に持たせ、こちらはその同期ラッパーにする（#1153）。
        block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            Ok(self
                .find_existing(&http, dir, name)
                .await?
                .map(|i| PathBuf::from(extract_file_id(&i.path))))
        })?
    }

    /// 単一セグメントの Box パス（アドレスバー直接入力・タグの付与キー）に**ルートまでの
    /// 祖先チェーン**を補完する（#1778）。
    ///
    /// # `/folders` 決め打ちをやめた（#1778）
    ///
    /// 以前は `/folders/{id}` を直に叩いていたので、**ファイルでは 404 になって素通ししていた**。
    /// タグの主対象はファイル（`box://{id}` が付与キー）なので、それでは所在が埋まらない。
    /// 種別に依らず引ける [`fetch_entry`]（`/folders` → 404 → `/files`）へ寄せる。
    ///
    /// # 深さに依らず 1 回の取得
    ///
    /// `path_collection` がルートから直接の親までを 1 応答で返す。段ごとに親を引き直す
    /// Google Drive 側と違い、取得はここだけで閉じる（検索の所在組み立て
    /// [`search_relative_dir`] が使っているのと同じ材料）。ただし [`fetch_entry`] は種別を
    /// 判別できないぶん `/folders` → 404 → `/files` と最大 2 リクエスト撃つので、**ファイルでは
    /// HTTP は 2 回**になる（深さには依らない）。
    ///
    /// # 頭がアカウントのルートでなければ組まない（#1821）
    ///
    /// `path_collection` が**在ること**は「ルートまで揃っていること」を意味しない。Box の
    /// 構造上の擬似ルートは `0` だけでなく**ごみ箱が id `1`** で、そちらを頭に持つチェーンが
    /// 同じ形で返る（`GET /{folders|files}/{id}/trash`）。頭を見ずに組むと、下の
    /// `path_collection` 欠落と同じ「途中から始まる絶対所在」を自分で作ることになる
    /// ——しかも自己整合するので受け取り側の照合では気付けない。
    fn resolve_virtual_path(
        &self,
        fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        let VirtualPath::Box { ref segments } = path else {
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

        let entry = match block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_entry(&http, &KINDS_FOLDER_FIRST, &item_id, ANCESTOR_FIELDS).await
        })
        .ok()
        .and_then(|r| r.ok())
        {
            Some(e) => e,
            None => return path,
        };

        // `path_collection` を要求したのに返らないのは想定外の応答。**部分的なチェーンは
        // 組まない**——ルートまで揃わない所在は「途中から始まる絶対パス」になり、
        // 自己整合してしまうので受け取り側の照合でも気付けない（#1778）。
        let Some(collection) = entry.path_collection else {
            return path;
        };

        // 頭がアカウントのルートであることまで確かめる（#1821）。ごみ箱（id `1`）を頭に
        // 持つチェーンはここで落ち、所在は空欄へ倒れる——「ごみ箱にあるので所在を言えない」
        // は嘘ではないが、`Box` から始まる所在をでっち上げるのは嘘になる。
        let Some(root_name) = collection
            .entries
            .first()
            .and_then(account_root_display_name)
        else {
            return path;
        };

        let mut chain: Vec<(String, String)> = Vec::with_capacity(collection.entries.len() + 1);
        chain.push((ROOT_ID.to_string(), root_name.to_string()));
        chain.extend(
            collection.entries[1..]
                .iter()
                .map(|p| (p.id.clone(), p.name.clone())),
        );
        chain.push((item_id, entry.name));
        VirtualPath::Box { segments: chain }
    }
}

/// 祖先チェーンの**頭がアカウントのルートであることを確かめて**、アプリ側の綴りを返す。
/// ルート以外が頭なら `None`。
///
/// Box が `path_collection` で返すルート名はツリーやアドレス欄が出している `Box` と食い違う。
/// しかも**アカウントのロケール依存**で、実測では `すべてのファイル`、英語アカウントでは
/// `All Files` になる（#1819）。**同じ場所の綴りを 2 通りにしない**のがここの役目——所在の
/// 照合（`tag_aggregate_filesystem::item_location_of`）はアドレス欄の綴りと突き合わせるので、
/// 揃っていなければ所在ごと空欄に倒れる。
///
/// # 頭がルートとは限らない（#1821）
///
/// **Box の構造上の擬似ルートは `0` だけではない。** ごみ箱は id `1` で、`path_collection` の
/// 頭にはロケール依存の名前（実測 `ごみ箱`、英語アカウントでは `Trash`）で現れる。
/// `is_plain_child_name` を満たす普通の名前なので、下流の検査でも気付けない。
///
/// だから「頭＝ルート」を暗黙の前提にはできない。**戻り値を `Option` にして、頭がルートで
/// なかったときの答えを呼び出し側に書かせる**——答えは呼び出し口ごとに違う。
///
/// - [`BoxProvider::resolve_virtual_path`] が組むのは [`VirtualPath`]＝同一性と遷移先を持つ値。
///   ルートまで揃わないチェーンは**組まずに入力のまま返す**
///   （`docs/dev/development/cloud_storage_providers.md` の契約）。
/// - [`search_relative_dir`] が組むのは表示専用の [`RelativeLocation`]。`None`（＝所在は起点
///   そのもの）へは倒せず（#1819）、揃える相手のアプリ側の綴りも**無い**（ごみ箱の UI がまだ
///   無いので、ここで綴りを決めると存在しない機能の文言を先に決めることになる）。そこで
///   Box が返した名前をそのまま「割り戻せない頭」として置く。
fn account_root_display_name(head: &BoxParent) -> Option<&'static str> {
    (head.id == ROOT_ID).then_some(ROOT_DISPLAY_NAME)
}
