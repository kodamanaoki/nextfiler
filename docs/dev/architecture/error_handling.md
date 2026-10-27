# エラーハンドリング方針

NextFiler のエラー処理は、`AppError` を中心とした型安全な設計で統一されている。
`thiserror` でドメイン型エラーを定義し、`?` 演算子と `map_err` による伝播で各層の責任を明確に分離する。

実装: [`src/domain/error.rs`](../../../src/domain/error.rs)

---

## `anyhow` と `thiserror` の使い分け

| クレート | 用途 | 適用層 |
|---------|------|-------|
| `thiserror` | `AppError` の定義（型安全・パターンマッチ可能） | ドメイン層のみ |
| `anyhow` | **domain / application / infrastructure では使用禁止**。presentation の Win32 コントロール・ダイアログの生成関数の戻り値にだけ許容 | presentation のみ |

**ルール:** domain / application / infrastructure の関数シグネチャに `anyhow::Error` や `Box<dyn Error>` は使わない。
すべての `Result` は `Result<T, AppError>` とし、パターンマッチで全バリアントを処理できる状態を保つ。

**実態（2026-10 時点）:** `anyhow` が現れるのは presentation と、それを実装するテスト用モック（`src/tests/mocks/`）だけで、
domain / application / infrastructure には 1 件も無い。presentation の使用は、Win32 のコントロール／ダイアログを生成して
`HWND` を返す関数（`ViewFactory`、`DialogService` と各ダイアログの `show_*`、`control_builder`、`DialogHelper`）が中心で、
ウィンドウ生成の失敗に `anyhow!` で文脈を足している。`AppError` で表すべき失敗（ファイル操作・認証・パス）を
ここへ持ち込まないこと。

---

## `AppError` バリアント一覧

主なものを挙げる（網羅は `AppError` の定義を正典とする）。

