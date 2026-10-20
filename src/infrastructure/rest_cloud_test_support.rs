//! フラット id 系 REST provider（Box / Google Drive）共通の契約テストハーネス（#711）。
//!
//! [`RestCloudFileSystem`] へ移植した後、Box と Google Drive の `tests.rs` には同名・同型の
//! テストが並ぶようになった。ボディは「モックサーバーに 1 応答を積む → provider か FS を
//! 1 回呼ぶ → 結果を照合する」まで一致していて、違うのは URL パターンと JSON の綴りだけ。
//! その綴りを [`RestCloudProviderCase`] に落とし、契約の側をここへ一本化する。
//!
//! Dropbox も同じ [`RestCloudFileSystem`] だが、id ではなくパスでアイテムを指すため
//! ここの契約（`scheme://{id}` の正規化・id を返す作成系）には乗らない。**ケース記述を要さない
//! [`assert_timestamp_declaration_matches_implementation`] だけは 3 provider 共通**で、
//! 宣言と実装の対応は provider の形に依らない規約だから（#1846）。
//!
//! 名前は同じでも**中身が同型でない**ものは、意図的に各 `tests.rs` へ残してある。
//! `test_resolve_virtual_path_fills_parent_chain` は `VirtualPath` の variant が
//! provider ごとに別で構築も分解もできず、`test_resolve_existing_matches_name` は
//! Google Drive 側が「見つからない」を別テストへ分けていて応答の形も違う。
//! 無理に畳むと引数と分岐だけが増えて、何を約束しているのか読めなくなる。
//!
//! 同期版と非同期版に分かれているのは、FS レベルの API が内部で `block_on_async` を使う
//! ため。tokio ランタイムの中から呼ぶとネストしてハングするので、`#[tokio::test]` から
//! 呼べるのは provider レベルの [`assert_api_contract`] だけにしてある。

use crate::domain::auth::ServiceType;
use crate::domain::file_system::{FileType, collect_directory};
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

// ─── ハーネスが固定で期待する値 ───────────────────────────────────────────────
//
// フィクスチャ本文はこれらの id / 名前 / サイズを綴ったものでなければならない。

/// 一覧応答に入れるフォルダーの id と名前。
const DIR_ID: &str = "11";
const DIR_NAME: &str = "docs";
/// 一覧応答に入れるファイルの id・名前・サイズ。
const FILE_ID: &str = "22";
const FILE_NAME: &str = "memo.txt";
const FILE_SIZE: u64 = 42;
/// ページングのフィクスチャが 1 ページ目・2 ページ目で返す名前。
const PAGE1_NAME: &str = "a";
const PAGE2_NAME: &str = "b";
/// `create_file` が払い出す id。
const CREATED_FILE_ID: &str = "77";
/// `copy_one` のコピー元 id とコピー後の名前。
const COPY_SRC_ID: &str = "10";
const COPY_NEW_NAME: &str = "copy.txt";
/// `copy_one` へ渡す出所の更新日時（#1835）。`2001-02-03T04:05:06Z` の epoch 秒で、
/// **転送時刻と一目で見分けが付く過去**であることに意味がある（現在時刻に近い値だと、
/// provider が黙って `now` を入れても本文の照合が通ってしまう）。
fn modified_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106)
}
/// [`modified_time`] の日付部分。綴り（RFC 3339 / epoch 秒）は provider ごとに違うので、
/// 本文の照合はここだけを見る。
const MODIFIED_DATE: &str = "2001-02-03";
/// [`modified_time`] の Unix 秒。日付を**クエリ**で運ぶ provider（pCloud の `mtime=`）の照合に使う。
const MODIFIED_EPOCH: &str = "981173106";
/// `extract_file_id` に渡す裸 id。
const BARE_ID: &str = "ABC123";

/// 1 エンドポイント分のモック応答。
pub struct EndpointFixture {
    /// `POST` するパス（`mockito` にはそのまま渡すので完全一致）。
    pub path: &'static str,
    /// 応答ステータス。作成系の 201 / 200 は provider ごとに違う。
    pub status: usize,
    /// 応答本文。
    pub body: &'static str,
}

