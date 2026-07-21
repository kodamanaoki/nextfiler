# 設定・構成 詳細仕様

アプリケーション設定（`AppConfig`）のデータモデル・永続化フォーマット・設定ダイアログの構成、
および設定変更が UI に反映される経路をまとめる。

設定はクリーンアーキテクチャの 3 レイヤーに分かれて実装されている。

| レイヤー | 実体 | 役割 |
| --- | --- | --- |
| Domain | `src/domain/config.rs` | 設定スキーマ（`AppConfig` と関連構造体）・`ConfigStore` トレイト・スキーマバージョン定数 |
| Infrastructure | `src/infrastructure/config_repository.rs` | TOML ファイルの読み書き（`ConfigStore` の実装） |
| Presentation | `src/presentation/dialogs/settings_dialog/` | 設定ダイアログ（ユーザーが設定値を編集する UI） |

---

## 1. Config データモデル

### 1.1 AppConfig

`src/domain/config.rs` の `AppConfig` がアプリ全体の設定を保持するルート構造体。
TOML へ直接シリアライズ／デシリアライズされる。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `version` | `u32` | 設定スキーマのバージョン番号。欠如時は `0`（version 導入前）とみなす。詳細は [3.3](#33-スキーマバージョニング) |
| `window` | `WindowConfig` | ウィンドウの位置・サイズ・ペイン／タブの状態 |
| `language` | `Option<String>` | UI 言語コード（`"ja"` / `"en"`）。`None` ならシステムロケールから決定 |
| `theme` | `Option<ThemeConfig>` | テーマ（配色モード）とフォント設定 |
| `history` | `Option<HistoryConfig>` | ナビゲーション履歴・アドレスバー入力履歴 |
| `sharepoint` | `Option<SharePointConfig>` | SharePoint の OAuth クライアント情報 |
| `onedrive` | `Option<OneDriveConfig>` | OneDrive の OAuth クライアント情報 |
| `google_drive` | `Option<GoogleDriveConfig>` | Google Drive の OAuth クライアント情報 |
| `dropbox` | `Option<DropboxConfig>` | Dropbox の OAuth クライアント情報 |
| `registered_folders` | `Option<Vec<RegisteredFolder>>` | 登録フォルダー（ブックマーク）。詳細は [登録フォルダー仕様](registered_folders.md) |
| `zip_filename_encoding` | `Option<u32>` | ZIP エントリ名復号に使う Windows コードページ番号。詳細は [1.3](#13-zip_filename_encoding-の初回確定) |

> `#[derive(Default)]` を持ち、すべてのフィールドが欠けてもデフォルト値で動作する。
> `Option<T>` または `#[serde(default)]` のフィールドは、設定ファイルに無くても
> 既存ファイルを壊さずに後から追加できる（破壊的でない変更）。

### 1.2 サブ構造体

#### WindowConfig

ウィンドウの状態を保持する。アプリ終了時の状態を次回起動時に復元するために使う。

| フィールド | 型 | 既定 | 意味 |
| --- | --- | --- | --- |
| `x` / `y` | `i32` | `100` / `100` | ウィンドウ左上座標 |
| `width` / `height` | `i32` | `1024` / `768` | ウィンドウサイズ |
| `is_maximized` | `bool` | `false` | 最大化状態 |
| `is_dual_pane` | `bool` | `false` | 2 画面分割の有無 |
| `show_tree_view` | `bool` | `true` | ツリービュー（サイドバー）の表示 |
| `splitter_pos` | `Option<f32>` | `None` | 左右ペインのスプリッター位置（比率） |
| `left_pane_path` / `right_pane_path` | `Option<String>` | `None` | 各ペインの表示パス |
| `left_tabs` / `right_tabs` | `Option<Vec<String>>` | `None` | 各ペインのタブ一覧（パス） |
| `left_active_tab_index` / `right_active_tab_index` | `Option<usize>` | `None` | 各ペインのアクティブタブ |
| `collapsed_tree_sections` | `Option<Vec<String>>` | `None` | ツリーで**折りたたみ中**のセクション見出しの疑似ルートパス（`"drives://"` / `"pinned://"` / `"cloud://"`）。ここに無いセクションは展開扱い |

#### ThemeConfig

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `mode` | `String` | 配色モード（`"system"` / `"light"` / `"dark"`） |
| `font_family` | `Option<String>` | フォント名。`None` ならシステム既定 |
| `font_size` | `Option<i32>` | フォントサイズ（pt）。`None` なら既定（11） |

#### HistoryConfig

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `history` | `Vec<String>` | 訪問したパスの履歴 |
| `current_index` | `usize` | 履歴内の現在位置 |
| `input_history` | `Vec<String>` | アドレスバーへの入力履歴 |

#### クラウドストレージ設定

`SharePointConfig` / `OneDriveConfig` / `GoogleDriveConfig` / `DropboxConfig` は、
各サービスの OAuth クライアント情報を保持する。Microsoft 系（SharePoint / OneDrive）は
`client_id` / `tenant_id` を持つ。
Dropbox はパブリッククライアント＋PKCE フローのため `client_id`（app key）のみを持ち、
`client_secret` は使用しない（過去に書かれた値は読み込み時に無視される）。
Google Drive は Bring-your-own credentials 方式で、`client_id` を `config.toml` に保持するが、
`client_secret` は **DPAPI 暗号化ファイル**（`google_drive_client_secret.dat`）に保存し
`config.toml` には書き込まない（`#[serde(skip_serializing)]`。旧 toml の平文 secret は起動時に
DPAPI へ移行）。登録手順は [Google Drive 仕様](../filesystem/google_drive.md#30-認証情報の登録bring-your-own-credentials) を参照。

> これらは OAuth の**アプリ登録情報**であり、取得済みのアクセストークンは設定ファイルではなく
> DPAPI で別途保護して保存する。認証の全体像は [認証 / OAuth 仕様](../auth/oauth.md) を参照。

#### RegisteredFolder

登録フォルダー（ブックマーク）の 1 件分。`path` と任意の `label` を持つ。
データモデルと UI の詳細は [登録フォルダー仕様](registered_folders.md) を参照。

### 1.3 zip_filename_encoding の初回確定

ZIP 仕様は UTF-8 フラグ未設定時のファイル名エンコーディングを規定しておらず、作成側 OS の
ロケールに依存する（日本語 Windows なら CP932 など）。閲覧者の実行環境（`CP_ACP`）を毎回
参照するとロケールに暗黙依存してしまうため、明示的に設定として保持する。

初回起動時に `zip_filename_encoding` が `None` の場合、`src/main.rs` がシステムの ANSI
コードページ（`GetACP()`）を取得してこのフィールドへ書き込み、設定ファイルへ保存する。
以後は保存済みの値を使う。例: `932`（CP932/Shift-JIS）、`1252`（Windows-1252）、`65001`（UTF-8）。

---

## 2. 永続化フォーマット

### 2.1 形式と保存場所

- **形式**: TOML（`toml` クレートでシリアライズ）
- **ファイル名**: `config.toml`
- **保存場所**: 実行ファイル（`nextfiler.exe`）と**同じディレクトリ**。
  `src/main.rs` が `current_exe()` の親ディレクトリに `config.toml` を結合してパスを決める。
- `config.toml` は `.gitignore` 対象（ユーザー固有の状態のためリポジトリには含めない）。

TOML 表現の例:

```toml
version = 1
language = "ja"
zip_filename_encoding = 932

[window]
x = 100
y = 100
width = 1280
height = 800
is_maximized = false
is_dual_pane = true
show_tree_view = true
splitter_pos = 0.5
collapsed_tree_sections = ["drives://"]

[theme]
mode = "dark"
font_family = "Consolas"
font_size = 12

[[registered_folders]]
path = "C:\\Users\\user\\Documents"
label = "ドキュメント"
```

> **TOML レイアウト上の注意**: トップレベルのスカラー値（`version`、`language` など）は、
> テーブル見出し（`[window]` 等）より**前**に置く必要がある。TOML ではテーブル見出し以降の
> key-value はそのテーブルに属するため。`version` は `AppConfig` の先頭フィールドであり、
> `save` 時はファイル冒頭に `version = N` として書き込まれる。

### 2.2 読み書きフロー

`ConfigRepository`（`src/infrastructure/config_repository.rs`）が `ConfigStore` トレイトを実装する。

**load**:

1. ファイルが存在しなければ `AppConfig::default()` を返す（初回起動時の正常系）。
2. ファイルをまず生の `toml::Value` として読み込む。
3. トップレベルの `version` を先読みし、`migrate` で現行スキーマへ段階的に変換する（[3.3](#33-スキーマバージョニング)）。
4. 変換後の値を `AppConfig` へデシリアライズして返す。

**save**:

1. 渡された設定の `version` を常に `CURRENT_CONFIG_VERSION` で上書きする。
2. TOML へシリアライズしてファイルへ書き込む。

#### エラーハンドリング方針

load 時、ファイル読み込み・TOML パース・デシリアライズのいずれかに失敗しても、
アプリの起動を妨げないよう**デフォルト値で続行**し、失敗内容は `warn` ログに記録する。
これは意図的な設計で、設定ファイルが壊れていてもユーザーが操作できる状態を維持することを優先する。

### 2.3 スキーマバージョニング

`AppConfig.version` と `CURRENT_CONFIG_VERSION` 定数により、設定スキーマのバージョンを管理する。
キー名変更・型変更・フィールド廃止といった**破壊的変更**は、読み込み時に古い TOML 値を
現行スキーマへ段階的に変換する migration で吸収する。

仕組みの詳細・新しい migration の追加手順は
[Config Migration ガイド](../../development/config_migration.md) を参照。

---

## 3. 設定ダイアログ

`src/presentation/dialogs/settings_dialog/`。左にカテゴリツリー、右に選択カテゴリのパネルを
表示するモーダルダイアログ。`SettingsDialog::show` で起動する。

### 3.1 全体構成

左ペインのツリーは 7 カテゴリで構成される（`layout.rs` の `CATEGORY_KEYS`）。
ツリーノードの選択（`TVN_SELCHANGEDW`）で対応するパネルへ切り替わる。

```text
一般 (idx=0)
  ├── 言語 (idx=1)
  └── 表示 (idx=2)
外観 (idx=3)
  ├── テーマ (idx=4)
  └── フォント (idx=5)
登録フォルダー (idx=6)
```

各パネルは右ペインに重ねて生成され、選択中のものだけを `ShowWindow` で表示する。
レイアウト定数（ダイアログサイズ・左ペイン幅など）は `layout.rs` に集約され、DPI に応じてスケールする。

### 3.2 各パネルの責務

| カテゴリ | ファイル | コントロール | 対応する設定 |
| --- | --- | --- | --- |
| 一般 (0) | — | （子カテゴリの親ノード。専用コントロールなし） | — |
| 言語 (1) | `panel_language.rs` | コンボボックス（日本語 / 英語） | `language` |
| 表示 (2) | `panel_display.rs` | チェックボックス 2 種（2 画面分割 / ツリービュー） | `window.is_dual_pane` / `window.show_tree_view` |
| 外観 (3) | `panel_appearance.rs` | （子カテゴリの親ノード。専用コントロールなし） | — |
| テーマ (4) | `panel_theme.rs` | ラジオボタン 3 種（System / Light / Dark） | `theme.mode` |
| フォント (5) | `panel_font.rs` | フォント名エディット + サイズスピン | `theme.font_family` / `theme.font_size` |
| 登録フォルダー (6) | `panel_bookmark.rs` | リストボックス + 追加 / 削除 / 上 / 下ボタン | `registered_folders` |

> 「一般」「外観」はツリーの親ノードとして機能するのみで、専用コントロールを持たない。
> パネル自体は他と同様に生成されるが内容は空。

各パネルの `create` はダイアログ生成時に現在の `config` を読んでコントロールの初期状態を設定し、
`read_*` 関数で確定時に値を読み取る。登録フォルダーパネルは `RegisteredFolderManager` を介して
追加・削除・並べ替えを行い、ダイアログ内で即座にリストへ反映する。

### 3.3 保存フロー

OK ボタン押下時（`on_command` の `ID_OK`）の処理:

1. `config_store.load()` で現在の設定を読み込む。
2. 各パネルの `read_*` で UI の値を取得し、`config` の該当フィールドへ反映する。
3. 登録フォルダーは `RegisteredFolderManager::to_vec()` で取得して `registered_folders` へ設定する。
4. `config_store.save(&config)` で TOML へ保存する。
5. 保存成功時、メインウィンドウへ `WM_APP + WM_APP_OFFSET_SETTINGS_CHANGED` を `PostMessageW` する。

キャンセル時は何も保存せずダイアログを閉じる。

---

## 4. 設定変更の UI 反映経路

設定ダイアログで保存した変更は、**再起動なし**でメインウィンドウへ反映される。

```text
設定ダイアログ OK
  → config_store.save(&config)
  → PostMessageW(main_window, WM_APP + WM_APP_OFFSET_SETTINGS_CHANGED)
  → メインウィンドウ（main_window/app_messages.rs）が受信
       config を再ロードし、差分を反映
```

受信側（`app_messages.rs` の `wm_app_settings_changed` 分岐）が行う反映:

| 設定 | 反映内容 |
| --- | --- |
| テーマ / フォント | `Theme::new(&config.theme)` で再構築し `LayoutController::apply_theme_all` で全コントロールへ適用 |
| 2 画面分割 | 現状と異なれば `PaneController::set_dual_mode` で切り替え |
| ツリービュー | 現状と異なれば表示状態を更新し、レイアウト再計算後にパネルを再同期 |
| 言語 | 変更があれば `i18n::change_language` で切り替え、メニューを再構築 |

テーマ反映の詳細なステップ（ダークタイトルバー・フォント再生成・各コントロールへの配色適用）は
[テーマ仕様](../ui/theme.md) を参照。

---

## 5. テスト

- **シリアライズ往復**: `src/domain/config.rs` の `#[cfg(test)]` ブロックで、`AppConfig` と
  各サブ構造体が TOML を往復できることを検証する。
- **読み書きと回帰**: `src/infrastructure/config_repository.rs` の `#[cfg(test)]` ブロックで、
  save/load の往復、存在しないファイル・不正な TOML でのデフォルト継続、旧バージョン固定 TOML の
  読み込み（migration 回帰）を検証する。

CI は `windows-latest` で動作するが、これらのテストは Win32 API に依存しないため
すべてのプラットフォームで実行可能である。

---

## 6. 認証情報の登録（初期セットアップ）

クラウドストレージ（SharePoint / OneDrive / Google Drive / Dropbox）を使うには、各サービスの
OAuth クライアント情報（`client_id` など）を `config.toml` に設定する。リポジトリには
プレースホルダのみの **`config.toml.example`** を同梱しており、これをコピーして使う。

```powershell
# nextfiler.exe と同じディレクトリで
Copy-Item config.toml.example config.toml
```

`config.toml.example` の `client_id` 行はすべて**コメントアウト済みの例**になっている。
そのままコピーすると、SharePoint / OneDrive / Dropbox は Nextfiler 既定の `client_id` で動作し、
Google Drive のみ未構成（要登録）の状態になる。独自アプリを使うサービスだけ、対応する行の
コメントを外して実値に置き換える。プレースホルダ文字列（`YOUR_...`）を有効化したままにすると、
それが実際の `client_id` として送られてログインに失敗するため注意する。

`client_id` は公開識別子のため `config.toml` に平文で保持する。一方、`client_secret`・
特定テナントの `tenant_id`（GUID）・個人の URL 履歴は配布物に含めない（[1.1](#11-appconfig) /
[認証 / OAuth 仕様](../auth/oauth.md) の方針）。`config.toml` 自体は `.gitignore` 済み。

### 6.1 Microsoft（SharePoint / OneDrive for Business）

Azure ポータルでアプリ（**パブリッククライアント**）を登録し、`client_id` を取得する。

1. [Azure ポータル](https://portal.azure.com/) → **Microsoft Entra ID（旧 Azure AD）→ アプリの登録 →
   新規登録**。
2. 「サポートされているアカウントの種類」で**任意の組織ディレクトリ＋個人の Microsoft アカウント**
   （マルチテナント）を選ぶと、`tenant_id` を `common` のまま運用できる。
3. **リダイレクト URI** はプラットフォーム「**モバイルアプリケーションとデスクトップアプリケーション**」を
   追加し、ループバック `http://localhost`（任意ポートのループバックを許可）を登録する。Nextfiler は
   認証時に動的ポートで `http://localhost:{port}` を待ち受ける。
4. 「認証」で**パブリッククライアントフロー（モバイルおよびデスクトップ）を許可**を有効にする
   （クライアントシークレットは作らない）。
5. 「概要」に表示される**アプリケーション (クライアント) ID** を、`config.toml` の `[sharepoint].client_id`
   と `[onedrive].client_id` に設定する。
6. 特定テナントへ固定したい場合のみ `[sharepoint].tenant_id` に GUID／ドメインを指定する。未設定・空なら
   `common` で動作する。OneDrive for Business は `[sharepoint]` と同じ AuthService を共有するため、
   tenant は `[sharepoint].tenant_id` で決まる（[OAuth 仕様](../auth/oauth.md#tenant_id-の解決と配布既定)）。

> `client_id` 未設定時は Nextfiler 既定のパブリッククライアントが使われるため、まず試すだけなら
> 設定なしでも動作する。独自アプリを使う場合のみ上記を登録する。

### 6.2 Google Drive

GCP プロジェクトで「デスクトップアプリ」型 OAuth クライアントを発行し、`client_id` /
`client_secret` を登録する（Bring-your-own credentials）。手順の詳細は
[Google Drive 仕様 §3.0](../filesystem/google_drive.md#30-認証情報の登録bring-your-own-credentials) を参照。

- `client_id` は `config.toml` の `[google_drive].client_id` に設定する。
- `client_secret` は **`config.toml` に書かない**。設定ダイアログ →「Google Drive」から入力すると
  DPAPI で暗号化したファイルに保存される。

### 6.3 Dropbox

[Dropbox App Console](https://www.dropbox.com/developers/apps) でアプリを作成し、**App key** を取得する。
PKCE フローのため **App secret は不要**。手順の詳細は
[Dropbox 仕様 §3.3](../filesystem/dropbox.md#33-oauth-フローpkce) を参照。

- App key を `config.toml` の `[dropbox].client_id` に設定する（キー自体を書かない＝未設定なら既定の
  `client_id` を使用。Microsoft 系と異なり、空文字 `""` は既定へフォールバックしないので注意）。
- リダイレクト URI として `http://localhost:48484` を登録する（Dropbox は完全一致が必要なため固定ポート）。

---

## 7. 関連ドキュメント

- [Config Migration ガイド](../../development/config_migration.md) — スキーマバージョニングと移行手順
- [登録フォルダー仕様](registered_folders.md) — ブックマークのデータモデルと UI
- [テーマ仕様](../ui/theme.md) — テーマ／フォント／言語の即時反映フロー
- [認証 / OAuth 仕様](../auth/oauth.md) — クラウドストレージの認証とトークン保存
- [非同期メッセージフロー](../../architecture/async_message_flow.md) — `WM_APP_*` メッセージ一覧