| バリアント | フィールド | 使用場面 |
|-----------|----------|---------|
| `Io(io::Error)` | `#[from]` 自動変換 | `std::fs`・Win32 API の I/O 操作 |
| `PermissionDenied(String)` | パス情報 | 読み取り/書き込み権限なし |
| `PathNotFound(String)` | パス情報 | ファイル・ディレクトリが存在しない |
| `AlreadyExists(String)` | パス情報 | 同名ファイル・ディレクトリが存在 |
| `AuthenticationError(ErrorDetail)` | 詳細文（キー or 生文字列） | OAuth フロー失敗・トークン取得失敗 |
| `AuthenticationCancelled` | — | ユーザーが OAuth の同意画面で拒否・キャンセル（コールバックの `error=access_denied`）。生成元は `oauth_token_provider::outcome_into_result` の 1 か所。`AuthenticationError` と分けるのは surface が違うから——こちらは `Notice`（情報トースト）で、自分で押した「拒否」にモーダルを出さない（#1659） |
| `CredentialsNotConfigured(String)` | サービス名 | クラウド（OAuth）の client_id / client_secret 等が未登録。接続型 FS は下の `ConnectionNotRegistered` |
| `ConnectionNotRegistered(String)` | エンドポイント（`scheme://host:port`） | 接続型 FS（SFTP/FTP/WebDAV/S3/Seafile）の接続プロファイルまたは資格情報が未保存（#2720）。ナビゲーションはこの解決失敗を見て接続ダイアログへ誘導する |
| `ConnectionAmbiguous { endpoint, count }` | エンドポイント・件数 | 同じエンドポイントに接続が複数保存され、アドレスから選べない（S3 / Seafile。#2720） |
| `Unauthorized` | — | トークン無効・期限切れ（要再認証）。専用キー `error-unauthorized` を持つ（#1652 以前は `error-authentication` へ固定文言 `"Unauthorized"` を差し込んでいた） |
| `AuthorizationScopeInsufficient(String)` | サービス名 | アクセストークンのスコープ不足（要強制再同意。例: Google Drive 403 `ACCESS_TOKEN_SCOPE_INSUFFICIENT`） |
| `GoogleDriveNotDownloadable(Option<String>)` | 項目名（引けなければ `None`） | Drive 上にしか実体が無く**書き出しにも対応していない**項目のダウンロード（#1868。403 `fileNotDownloadable`）。スコープ不足と同じ 403 なので型で分ける。**名前の有無でキーを分ける**（PR#1876 レビュー P2）——空文字を差し込むと「「」は…」という壊れた文になる。#1874 で Google ドキュメント／スプレッドシート／スライド等は `export` で持ち出せるようになったので、**文言はそれらを名指ししない**（残るのはフォーム・サイト等） |
| `GoogleDriveExportTooLarge(Option<String>)` | 項目名（引けなければ `None`） | 書き出し（`files/{id}/export`）の 10 MB 上限超過（#1874。403 `exportSizeLimitExceeded`）。上の 2 つと**同じ 403 だが利用者の次の一手が違う**（再ログインでも諦めでもなく「ブラウザーから落とす」）ので、分けないと生 JSON になる |
| `InvalidPath(ErrorDetail)` | 詳細文（キー or 生文字列） | パース不能・形式不正なパス |
| `InvalidFileName(String)` | ファイル名 | OS が受け付けないファイル名 |
| `OperationCancelled` | — | ユーザーが進捗ダイアログをキャンセル |
| `ArchiveError(ErrorDetail)` | 詳細文（キー or 生文字列） | ZIP 読み書き失敗 |
| `ConfigError(String)` | エラーメッセージ | 設定ファイルの読み込み・パース失敗 |
| `Unknown(ErrorDetail)` | 詳細文（キー or 生文字列） | 原因不明（使用は最小限に） |
| `InternalError(ErrorDetail)` | 詳細文（キー or 生文字列） | Mutex 毒性など想定外の内部状態 |
| `SharePointError(String)` | エラーメッセージ | SharePoint Graph API エラー |
| `OneDriveError(String)` | エラーメッセージ | OneDrive Graph API エラー |
| `GoogleDriveError(String)` | エラーメッセージ | Google Drive REST API エラー |
| `DropboxError(String)` | エラーメッセージ | Dropbox REST API エラー |
| `BoxError(String)` | エラーメッセージ | Box REST API エラー |
| `Unsupported` | — | このファイルシステムで未実装の操作 |
| `ShellEnumUnsupported(String)` | 表示名 | シェル名前空間の項目が列挙に対応していない（解析名は解決できるのに列挙ハンドラーへバインドできない。#1572） |
| `RecycleBinItemNotOpenable` | — | ごみ箱の項目を開こうとした（#1672）。引数を持たないのは、渡ってくるのが `$R…` の内部表現で見せられる名前が無いため |
| `ExternalOpenFailed(String)` | URI スキーム | 外部アプリ／ブラウザーの起動失敗（Office 未インストール等、#857） |
| `ExternalOpenUnavailable` | — | 外部オープン先の URL をそもそも用意できない（Web URL を持たない FS、URL 解決失敗、#858） |
| `SmbConnectionError` | `message: ErrorDetail, win32_code: Option<u32>` | SMB 接続失敗（Win32 エラーコード付き） |
| `SmbAuthError` | `server: String` | SMB 認証失敗 |
| `SmbTimeout` | `server: String` | SMB 接続タイムアウト |
| `Unresolved(Arc<AppError>)` | 解決が失敗した理由 | その場所の `FileSystem` をまだ解決できていない（#1802）。前回終了時に開いていたクラウド／接続型のタブを、ログイン・接続の前に復元したときに出る。**唯一の生成元は `UnresolvedFileSystem`** |
| `FileSystemRetired(String)` | エンドポイント | 切断／削除で無効化済みの FS への操作（#1593）。`ConnectionNotRegistered` と違い接続ダイアログへ誘導しない（たった今手放した FS を、掴んだままの実行中ジョブが触りに来たときに出る）。`Recoverable` |
| `UnsupportedScheme(String)` / `UnsupportedUrl(String)` | スキーム部（`dropbox://`）/ URL 全体 | どのスキームにも対応しない `scheme://`、対応クラウドとして解釈できない `http(s)://`（#1302）。綴りを直しても直らないので `InvalidPath` と分ける |
| `SharingLinkHasNoChildren(String)` / `SharingLinkNotInAccount(String)` | 子の綴り / 共有リンク URL | 共有リンクの配下を名前で指した（#1808）／共有リンクが指す項目が自分のアカウントに無い（#1806） |
| `SearchUnsupported(ErrorDetail)` / `OverwriteUnsupported(String)` | ローカライズ済みの理由文 / 項目名 | 基底と条件の組では実行できない検索（#652 / #1301）、上書きに対応していない保存先への上書き（#1102 / #1124）。どちらも `Recoverable` |
| `UntrashableName(String)` | 名前 | ごみ箱へ送れない名前（末尾ピリオド等）を、ごみ箱送りとして削除しようとした（#1706）。恒久削除へ黙って倒さない |
| `ItemsNotDeleted(String)` / `ItemsNotDeletedAccessDenied(String)` / `ItemsNotDeletedInUse { names, apps }` | 消えなかった項目名（+ 保持者） | 削除で消えないまま残った項目（#1706 / #1450 / #1348）。シェルの削除は 1 件でも積めれば成功を返すため、残りを型で運ぶ。保持者を Restart Manager で名指しできたときは `InUse` |
| `FileInUse { name, apps }` | 名前 + 保持者 | シェルを通らない単一項目の作成・改名・削除が共有違反で失敗し、保持者を名指しできた（#1348） |
| `WriteAccessDenied(String)` | パス | シェルを通らないローカルの書き込みでアクセス拒否（#2343）。書き込み箇所でだけ `local_filesystem::write_denied` が作る（読み取りの拒否には使わない） |
| `ItemsNotTransferred(String)` / `UnaddressableDestination(String)` / `AclNotAdjusted(String)` | 項目名 / 宛先フォルダー名 / 項目名 | 転送されなかった項目（#1720）、宛先の祖先がシェルで指せない名前（#1720）、転送は終わったがアクセス権の調整だけ失敗（#1583） |
| `AttributesNotChanged` / `TimestampsNotChanged` / `TextNotConverted` | `{ names, cause, mixed }` | 属性変更（#2668）・タイムスタンプ変更（#2672）・テキスト変換（#1369）の部分失敗。名前一覧はトーストに入らないのでモーダル |
| `TextUndecodable` / `TextUnmappable` / `TextFileTooLarge` | 文字コード名・文字・上限 | テキスト変換（#1369）の個別の失敗 |
| `DecryptKeyUnavailable` | — | EFS 暗号化の解除がアクセス拒否で失敗（#2668）。昇格の案内は誤誘導になるため `WriteAccessDenied` と分ける |
| `ArchiveEntryTooLarge(String)` / `UnsupportedArchiveFormat(String)` | アーカイブ内パス / 書庫名 | 上限付き読み取りの上限超過（#1094）、展開できない形式（閲覧専用の形式、#1275） |
| `ArchivePasswordRequired(String)` / `ArchivePasswordIncorrect(String)` / `ArchiveIntegrityFailed(String)` / `ArchivePasswordUnsupportedFormat(String)` | 書庫名 / 形式ラベル | 暗号化書庫の鍵（#1397）。「鍵が要る」「鍵が違う」「復号後の整合性検査に失敗」を分けるのは、再プロンプトの可否と預かった鍵を捨てるかが変わるため。tar 系など鍵を掛けられない形式への作成要求（#1650） |
| `SplitTooManyParts(String)` / `SplitPartsMissing(String)` / `SplitPartsAmbiguous(String)` | サイズ表記 / パート名 | ファイル分割・結合（#868）の、パートが多すぎる・連番が欠けている・同名パートが複数ある。いずれも `Recoverable` |
| `RestoreFailed(usize)` / `RecycleBinDeleteFailed(usize)` | 件数 | ごみ箱からの復元で戻せなかった件数（#563 / #1326）、恒久削除で見つからなかった件数（#1600） |
| `ElevationFailed(String)` / `ElevationUntrusted` / `EditActionUnavailable` / `ShortcutTargetNotFound(String)` | Win32 の失敗理由 / — / — / 参照先 | 管理者としての起動の失敗・信頼できる実体が無い（#1360）、`edit` 動詞に応えるアプリの不在（#1886）、リンク切れ（#1054） |
| Link 系: `LinkPrivilegeRequired` / `HardLinkAcrossVolumes` / `LinkReplacesSource(String)` / `LinkReplaceKeptAside { .. }` / `LinkUndoIncomplete { .. }` | 項目名など | リンク作成（#1342）の特権不足・別ボリューム・リンク先自身の上書き（#2095）、上書きに失敗し退避した既存を戻せなかった（#2359）、Undo で消さずに残したリンク（#2369）。後ろ 2 つは利用者の項目の名前が変わっているのでモーダル |
| `NetworkUnreachable { server }` | サーバー名 | 列挙の前の到達性プローブで応答が無いと分かった（#1376）。再試行で直りうるので `Recoverable` |