/// 1 ページに収まる一覧応答。
pub struct ListPageFixture {
    /// 一覧要求にマッチする正規表現。
    ///
    /// **作成日時の要求フィールド（#1748）まで含めること。** mockito は `fields=` を解釈せず
    /// 本文をそのまま返すため、URL 側で要求を縛らないと、フィールドを落としても本文の
    /// `created_at` / `createdTime` が読めてしまい緑になる。マッチしなければ mockito は
    /// 501 を返すのでテストが落ちる。
    pub url_pattern: &'static str,
    /// [`DIR_ID`]/[`DIR_NAME`] のフォルダーと [`FILE_ID`]/[`FILE_NAME`]/[`FILE_SIZE`] の
    /// ファイルを 1 ページで返す本文。継続カーソルは含めないこと。
    pub body: &'static str,
    /// 上の本文が [`FILE_NAME`] に申告している更新時刻（UNIX 秒）。
    ///
    /// provider ごとに綴りも時間帯も違う（Box は `modified_at` のオフセット付き、
    /// Google Drive は `modifiedTime` の Z）ので、期待値は本文と一緒に持たせる。
    pub file_modified_epoch: u64,
    /// 上の本文が [`FILE_NAME`] に申告している**作成時刻**（UNIX 秒。#1748）。
    ///
    /// **[`file_modified_epoch`](Self::file_modified_epoch) と違う値にすること。** 同値だと
    /// `created := last_modified` の取り違えが値の一致で緑になる。
    pub file_created_epoch: u64,
}

/// 2 ページに分かれる一覧応答。1 ページ 1 件で、名前は [`PAGE1_NAME`]/[`PAGE2_NAME`]。
pub struct PaginationFixture {
    pub page1_pattern: &'static str,
    pub page1_body: &'static str,
    pub page2_pattern: &'static str,
    pub page2_body: &'static str,
}

/// ハーネスに渡す 1 provider 分の情報。
pub struct RestCloudProviderCase {
    /// 失敗メッセージに出す provider 名（`"Box"` / `"Google Drive"`）。
    pub label: &'static str,
    /// `AuthConfig` の組み立てに使う（BYO 方式は `client_secret` が要る）。
    pub service_type: ServiceType,
    /// 仮想パスのスキーム接頭辞（`"box://"` / `"gdrive://"`）。
    pub path_scheme: &'static str,
    /// provider の `extract_file_id`。モジュール private なので関数ポインタで受け取る。
    pub extract_file_id: fn(&Path) -> String,
    /// 一覧の親フォルダー id（ルート）。
    pub root_id: &'static str,
    /// 作成 / コピー先の親フォルダー id。
    pub write_parent_id: &'static str,
    pub list: ListPageFixture,
    pub pagination: PaginationFixture,
    pub create_file: EndpointFixture,
    pub copy_one: EndpointFixture,
}

impl RestCloudProviderCase {
    /// `scheme://{id}` 形式の仮想パス。
    fn virtual_path(&self, id: &str) -> PathBuf {
        PathBuf::from(format!("{}{}", self.path_scheme, id))
    }
}

fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// モックサーバー URL を注入した FS を作る。
fn test_fs<P: CloudProvider>(case: &RestCloudProviderCase, url: &str) -> RestCloudFileSystem<P> {
    let auth_service = auth_service_with_token("dummy_token", case.service_type);
    RestCloudFileSystem::<P>::new(auth_service).with_base_url(url)
}

/// 同期文脈（`#[test]`）から呼ぶ契約。純粋関数と FS レベルの API を見る。
pub fn assert_contract<P: CloudProvider>(case: &RestCloudProviderCase) {
    assert_extract_file_id(case);
    assert_list_directory_paginates::<P>(case);
}

/// 非同期文脈（`#[tokio::test]`）から呼ぶ契約。provider レベルの単位操作を見る。
pub async fn assert_api_contract<P: CloudProvider>(case: &RestCloudProviderCase) {
    assert_list_page_maps_entries::<P>(case).await;
    assert_create_file_returns_id::<P>(case).await;
    assert_copy_one_file::<P>(case).await;
    assert_timestamp_declaration_matches_implementation::<P>(
        case.label,
        &case.virtual_path(COPY_SRC_ID),
    )
    .await;
}