各バリアントは `error.rs` の 3 メソッドを**唯一の写像源**として振る舞いが決まる。通知側
（`ErrorPresenter`）はこれらを再列挙しない。

- `message_key()` — Fluent i18n キーへの写像
- `message_args()` — メッセージへ差し込む名前付き引数（`{$message}` / `{$name}` / `{$names}` / `{$service}` / `{$server}` / `{$scheme}` など。引数名の網羅は `message_args()` を正典とする）。値は `ErrorDetail` で、**解決は表示時**
- `severity()` — 深刻度（`Notice` / `Recoverable` / `Blocking`）。通知経路（トースト / ダイアログ）の選択基準

### 包みは剥がしてから振り分ける（#1802）

`Unresolved` は「解決を経ずに掴んでいた」という**素性**を運ぶだけの包みで、利用者から見た
振る舞いは内側と同じ——上の 3 メソッドはすべて内側へ委譲する。同じ場所をアドレス欄へ直接
打ったときと文言が変わると、「タブから開いたときだけ違うことを言う」という #1802 そのものを
新しく作ることになる。

**バリアントで振り分ける判定は `AppError::root_cause()` を通すこと。** 素通しにすると、同じ
失敗がタブ経由のときだけ別の分岐へ行く（`presence_from_app_error` が実例で、包んだままだと
「確かに無い」が「判定不能」に化けて祖先へのフォールバックが効かなくなる）。

---

## payload に文言を書かない（#1652）

**バリアントが運ぶ payload は、カタログの `{$message}` などへ素のまま差し込まれてそのまま
画面に出る。** `error-search-unsupported = {$message}` に至っては本文まるごとが payload。
したがって payload に日本語（や英語）の文言を直書きすると、**どのロケールでもその言語のまま
出る**——`AppError::AuthenticationError("ブラウザーの起動に失敗しました")` は en ロケールで
`Authentication error: ブラウザーの起動に失敗しました` になる。

開発者が書く文言は必ずカタログを通す。詳細文は `error-detail-*` キーへ置き、**キーと引数のまま**
`ErrorDetail` で運ぶ。

```rust
// 固定の文言
Err(AppError::AuthenticationError(ErrorDetail::key(
    "error-detail-browser-launch-failed",
)))

// OS／外部由来のメッセージを添える場合。可変部は引数として渡す
Err(AppError::ArchiveError(ErrorDetail::key_with(
    "error-detail-temp-dir-create-failed",
    vec![("message", e.to_string())],
)))

// 訳す対象でない文字列（OS／外部 API 由来、パス、項目名）は Raw。`From<String>` /
// `From<&str>` があるので `.into()` で足りる。
Err(AppError::AuthenticationError(e.to_string().into()))
```

### 生成時に解決しない

`ErrorDetail::Localized` は**キーと引数だけ**を運び、解決は表示時（`ErrorPresenter::localize`）に
行う。生成時に `fl!` で解決してはいけない——言語変更は再起動なしで即時適用され
（`i18n::change_language`）、ジョブはワーカースレッドで走るので、**エラーを作った時点の言語と
画面に出す時点の言語は食い違いうる**。生成時に固定すると、外側のメッセージだけが新しい言語で
解決され、1 つの文の中で言語が混ざる。

この規約から 2 つの帰結が出る。

- **`domain` から i18n は呼べない**（`guide.md` 1.4）。したがって `thiserror` が生成する
  `Display` は解決せず、`ErrorDetail::Localized` は**キーをそのまま出す**。