/// `timestamp_change_support()` の宣言と `update_modified_time` の実装が**対**であること
/// （#1846）。
///
/// **ケース記述を要さないので Dropbox からも呼べる。** このハーネスの他の契約は
/// `scheme://{id}` を前提にしていて Dropbox は乗らないが、宣言と実装の対応は provider の形に
/// 依らない規約なので、3 provider すべてが同じ 1 本を通る。ここを provider ごとの `tests.rs` へ
/// 書き写すと、#1828 と #1846 で 2 度踏んだ「片方だけ直して割れる」がテスト側で再発する。
///
/// 両側を見る:
///
/// - 宣言が `None`: `Err(AppError::Unsupported)` を返し、**1 往復も払わない**
///   （catch-all を `expect(0)` で見張る）。`Ok(())` で黙って成功すると、宣言を読まずに
///   呼んだ経路が「変更できた」と受け取る（#1828 が接続型で捨てた形）。
/// - 宣言が `None` 以外: 渡した日時を**載せて送り**、成功すること。本文の綴りは provider ごとに
///   違う（Drive は `modifiedTime` の RFC 3339）ので、[`MODIFIED_DATE`] が本文のどこかに
///   現れることだけを見る。載せずに送る実装は、どの catch-all にも一致せず 501 で落ちる。
pub async fn assert_timestamp_declaration_matches_implementation<P: CloudProvider>(
    label: &str,
    path: &Path,
) {
    use crate::domain::error::AppError;
    use crate::domain::file_system::TimestampSupport;

    // provider が使いうる動詞を網羅する。mockito はメソッドを完全一致で見るため、
    // `Matcher::Any` で覆えるのはパスだけ。
    const METHODS: [&str; 5] = ["GET", "PUT", "POST", "PATCH", "DELETE"];

    let declares_none = P::create().timestamp_change_support() == TimestampSupport::None;
    let mut server = Server::new_async().await;
    let mut mocks = Vec::new();
    for method in METHODS {
        let mock = server.mock(method, Matcher::Any);
        let mock = if declares_none {
            mock.expect(0)
        } else {
            mock.match_body(Matcher::Regex(MODIFIED_DATE.to_string()))
                .with_status(200)
                .with_body(PERMISSIVE_BODY)
        };
        mocks.push(mock.create_async().await);
        if !declares_none {
            // 日付を本文でなく**クエリ**（Unix 秒）で運ぶ provider（pCloud の `mtime=`）の受け皿。
            // 本文の日付と同じく「渡した日時が要求に載っている」ことだけを見る。
            mocks.push(
                server
                    .mock(method, Matcher::Regex(format!("mtime={MODIFIED_EPOCH}")))
                    .with_status(200)
                    .with_body(PERMISSIVE_BODY)
                    .create_async()
                    .await,
            );
        }
    }
    // 更新日時を書く前に対象のメタデータを引く provider（pCloud は親と名前を `stat` で得る）の
    // ための受け皿。**`any_mock_matched` の対象に入れない**——これに当たっただけでは日時を
    // 載せて送ったことにならない（引くだけで書かない実装を緑にしてしまう）。
    let _lookup = if declares_none {
        None
    } else {
        Some(
            server
                .mock("GET", Matcher::Regex(r"^/stat\?".to_string()))
                .with_status(200)
                .with_body(PERMISSIVE_BODY)
                .create_async()
                .await,
        )
    };

    let url = server.url();
    let client = client();
    let provider = P::create();
    let result = provider
        .update_modified_time(
            &CloudHttp {
                client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            path,
            modified_time(),
        )
        .await;

    if declares_none {
        assert!(
            matches!(result, Err(AppError::Unsupported)),
            "{label}: 宣言が None なら update_modified_time は Unsupported を返すべき: {result:?}"
        );
        for mock in mocks {
            mock.assert_async().await;
        }
    } else {
        result.unwrap_or_else(|e| {
            panic!("{label}: 宣言した provider は出所の日時を載せて送るべき: {e:?}")
        });
        assert!(
            any_mock_matched(&mocks).await,
            "{label}: update_modified_time が要求を 1 件も送っていない"
        );
    }
}

/// 日時を書く要求の受け皿が返す本文。Box / Google Drive / Dropbox は本文を読まない。pCloud は
/// `result` を見て、`stat` からは `parentfolderid` と `name` を引く。
const PERMISSIVE_BODY: &str =
    r#"{"result":0,"metadata":{"name":"probe.txt","parentfolderid":1,"fileid":10}}"#;

/// [`assert_timestamp_declaration_matches_implementation`] 用。どれか 1 つでも一致したか。
async fn any_mock_matched(mocks: &[mockito::Mock]) -> bool {
    for mock in mocks {
        if mock.matched_async().await {
            return true;
        }
    }
    false
}

/// `extract_file_id` は仮想パスからスキームを剥がし、ナビゲーション経由で来る裸 id は
/// そのまま返す（#462）。
fn assert_extract_file_id(case: &RestCloudProviderCase) {
    let RestCloudProviderCase {
        label,
        extract_file_id,
        ..
    } = case;
    assert_eq!(
        extract_file_id(&case.virtual_path(BARE_ID)),
        BARE_ID,
        "{label}: 仮想パスのスキームを剥がすべき"
    );
    assert_eq!(
        extract_file_id(Path::new(BARE_ID)),
        BARE_ID,
        "{label}: 裸 id は no-op であるべき"
    );
}

/// `list_page` は 1 ページ分のアイテムを `FileItem` へ変換する。
///
/// folder / file の判別・サイズ・更新時刻・仮想パスまでを見る。全件が 1 ページに収まる
/// ときは継続カーソルを返さない。
async fn assert_list_page_maps_entries<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(case.list.url_pattern.to_string()))
        .with_status(200)
        .with_body(case.list.body)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = P::create();
    let (items, next) = provider
        .list_page(
            &CloudHttp {
                client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            Path::new(case.root_id),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: list_page should succeed: {e:?}"));

    assert_eq!(items.len(), 2, "{label}: 応答の 2 件がそのまま出るべき");
    assert_eq!(items[0].name, DIR_NAME, "{label}");
    assert_eq!(
        items[0].file_type,
        FileType::Directory,
        "{label}: フォルダーと判別すべき"
    );
    assert_eq!(
        items[0].path,
        case.virtual_path(DIR_ID),
        "{label}: フォルダーのパスも scheme 付きの実 id"
    );
    assert_eq!(items[1].name, FILE_NAME, "{label}");
    assert_eq!(
        items[1].file_type,
        FileType::File,
        "{label}: ファイルと判別すべき"
    );
    assert_eq!(items[1].size, FILE_SIZE, "{label}: サイズを申告すべき");
    assert_eq!(
        items[1].last_modified,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(case.list.file_modified_epoch)),
        "{label}: 更新時刻は時間帯まで解釈して UTC の同一時点になるべき"
    );
    assert_eq!(
        items[1].created,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(case.list.file_created_epoch)),
        "{label}: 作成時刻（#1748）を載せるべき"
    );
    assert_ne!(
        items[1].created, items[1].last_modified,
        "{label}: 作成日時と更新日時は別々に解決すべき（フィクスチャは別の時刻を申告している）"
    );
    assert_eq!(
        items[0].created, None,
        "{label}: 作成日時を申告しない項目は None のまま（列は `----`）"
    );
    assert_eq!(
        items[1].path,
        case.virtual_path(FILE_ID),
        "{label}: パスは scheme 付きの実 id"
    );
    assert_eq!(
        next, None,
        "{label}: 全件取得済みなら継続カーソルは無いべき"
    );
}