- ゆえに **`e.to_string()` を利用者へ見せてはならない**。生のキーが画面に出る。ユーザー向けの
  文言は必ず `ErrorPresenter::localize`（または `localize_parts`）を通す。`Display` はログ専用。

`ErrorDetail::Localized` の**引数も `ErrorDetail`** で、入れ子にできる（#2363）。部分失敗を
包むバリアント（`AttributesNotChanged` / `TimestampsNotChanged` / `TextNotConverted` /
`ImageNotRotated` / `LinkReplaceKeptAside`）は、原因のエラーを `AppError::as_detail()` で
キーと引数のまま `{$cause}` へ差し込み、`ErrorPresenter::localize_detail` が内側まで同じ
ロケールで解決する。原因を `to_string()` で潰して差し込んではならない（生のキーが出る）。
`ErrorDetail::key_with` の引数は訳さない文字列なので `Raw` として運ばれる。

解決済みの文字列を**保持**する消費先も作らないこと。`ViewPlaceholder::Error` はキーと引数を
持ち、描画のたびに `ErrorPresenter::localize_parts` で解決する（文字列で持つと、言語を
切り替えても古い言語のまま貼り付く）。

### 縛り

| テスト | 何を落とすか |
| --- | --- |
| [`tests/error_message_i18n_test.rs`](../../../tests/error_message_i18n_test.rs) | `AppError::<バリアント>` / `ErrorDetail::<…>` に続く括弧の中に、日本語を含む文字列リテラルがあること |
| [`tests/error_locale_deferral_test.rs`](../../../tests/error_locale_deferral_test.rs) | 生成後に言語を切り替えたとき、外側と詳細文（包み型の `{$cause}` に入れ子になった原因を含む, #2363）が揃って追随しないこと |
| `error_detail_messages_are_translated_in_the_reference_locale`（`i18n.rs`） | en カタログの `error-detail-*` に日本語が残っていること |
| [`tests/error_message_key_catalog_test.rs`](../../../tests/error_message_key_catalog_test.rs) | `message_key()` が返すキーが ja / en のどちらかのカタログに無いこと（#1868）。**綴りを間違えても型は通り、実行時にそのエラーが出たときだけ壊れる**——`all_locales_have_identical_message_keys` は ja と en の一致しか見ないので、両方に無いキーは素通りする |

日本語リテラルの検査はバリアントで区別しない（一律）。`{$name}` / `{$path}` 系の payload は
データなので本来は日本語でもよいが、その区別を機械で持つと表が drift したときに黙って通る側へ
倒れるため、うるさく落ちる側を選んでいる。テストに日本語のデータを置きたいときは変数へ束縛して
渡す。

---

## エラー伝播パターン

### 1. `?` 演算子による自動伝播（基本）

同じ `AppError` を返す関数間では `?` で伝播する。

```rust
// application/auth_service.rs
pub fn start_login(&self, parent: Option<isize>) -> Result<AuthToken, AppError> {
    let token = self.provider.login(&self.config, parent)?;
    self.storage.save(&token)?;
    Ok(token)
}
```

### 2. `map_err` による型変換（infrastructure 層）

外部クレートのエラーを `AppError` に変換する。

```rust
// infrastructure/local_filesystem/crud.rs
std::fs::create_dir_all(parent).map_err(AppError::Io)?;

// infrastructure/auth/oauth_token_provider.rs
client.post(&url).send().await
    .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
```

`io::Error` は `#[from]` 属性があるため `AppError::Io` へ直接渡せる。
それ以外の外部クレート型は `.to_string()` でメッセージを取り出して変換する。

### 3. `ok_or_else` によるカスタムメッセージ付き変換

`Option` を `Result` に変換する際に文脈情報を付加する。

```rust
// infrastructure/local_filesystem/crud.rs
path.parent()
    .ok_or_else(|| AppError::InvalidPath("Invalid path: no parent".into()))?;
```

### 4. `match` による条件分岐（リトライ・フォールバック）

エラー種別に応じて処理を分岐する場合に使う。`Unauthorized` の自動リトライが典型例。

```rust
// infrastructure/graph_filesystem.rs（GraphFileSystem::list_directory）
// 再試行するのは SharePoint だけ（P::should_refresh_on_unauthorized()）
let items = if P::should_refresh_on_unauthorized()
    && matches!(result, Err(AppError::Unauthorized))
{
    self.auth_service.force_refresh()?;
    block_on_async(self.list_directory_async(path))??
} else {
    result?
};
```

---

## 層ごとの責務

```
Infrastructure 層
  std::io::Error ──map_err──> AppError::Io
  reqwest::Error ──map_err──> AppError::AuthenticationError
  zip::Error     ──map_err──> AppError::ArchiveError
        ↓ ? 演算子

Application 層
  Result<T, AppError> を ? で呼び出し側へ伝播
  Unauthorized 等、層をまたぐ状態変化が必要な場合は match で処理
        ↓ ? 演算子

Presentation 層
  Err(e) を catch → ErrorPresenter::post_notify で投函し、配送先が severity に応じ
                   トースト / ダイアログを自動選択して表示
```

Infrastructure 層はエラーを **生成・変換** する。Application 層は基本的に **伝播** のみ行い、
Presentation 層が唯一エラーを **消費**（ユーザーへの表示）する。

---

## UIでのエラー表示方針

### 標準の入口 `ErrorPresenter::post_notify`

`AppError` のユーザー通知は原則
[`src/presentation/error_notification.rs`](../../../src/presentation/error_notification.rs) の
`ErrorPresenter::post_notify` に一本化する。呼び出し側は `AppError` を渡すだけで、トースト／
モーダルダイアログのどちらで表示するかは `AppError::severity()` から**自動的に決まる**
（判断基準は `severity()` へ集約し、呼び出し側は使い分けを判断しない）。

```rust
ErrorPresenter::post_notify(window, &crate::fl!("error-title-default"), &e);
```

**「表示」ではなく「投函」なのが要点**（#1957）。通知はモーダルダイアログになりうるし、
`MessageBoxW` も OS の中で投函済みの `AppMessage` を同じスレッドの `wnd_proc` へ配送するので、
`&mut WindowState` を握ったまま出すと排他参照が重なる（`tests/modal_dialog_borrow_test.rs`）。
`post_notify` は文言と severity まで解決してから [`AppMessage::NotifyUser`] を投函し、
`WindowState` には一切触らない——**通知が 1 メッセージ遅れて出る**代わりに、呼び出し元は
借用のことを考えなくてよい。

`AppError` を持たない通知（文言だけ）は `ErrorPresenter::post_message`。こちらは severity が
無いので常にモーダル。

配送先（`app_messages::notify_user`）は借用を「出す前／モーダル中」の 2 区間へ割り、経路の
選択そのものは `ErrorPresenter::notify_parts` の 1 か所にある。`title` はダイアログ経路でのみ
使われ、`toast_manager` が未設定（起動直後など）の場合はトースト対象の severity でも通知を
落とさずダイアログにフォールバックする。

> ダイアログの中（`WindowState` を借りていない文脈）から出すときは、投函を挟まず
> `notify_parts` を直に呼んでよい。そこは再入しても重なる借用が無い。

[`AppMessage::NotifyUser`]: ../../../src/presentation/windows/main_window/app_message.rs

### severity と表示経路の対応（`AppError::severity()`）

回復可能性を基準に 3 段階へ分類し、経路と結び付ける。**この表が唯一の使い分け方針**であり、
実体は `error.rs::severity()` が返す値と一致する。

| severity | 対象バリアント | 表示経路 | 理由 |
|----------|--------------|---------|------|
| `Notice` | `OperationCancelled`, `AuthenticationCancelled` | 情報トースト | ユーザー起因のキャンセル。失敗ではなく操作をブロックしない |
| `Recoverable` | `AlreadyExists`, `Unsupported`, `SearchUnsupported`, `OverwriteUnsupported`, `ShellEnumUnsupported`, `RecycleBinItemNotOpenable`, `ExternalOpenFailed`, `ElevationFailed`, `ElevationUntrusted`, `ExternalOpenUnavailable`, `EditActionUnavailable`, `ShortcutTargetNotFound`, `LinkPrivilegeRequired`, `HardLinkAcrossVolumes`, `LinkReplacesSource`, `SplitTooManyParts`, `SplitPartsMissing`, `SplitPartsAmbiguous`, `FileSystemRetired`, `NetworkUnreachable` | エラートースト | 別名再試行や非対応の通知、利用者が自分で手放した FS・直せば再試行で通る状態。操作をブロックしない |
| `Blocking` | 上記以外（`Io` / `PermissionDenied` / `PathNotFound` / 認証系 / クラウド・SMB / 部分失敗を名前つきで読ませる `ItemsNotDeleted*` `ItemsNotTransferred` `AttributesNotChanged` 等） | モーダルダイアログ | 操作が続行不能でユーザーの確認・対応を要する |