/// FS 経由の全ページ収集は、継続カーソルが尽きるまでページを進めて集約する
/// （汎用ループ + provider 固有のカーソル）。
fn assert_list_directory_paginates<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let mut server = Server::new();
    let _p0 = server
        .mock(
            "GET",
            Matcher::Regex(case.pagination.page1_pattern.to_string()),
        )
        .with_status(200)
        .with_body(case.pagination.page1_body)
        .create();
    let _p1 = server
        .mock(
            "GET",
            Matcher::Regex(case.pagination.page2_pattern.to_string()),
        )
        .with_status(200)
        .with_body(case.pagination.page2_body)
        .create();

    let fs = test_fs::<P>(case, &server.url());
    let items = collect_directory(&fs, Path::new(case.root_id))
        .unwrap_or_else(|e| panic!("{label}: pagination should collect all pages: {e:?}"));

    assert_eq!(items.len(), 2, "{label}: 2 ページ分が集約されるべき");
    assert_eq!(items[0].name, PAGE1_NAME, "{label}");
    assert_eq!(items[1].name, PAGE2_NAME, "{label}");
}

/// `create_file` は空ファイルを作成し、新しい実 id を返す。
async fn assert_create_file_returns_id<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", case.create_file.path)
        .with_status(case.create_file.status)
        .with_body(case.create_file.body)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = P::create();
    let id = provider
        .create_file(
            &CloudHttp {
                client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            Path::new(case.write_parent_id),
            "a.txt",
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: create_file should succeed: {e:?}"));

    assert_eq!(
        id,
        PathBuf::from(CREATED_FILE_ID),
        "{label}: 応答が払い出した実 id を返すべき"
    );
}

/// `copy_one` はファイルを複製する。コピー元は `scheme://{id}` で渡る。
async fn assert_copy_one_file<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", case.copy_one.path)
        .with_status(case.copy_one.status)
        .with_body(case.copy_one.body)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = P::create();
    provider
        .copy_one(
            &CloudHttp {
                client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            &case.virtual_path(COPY_SRC_ID),
            Path::new(case.write_parent_id),
            Some(COPY_NEW_NAME),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: copy_one should succeed for file: {e:?}"));

    // エンドポイントにコピー元 id が入るため、スキームを剥がし損ねるとここで落ちる。
    m.assert_async().await;

    assert_copy_one_carries_modified_time::<P>(case).await;
}

/// 更新日時の変更に対応すると**宣言した** provider は、`copy_one` が受け取った出所の更新日時を
/// リクエストへ載せること（#1835）。ただし**サーバー側が勝手に保つと宣言した provider は逆に、
/// 載せてはならない**（#1847）。
///
/// サーバーサイドのコピーは新しいオブジェクトを作るので、既定では載せなければ日時はコピー時刻に
/// なる。「変えられる」と宣言しておきながらコピーでだけ黙って転送時刻になるのは、宣言と実際の
/// 振る舞いが割れている状態で、#1828 でタイムスタンプの宣言と実装を対にしたのと同じ形。
///
/// 綴りは provider ごとに違う（Drive は `modifiedTime` の RFC 3339、Box は
/// `content_modified_at`）ので、**日付が本文のどこかに現れること**だけを見る。宣言が `None` の
/// provider には何も要求しない——反映する手段が無いのに送るほうが誤りになる。
///
/// **3 通りの宣言すべてに腕がある。** `server_side_ops_preserve_modified_time()` が `true` の側で
/// 「載せないこと」まで見るのは、そちらの宣言が
/// [`RestCloudFileSystem::declared_metadata`](super::rest_cloud_filesystem::RestCloudFileSystem)
/// の往復を省かせるため——載せる実装を残したまま宣言だけ立てると、省いた結果 `None` が送られて
/// 日時が消える。呼び出し側の省略と provider 側の実装は**対でしか正しくならない**。
async fn assert_copy_one_carries_modified_time<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let provider = P::create();
    if provider.timestamp_change_support() == crate::domain::file_system::TimestampSupport::None {
        return;
    }
    let preserves = provider.server_side_ops_preserve_modified_time();

    let mut server = Server::new_async().await;
    // 日付を含む本文だけを拾う囮を**先に**張る。mockito は作成順に照合するので、本文に日付が
    // 現れた要求はこちらへ吸われる。「載せる」側は囮が当たること、「保つ」側は当たらないこと
    // （`expect(0)`）で、同じ 1 つの観測点から逆向きの契約を測る。
    let mut carrying = server
        .mock("POST", case.copy_one.path)
        .match_body(Matcher::Regex(MODIFIED_DATE.to_string()))
        .with_status(case.copy_one.status)
        .with_body(case.copy_one.body);
    if preserves {
        carrying = carrying.expect(0);
    }
    let carrying = carrying.create_async().await;
    // 日付を含まない本文の受け皿。これが無いと「保つ」側の要求が 501 で落ちてしまい、
    // 「載せなかった」と「そもそも投げなかった」が区別できない。
    let plain = server
        .mock("POST", case.copy_one.path)
        .with_status(case.copy_one.status)
        .with_body(case.copy_one.body)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    provider
        .copy_one(
            &CloudHttp {
                client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            &case.virtual_path(COPY_SRC_ID),
            Path::new(case.write_parent_id),
            Some(COPY_NEW_NAME),
            // 保つと宣言した provider には呼び出し側が `None` しか渡さない（`declared_metadata` が
            // 往復を省く）。ここでもその契約どおりの値を渡す——`Some` を渡して「無視すること」を
            // 見る形にすると、実装が値を捨てているだけなのか契約を守っているのかが区別できない。
            // この向きだと囮は「現在時刻などで勝手に埋めていないか」の検査にもなる。
            (!preserves).then(modified_time),
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: copy_one with a modified time should succeed: {e:?}"));

    carrying.assert_async().await;
    if preserves {
        plain.assert_async().await;
    }
}