`Unresolved` は自分の深刻度を持たず、**内側のエラーの severity をそのまま継ぐ**（`message_key()` / `message_args()` と同じ。包みで一律 `Blocking` にすると、キャンセル由来の理由がタブ経由のときだけモーダルになる）。
表の `Recoverable` の列挙は `error.rs::severity()` の `match` と一致させる（2026-10 時点で 20 個。増減したらここも直す）。

トースト自体の実装は
[`src/presentation/components/toast_notification.rs`](../../../src/presentation/components/toast_notification.rs)
を参照。`notify` を介さないバックグラウンド処理の結果通知（成功トースト等）は従来どおり
`toast_manager.show(ToastOptions::...)` を直接使う。

### `notify` を経由しない意図的な例外

以下は `AppError` を扱うが、`notify` ではなく `DialogHelper::show_error_message` で直接
表示する。いずれも「操作固有メッセージで包む」「独自 wndproc で `WindowState` を持たない」
「modal サブダイアログ内でトーストが不適」といった事情による意図的な例外であり、コード側にも
その旨を明記している。新規に同種の直書きを増やさないこと。

- SMB 接続（[`command_handler/network.rs`](../../../src/presentation/command_handler/network.rs)）
  — AppError を「接続に失敗しました: {…}」で包み、認証失敗時は入力ダイアログを再表示する。
  **包む中身は `ErrorPresenter::localize` を通す**（#1652）——`e.to_string()` は `Display` で、
  前置きが英語固定なうえ `ErrorDetail::Localized` ならキーが生で出る
- SMB 接続管理ダイアログの接続/再接続/削除
  （[`dialogs/smb_connections_dialog.rs`](../../../src/presentation/dialogs/smb_connections_dialog.rs)）
  — 独自 wndproc で `WindowState` を持たず、操作固有メッセージで包んで modal 内表示する
- 接続型 FS（SFTP / FTP / WebDAV / S3 / Seafile）の接続確立フロー
  （[`dialogs/connect_flow.rs`](../../../src/presentation/dialogs/connect_flow.rs)）
  — 接続ダイアログの中から呼ばれて `WindowState` を持たず、接続・事前検証・永続化の失敗を操作固有メッセージで包んで表示する
- 接続管理ダイアログ（[`dialogs/connections_dialog.rs`](../../../src/presentation/dialogs/connections_dialog.rs)）
  — 置き換えで残った古いエントリの後始末の失敗（`forget_replaced`）と、接続の削除の失敗（`forget`）。モーダルの中で
  `WindowState` を持たないため、その場で提示する

---

## 新しいエラーバリアントを追加するときのチェックリスト

`error.rs` を唯一の写像源とするため、通知側（`error_notification.rs`）の修正は不要。

1. `src/domain/error.rs` に `#[error("...")]` 付きバリアントを追加する
2. `message_key()` に対応する i18n キーを追加する
3. `message_args()` にメッセージへ差し込む名前付き引数を追加する（引数が無ければ空 `Vec`）
4. `severity()` の分類を確認する（`Notice` / `Recoverable` / `Blocking`。既定は `Blocking`）
5. `assets/i18n/en/nextfiler.ftl` と `ja/nextfiler.ftl` にメッセージを追加する
6. payload へ文言を入れるなら、そのぶんも `error-detail-*` キーとして両カタログへ足し、
   `ErrorDetail::key` / `key_with` で**解決せずに**渡す（[payload に文言を書かない](#payload-に文言を書かない1652)）
7. `Unknown` や `InternalError` へのフォールバックで済む場合は新バリアント追加不要
